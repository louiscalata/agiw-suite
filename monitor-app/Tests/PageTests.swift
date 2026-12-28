import Foundation

@main
struct PageTests {
    static func main() throws {
        try components()
        try readiness()
        try suite()
        try evaluation()
        try jobs()
    }

    private static func reject<T: Decodable>(_ type: T.Type, _ data: Data, _ reason: String) throws {
        do {
            _ = try JSONDecoder().decode(type, from: data)
            expect(false, reason)
        } catch is DecodingError {
            return
        }
    }

    private static func changing(_ data: Data, _ before: String, _ after: String) -> Data {
        let source = String(decoding: data, as: UTF8.self)
        expect(source.contains(before), "Expected field missing from page fixture")
        return Data(source.replacingOccurrences(of: before, with: after).utf8)
    }

    private static func components() throws {
        let decoder = JSONDecoder()
        let data = try fixture("page-components.json")
        let components = try decoder.decode(ComponentsPage.self, from: data)
        expect(components.nisi.integrity == "verified" && components.nisi.version == "0.3.3", "Nisi identity")
        expect(components.node.found && components.node.requirement.contains("22"), "Node requirements")
        let oldNode = changing(data, #""state": "passed""#, #""state": "needs-node""#)
        let incompatible = try decoder.decode(ComponentsPage.self, from: oldNode)
        expect(components.nodeReady && incompatible.node.found && !incompatible.nodeReady, "incompatible Node")
        expect(components.check.nodeVersion == "24.18.0" && components.check.modelCalls == 0, "Nisi self-check")
        try reject(ComponentsPage.self, changing(data, "0.3.3", "1.2.3.4"), "Invalid Nisi version")
        try reject(NisiCheck.self, Data(#"{"state":"passed","message":"Passed"}"#.utf8), "Unverified self-check")

        let unavailable = try decoder.decode(JevPage.self, from: fixture("page-jev.json"))
        expect(!unavailable.configured && unavailable.state == "unavailable", "Jev storage unavailable")
        expect(unavailable.configurationLabel == "Unknown", "Unavailable Jev configuration is unknown")
        let unconfigured = try decoder.decode(JevPage.self, from: Data(#"{"configured":false,"state":"not-configured","message":"Save a key."}"#.utf8))
        expect(unconfigured.configurationLabel == "Unconfigured", "Missing Jev key is unconfigured")
        let dataJev = Data(#"{"configured":true,"state":"idle","message":"Connection check has not been run."}"#.utf8)
        let jev = try decoder.decode(JevPage.self, from: dataJev)
        expect(jev.configured && jev.state == "idle", "Saved configuration is separate from probe success")
        try reject(JevPage.self, changing(dataJev, "true", "false"), "Idle probe without configuration")
    }

    private static func readiness() throws {
        let decoder = JSONDecoder()
        let data = try fixture("page-readiness.json")
        let observed = try decoder.decode(ReadinessPage.self, from: data)
        expect(observed.isCurrent(at: 103) && !observed.isCurrent(at: 103.001), "Full sample expiry")
        expect(!observed.isCurrent(at: 99), "Future readiness sample")
        expect(observed.setupState == "invalid" && observed.inferenceReadiness == "unknown", "Cached setup only")
        expect(observed.machines.last?.state == "down", "Preserve observed machine state")
        try reject(ReadinessPage.self, changing(data, "true", "false"), "Writable response on a read-only route")
        try reject(ReadinessPage.self, changing(data, #""ageSeconds": 3"#, #""ageSeconds": 4"#), "Stale observation")

        let stale = Data("""
        {"action":"readiness-status","readOnly":true,"status":"unknown","reasonCode":"stale",
         "sampledAt":90,"ageSeconds":10,"setupState":"unknown","inferenceReadiness":"unknown",
         "machines":[{"platform":"mac","state":"unknown","reasonCode":"stale","lastState":"up",
                      "lastReasonCode":"observed"}],"message":"Cached status only."}
        """.utf8)
        let historical = try decoder.decode(ReadinessPage.self, from: stale)
        expect(!historical.isCurrent(at: 100), "Old machine observations cannot renew readiness")
        expect(historical.machines.first?.lastState == "up", "Historical state retained")
        let missing = Data("""
        {"action":"readiness-status","readOnly":true,"status":"unknown","reasonCode":"not_observed",
         "sampledAt":null,"ageSeconds":null,"setupState":"unknown","inferenceReadiness":"unknown",
         "machines":[],"message":"Cached status only."}
        """.utf8)
        let absent = try decoder.decode(ReadinessPage.self, from: missing)
        expect(!absent.isCurrent(at: 0) && absent.sampledAt == nil, "Missing readiness clock remains unknown")
    }

    private static func suite() throws {
        let data = try fixture("page-suite.json")
        let page = try JSONDecoder().decode(SuitePage.self, from: data)
        expect(page.isCurrent(at: page.generatedAt + 15), "Suite freshness boundary")
        expect(!page.isCurrent(at: page.generatedAt + 16), "Old copy of a Suite response")
        expect(!page.isCurrent(at: page.generatedAt - 1), "Future Suite response")
        expect(page.pipeline.order.first == ["agiw-suite", "nisi"], "Order from the pipeline")
        expect(page.lanes.first?.metrics?.queue == 0, "Observed empty queue")
        expect(page.lanes.last?.metrics?.queue == nil, "Unmeasured queue")
        expect(page.lanes.last?.rateLimit?.retryAfterSeconds == 60, "Rate limit countdown source")
        expect(page.lanes.last?.recent.first?.durationSeconds == 2, "Recent call")
        let older = SuitePage.RouteRecord(at: "2026-11-30T19:00:00Z", task: "old", lane: "fixture-lane",
                                          tier: 1, outcome: "ok", escalatedFrom: nil)
        let retained = SuitePage.Pipeline(order: page.pipeline.order, tierLabels: page.pipeline.tierLabels,
                                          routes: page.pipeline.routes + [older])
        expect(retained.latestRoute?.task == "fixture task", "newest route first")
        expect(page.errors.first?.error == "fixture collector error", "Collector failure")
        try reject(SuitePage.self, changing(data, "monitor/1", "monitor/2"), "Future Suite schema")
        try reject(SuitePage.self, changing(data, "nisi", "agiw-suite"), "Duplicate lane identifier")
        try reject(SuitePage.self, changing(data, "2026-11-30T20:00:00Z", "unknown"), "Invalid Suite timestamp")
    }

    private static func evaluation() throws {
        let decoder = JSONDecoder()
        let data = try fixture("page-evaluation.json")
        let page = try decoder.decode(EvaluationPage.self, from: data)
        expect(!page.dataset.pending && page.dataset.status == "configured", "Configured dataset")
        guard let records = page.records else {
            expect(false, "Missing recorded scores")
            return
        }
        let score = records.rankings.baselineProtocol.eci.first
        expect(score?.mean == 100 && score?.costUSD == nil, "Recorded score with no measured cost")
        let screening = records.rankings.fastCheck.hardwareViews.first
        expect(screening?.rows.first?.finalist == true && screening?.rows.first?.fullRun == "NOT_RUN",
               "A finalist has no full run")
        expect(screening?.pending.first?.post == "REJECT", "Pending screening evidence")
        expect(records.recommendation.routes["general"]?.status == "NOT_COMPUTED", "No recommendation")
        expect(records.policy.origin == "saved" && records.policy.routes["general"]?.runID == "source-run",
               "Separately saved policy")
        let unreadable = Data(#"{"origin":"unreadable","routes":{},"reason":"Invalid saved policy."}"#.utf8)
        let policy = try decoder.decode(EvaluationPage.Routing.self, from: unreadable)
        expect(policy.readFailure == "Invalid saved policy." && records.policy.readFailure == nil, "unreadable policy reason")
        let numeric = changing(data, #""confidence": "unknown""#, #""confidence": 0.85"#)
        let saved = try decoder.decode(EvaluationPage.self, from: numeric)
        expect(saved.records?.policy.routes["general"]?.confidence == "0.85", "numeric confidence")
        expect(records.policy.routes["general"]?.confidence == "unknown", "text confidence")
        expect(records.runtimeActivation.status == "NOT_APPLIED", "No runtime activation")
        try reject(EvaluationPage.self, changing(data, #""schema_version": 1"#, #""schema_version": 2"#),
                   "Unsupported evaluation schema")
        try reject(EvaluationPage.self, changing(data, #""eci_p05": 90"#, #""eci_p05": 120"#), "Unordered ECI bounds")
        try reject(EvaluationPage.self, changing(data, "[0.7, 0.9]", "[]"), "Missing screening bounds")
        let waiting = Data("""
        {"status":"unknown","dataset":{"status":"unknown","reason":"Dataset validation is in progress.",
         "pending":true,"as_of":null,"ingested_at":null}}
        """.utf8)
        let pending = try decoder.decode(EvaluationPage.self, from: waiting)
        expect(pending.dataset.pending && pending.records == nil, "A pending dataset has no ranking yet")
    }

    private static func jobs() throws {
        let decoder = JSONDecoder()
        let data = try fixture("page-jobs.json")
        let page = try decoder.decode(JobsPage.self, from: data)
        expect(page.status == "ok" && page.owner && page.gate == "closed", "Read-only configured jobs")
        expect(page.jobs.first?.state == "interrupted" && page.jobs.first?.result == nil, "Interrupted check")
        expect(page.jobs.last?.attempt == 2 && page.jobs.last?.result?.recordID == "fc-fixture-1", "Finished check")
        try reject(JobsPage.self, changing(data, #""active": null,"#, ""), "Missing active job field")
        let unconfigured = Data("""
        {"status":"unknown","reason":"Check jobs are not configured.","gate":"closed",
         "owner":false,"active":null,"jobs":[]}
        """.utf8)
        let unavailable = try decoder.decode(JobsPage.self, from: unconfigured)
        expect(unavailable.status == "unknown" && unavailable.reason != nil, "An unconfigured engine is unknown")
    }
}
