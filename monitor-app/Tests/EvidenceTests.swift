import Foundation

@main
struct EvidenceTests {
    typealias Object = [String: Any]
    static let now = 1794484800.0

    static func sample(_ original: Object, after seconds: Double = 0) throws -> Evidence {
        let data = try JSONSerialization.data(withJSONObject: original)
        return Evidence(snapshot: try Snapshot.decode(data), now: now + seconds)
    }

    static func main() throws {
        let data = try fixture("snapshot.json")
        let snapshot = try Snapshot.decode(data)
        let evidence = Evidence(snapshot: snapshot, now: now)
        guard let object = try JSONSerialization.jsonObject(with: data) as? Object,
              let fleet = object["fleetState"] as? Object,
              let facts = fleet["facts"] as? [Object], let first = facts.first,
              let sources = object["sources"] as? [Object] else { throw CocoaError(.fileReadCorruptFile) }

        expect(evidence.badge.text == "3/4", "positive counts survive partial evidence")
        expect(evidence.headline == "3 of 4 lanes answering" && !evidence.complete, "partial headline")
        expect(evidence.lanes.last?.state == "unknown", "pending is unknown")
        expect(evidence.loaded == nil && evidence.busy == nil, "partial peer coverage forbids totals")
        expect(evidence.machines.count == 4 && snapshot.machines?.count == 2, "use fleet membership")
        expect(snapshot.inference?.nodes.count == 7 && snapshot.inference?.edges?.count == 4, "inference schematic")
        expect(snapshot.clients?.first?.activity == "unknown", "recorded metadata cannot establish activity")
        expect(snapshot.clients?.first?.recordedAge(at: now) == 30, "dated client identity")
        expect(evidence.inFlightJobCount == nil, "missing jobs do not prove zero")
        expect(evidence.inventoryKnown && evidence.activityKnown && evidence.macGPUFresh, "live observations")
        expect(evidence.workerFresh && snapshot.memory?.pressure == 1, "recorded heartbeat and numeric pressure")
        expect(evidence.memoryLevel == "ok" && evidence.memoryFresh, "fresh memory")
        expect(Badge.starting.text == "starting" && Badge.failed.text == "failed", "observer badge words")
        expect(Badge.unknown.text == "unknown", "unknown observer badge")

        let aged = Evidence(snapshot: snapshot, now: now + 2.5)
        expect(aged.fullFresh && aged.badge.text == "2/4", "local expiry independent of registry lanes")
        expect(aged.lanes.first?.state == "stale" && aged.lanes.first?.ageSeconds == 3.5, "original fact age")
        expect(aged.lanes.dropFirst().first?.state == "endpoint answering", "six-second lane still fresh")
        let boundary = Evidence(snapshot: snapshot, now: now + 3)
        expect(boundary.fullFresh, "inclusive full sample boundary")
        expect(boundary.lanes.first?.displayWord == "Stale", "local fact expires first")
        expect(boundary.lanes.first { $0.id == "registry:pc:fast" }?.displayWord == "Answering", "PC at boundary")
        expect(boundary.machines.last?.displayWord == "Reported", "current peer report")
        let expired = Evidence(snapshot: snapshot, now: now + 3.01)
        expect(expired.badge.text == "stale" && !expired.inventoryKnown, "stale full sample")
        let pc = expired.lanes.first { $0.id == "registry:pc:fast" }
        expect(pc?.state == "endpoint answering" && pc?.displayWord == "Stale", "full sample expires before PC fact")
        expect(expired.machines.last?.displayWord == "Stale", "full sample expires before peer report")
        expect(expired.memoryFresh && expired.busy == nil, "memory clock independent of full sample")
        expect(Evidence(snapshot: snapshot, now: now + 9).memoryLevel == "ok", "memory at ten seconds")
        expect(Evidence(snapshot: snapshot, now: now + 9.01).memoryLevel == nil, "memory older than ten seconds")
        expect(Evidence(snapshot: snapshot, now: now + 40).answering == nil, "stale is never zero")
        expect(Evidence(snapshot: snapshot, now: now - 0.01).badge.text == "unknown", "clock ahead")
        expect(Evidence(snapshot: snapshot, now: .nan).freshness == .unknown, "invalid local clock")

        var changed = object
        changed["fullSampledAt"] = now - 4
        expect(try sample(changed).badge.text == "stale", "overlay cannot renew full sample")
        changed.removeValue(forKey: "fullSampledAt")
        let undated = try sample(changed)
        expect(undated.freshness == .unknown, "missing full sample clock")
        expect(undated.lanes.allSatisfy { $0.displayWord == "Unknown" }, "undated lane readings")
        expect(undated.machines.last?.displayWord == "Unknown", "undated peer report")
        changed = object
        changed["memory"] = ["level": "tight", "sampledAt": now - 10]
        expect(try sample(changed).badge.text == "3/4 tight", "ten-second memory boundary")
        expect(try sample(changed, after: 0.01).memoryLevel == nil, "memory expires independently")
        changed["memory"] = ["level": "critical", "sampledAt": now]
        expect(try sample(changed).badge.text == "3/4 critical", "critical memory badge")
        changed["memory"] = ["level": "watch", "sampledAt": now]
        expect(try sample(changed).memoryLevel == "watch", "watch is a reported level")
        changed["memory"] = ["level": "critical", "sampledAt": now + 0.1]
        expect(try sample(changed).memoryLevel == nil, "future memory is unknown")
        changed["memory"] = ["level": "tight"]
        expect(try sample(changed).memoryLevel == nil, "do not borrow sampledAt")
        changed.removeValue(forKey: "memory")
        let missing = try sample(changed)
        expect(missing.memoryLevel == nil && missing.badge.detail.contains("Memory unknown"), "missing memory")
        changed = object
        changed["sources"] = sources.filter { $0["id"] as? String != "mem-guard" }
        expect(try sample(changed).memoryLevel == nil, "memory source missing")
        changed["sources"] = sources.filter { $0["id"] as? String != "lmstudio-api" }
        expect(try !sample(changed).inventoryKnown, "inventory source missing")

        var duplicate = fleet
        duplicate["facts"] = facts + [first]
        changed = object
        changed["fleetState"] = duplicate
        do {
            _ = try sample(changed)
            expect(false, "duplicate fact identities must fail validation")
        } catch SnapshotError.invalidIdentity {}
        do {
            _ = try Snapshot.decode(Data(#"{"schemaVersion":2}"#.utf8))
            expect(false, "unsupported envelope must signal incompatibility")
        } catch SnapshotError.unsupportedSchema {}
        do {
            _ = try Snapshot.decode(Data(#"{"schemaVersion":1,"fleetState":{"schemaVersion":2}}"#.utf8))
            expect(false, "unsupported nested schema")
        } catch SnapshotError.unsupportedSchema {}
        for malformed in [
            #"{"schemaVersion":1,"sampledAt":true,"models":[],"sources":[]}"#,
            #"{"schemaVersion":1,"sampledAt":1e999,"models":[],"sources":[]}"#,
            #"{"schemaVersion":1,"sampledAt":1,"models":[]}"#,
            #"{"schemaVersion":1,"sampledAt":1,"sources":[]}"#
        ] {
            expect((try? Snapshot.decode(Data(malformed.utf8))) == nil, "malformed snapshot")
        }
        changed = object
        changed["clients"] = []
        changed["sources"] = sources + [["id": "client-metadata", "state": "error"]]
        let failed = try sample(changed)
        expect(failed.clientMetadataFailed && failed.recordedClients == nil, "collector failure is not zero clients")
        changed["sources"] = sources
        expect(try sample(changed).recordedClients?.isEmpty == true, "preserve recorded empty list")
        try coverage(object)
        try peerClocks(object)
        try workloads(object, evidence)
        var jobs: Object = ["sampledAt": now, "liveAvailable": true, "complete": true, "inFlight": []]
        changed = object
        changed["sources"] = sources + [["id": "windows-jobs", "state": "recorded", "ageSeconds": 0]]
        for unsettled in [nil, 1, 0] as [Int?] {
            jobs["unsettled"] = unsettled
            changed["windowsJobs"] = jobs
            expect(try sample(changed).inFlightJobCount == (unsettled == 0 ? 0 : nil), "require all waiters for zero")
        }
        jobs["unsettled"] = 1
        jobs["inFlight"] = [["id": "pc", "ageSeconds": 30.5, "timeoutSeconds": 1]]
        changed["windowsJobs"] = jobs
        expect(try sample(changed, after: 0.5).inFlightJobCount == 1, "inclusive job deadline")
        let late = try sample(changed, after: 1)
        expect(late.inFlightJobCount == nil && late.workloads.last?.state == "unknown", "expired job is unresolved")
    }

    static func coverage(_ object: Object) throws {
        var changed = object
        var lane: Object = ["id": "mac:lmstudio", "scope": "lane", "state": "endpoint unavailable",
                            "completeness": "complete", "observedAt": "2026-11-12T11:59:59.123456Z",
                            "expiresAt": "2026-11-12T12:00:02+00:00"]
        lane["evidence"] = ["contextUsed": 512, "contextLimit": 8192, "contextTokens": 4096]
        var contract: Object = ["schemaVersion": 1, "facts": [lane]]
        changed["fleetState"] = contract
        let complete = try sample(changed)
        let details = complete.lanes.first?.fact.evidence
        expect(details?.measuredContext == "512 of 8192 tokens" && details?.contextTokens == 4096,
               "measured context separate from configured size")
        expect(complete.complete && complete.answering == 0 && complete.badge.text == "0/1", "complete zero")
        expect(complete.lanes.first?.displayWord == "Unavailable", "current unavailable endpoint")
        contract["registry"] = ["reason": "registry_invalid", "completeness": "unknown"]
        changed["fleetState"] = contract
        let partial = try sample(changed)
        expect(!partial.registryComplete && partial.answering == nil, "incomplete registry forbids zero")
        expect(partial.badge.text == "unknown" && partial.badge.detail.contains("Registry invalid"), "registry reason")
        contract["registry"] = ["reason": "registry_configured", "completeness": "complete",
                                "observedAt": "2026-11-12T11:59:59Z", "expiresAt": "2026-11-12T12:00:01Z"]
        changed["fleetState"] = contract
        expect(try sample(changed).answering == 0, "complete registry")
        expect(try sample(changed, after: 1.5).answering == nil, "registry expires before lane")
        contract.removeValue(forKey: "registry")
        for stamp in ["bad", "2026-11-12T11:59:59ZjunkZ", "2026-11-12T12:00:01Z", "2026-11-12T11:59:58"] {
            lane["observedAt"] = stamp
            contract["facts"] = [lane]
            changed["fleetState"] = contract
            expect(try sample(changed).answering == nil, "future or invalid observation")
        }
        lane["observedAt"] = "2026-11-12T11:59:59Z"
        lane["expiresAt"] = "2026-11-12T11:59:58Z"
        contract["facts"] = [lane]
        changed["fleetState"] = contract
        expect(try sample(changed).answering == nil, "reversed clocks")
        contract["facts"] = []
        changed["fleetState"] = contract
        expect(try sample(changed).badge.text == "unknown", "no lane observations")
    }

    static func peerClocks(_ object: Object) throws {
        var changed = object
        var fact: Object = ["scope": "machine", "source": "peer report", "state": "reported",
                            "reason": "observed", "expiresAt": "2026-11-12T12:00:02.500Z"]
        func reading(_ stamp: String, after seconds: Double = 0) throws -> Evidence.Reading {
            fact["observedAt"] = "2026-11-12T12:00:\(stamp)Z"
            changed["fleetState"] = ["schemaVersion": 1, "facts": [fact]] as Object
            return try sample(changed, after: seconds).machines[0]
        }
        for platform in ["windows", "mac"] {
            fact["id"] = "peer:\(platform)"
            fact["evidence"] = ["platform": platform, "state": "up", "trust": "authenticated"]
            for stamp in ["00.500", "02"] {
                let peer = try reading(stamp)
                expect(peer.displayWord == "Reported" && peer.reason == "observed" && peer.ageSeconds == 0,
                       "\(platform) peer within clock tolerance")
            }
            let ahead = try reading("02.001")
            expect(ahead.state == "unknown" && ahead.reason == "clock_skew" && ahead.ageSeconds == nil,
                   "excessive peer clock lead")
            let boundary = try reading("02", after: 2.5)
            expect(boundary.state == "reported" && boundary.ageSeconds == 0.5, "original peer deadline")
            expect(try reading("02", after: 2.501).state == "stale", "clock tolerance cannot extend expiry")
        }
        fact["expiresAt"] = "2026-11-12T12:00:01Z"
        expect(try reading("02").state == "unknown", "expiry must follow the original observation")
        fact["id"] = "mac"
        fact["source"] = "local report"
        fact["evidence"] = ["platform": "mac", "state": "up", "trust": "local"]
        let local = try reading("00.500")
        expect(local.state == "unknown" && local.reason == "clock_skew" && local.ageSeconds == nil,
               "local machine clock stays strict")
    }

    static func workloads(_ object: Object, _ evidence: Evidence) throws {
        guard let run = evidence.snapshot.activity?.runs.first,
              let item = evidence.workloads.first else { throw CocoaError(.fileReadCorruptFile) }
        expect(evidence.currentRunCount == 1 && evidence.isCurrent(run), "lock observed separately from checkpoint")
        expect(item.state == "running", "current run matches live route")
        expect(item.id == "route:mac:run-0" && item.attemptId == "attempt-0", "stable session and attempt")
        expect(item.calls.first?.totalTokens == 5, "bound call usage")
        let aged = Evidence(snapshot: evidence.snapshot, now: now + 2.5)
        expect(!aged.isCurrent(run) && aged.currentRunCount == nil, "expired liveness")
        expect(aged.workloads.first?.state == "unknown", "pipeline cannot renew expired run")
        var changed = object
        guard var activity = object["activity"] as? Object else { throw CocoaError(.fileReadCorruptFile) }
        activity["currentEvidence"] = ["complete": true, "count": 1, "queued": 0, "running": 1,
                                       "observedAt": now, "expiresAt": now + 3]
        changed["activity"] = activity
        expect(try sample(changed, after: 2.5).currentRunCount == nil, "fresh count cannot revive an expired lock")
        activity["currentEvidence"] = ["complete": true, "count": 0, "queued": 0, "running": 0,
                                       "observedAt": now, "expiresAt": now + 3]
        changed["activity"] = activity
        expect(try sample(changed).currentRunCount == nil, "active row contradicts zero")
        guard var row = (activity["runs"] as? [Object])?.first else { throw CocoaError(.fileReadCorruptFile) }
        row["calls"] = []
        row["usageCoverage"] = ["complete": false, "expectedCallCount": NSNull()] as Object
        activity["runs"] = [row]
        changed["activity"] = activity
        expect(try sample(changed).workloads.first?.run?.callsComplete == false, "unknown call coverage")
        row["usageCoverage"] = ["complete": true, "expectedCallCount": 0] as Object
        activity["runs"] = [row]
        changed["activity"] = activity
        expect(try sample(changed).workloads.first?.run?.callsComplete == true, "verified zero calls")
        activity["currentKeys"] = []
        activity["runs"] = []
        changed["activity"] = activity
        expect(try sample(changed).currentRunCount == 0, "current inventory proves zero")
        for truncated in [true, false] {
            activity["historyBound"] = ["truncated": truncated]
            changed["activity"] = activity
            let keys = try sample(changed).snapshot.activity?.completeHistoryKeys
            expect(keys == (truncated ? nil : []), "history count requires complete coverage")
        }
        changed = object
        changed["pipeline"] = ["pipelines": [["runId": "run-0", "host": "mac", "layout": "per-run",
                                              "live": true, "status": "running", "attemptId": "retry"]]]
        let retry = try sample(changed).workloads.first
        expect(retry?.state == "unknown", "a different attempt cannot prove this route is running")
        expect(retry?.id == item.id && retry?.calls.isEmpty == true, "attempt change detaches old calls")
        changed["activity"] = ["runs": [["runId": "run-0", "attemptId": "retry", "calls": [
            ["parentRunId": "run-0", "attemptId": "attempt-0", "servedModel": "served"]
        ]]]]
        let overlay = try sample(changed)
        expect(overlay.snapshot.activity?.runs.first?.boundCalls.isEmpty == true, "foreign call discarded")
        expect(overlay.currentRunCount == nil, "partial router overlay supplies no complete run count")
    }
}
