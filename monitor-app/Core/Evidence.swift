import Foundation

struct Badge: Sendable, Equatable {
    let text: String
    let detail: String

    static let starting = Badge(text: "starting", detail: "Waiting for the first sample.")
    static let failed = Badge(text: "failed", detail: "Observer failed. Open the dashboard for recovery.")
    static let unknown = Badge(text: "unknown", detail: "Current readings unknown.")
}

enum Freshness: Sendable {
    case current, stale, unknown

    static func age(_ observed: Double?, at now: Double, futureSkew: Double = 0) -> Double? {
        guard let observed, observed.isFinite, observed >= 0, now.isFinite, now >= 0,
              observed - now <= futureSkew else { return nil }
        return max(0, now - observed)
    }

    static func timestamp(_ text: String?) -> Double? {
        let pattern = #"\A[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?(?:Z|[+-][0-9]{2}:?[0-9]{2})\z"#
        guard let text, (20...40).contains(text.count),
              text.range(of: pattern, options: .regularExpression) != nil else { return nil }
        let style = Date.ISO8601FormatStyle(includingFractionalSeconds: text.contains("."))
        return try? style.parse(text).timeIntervalSince1970
    }

    static func reading(_ observed: Double?, expires: Double?, now: Double, futureSkew: Double = 0) -> Freshness {
        guard let observed, let expires, expires.isFinite, expires >= observed,
              age(observed, at: now, futureSkew: futureSkew) != nil else { return .unknown }
        return now > expires ? .stale : .current
    }
}

struct Evidence: Sendable {
    struct Reading: Identifiable, Sendable {
        let fact: Snapshot.Fact
        let state: String
        let reason: String?
        let ageSeconds: Double?
        private let sampleFreshness: Freshness

        var id: String { fact.id }
        var parentId: String? { fact.parentId }
        var label: String { fact.label ?? id }

        var displayState: String {
            switch sampleFreshness {
            case .current: return state
            case .stale: return "stale"
            case .unknown: return "unknown"
            }
        }

        var displayWord: String {
            switch displayState {
            case "endpoint answering": return "Answering"
            case "endpoint unavailable": return "Unavailable"
            case "reported": return "Reported"
            case "stale": return "Stale"
            default: return "Unknown"
            }
        }

        // web/fleet-state.mjs: function fleetState(input, {now = Date.now() / 1000} = {})
        init(_ fact: Snapshot.Fact, now: Double, sampleFreshness: Freshness) {
            self.fact = fact
            self.sampleFreshness = sampleFreshness
            let at = Freshness.timestamp(fact.observedAt)
            let expiry = Freshness.timestamp(fact.expiresAt)
            let peer = fact.scope == "machine" && fact.source == "peer report" && fact.evidence?.trust != "local"
            let futureSkew = peer ? 2.0 : 0.0
            ageSeconds = Freshness.age(at, at: now, futureSkew: futureSkew)
            switch Freshness.reading(at, expires: expiry, now: now, futureSkew: futureSkew) {
            case .stale:
                state = "stale"
                reason = "stale"
            case .unknown:
                state = "unknown"
                reason = at.map { $0 - now > futureSkew } == true ? "clock_skew" : fact.reason ?? "observation_missing"
            case .current:
                reason = fact.reason
                switch (fact.scope, fact.state) {
                case ("lane", "endpoint answering"), ("lane", "endpoint unavailable"):
                    state = fact.completeness == "complete" ? fact.state ?? "unknown" : "unknown"
                case ("machine", "reported"):
                    let report = fact.evidence
                    let measured = (report?.state == "up" || report?.state == "down") &&
                        report?.observationSource != "registry" && report?.inventoryScope != "configured-lanes"
                    state = measured ? "reported" : "unknown"
                case (_, "stale"):
                    state = "stale"
                default:
                    state = "unknown"
                }
            }
        }
    }

    let snapshot: Snapshot
    let now: TimeInterval
    let lanes: [Reading]
    let machines: [Reading]
    let registryComplete: Bool
    let freshness: Freshness

    // web/fleet-state.mjs: function fleetSummary(input, options)
    init(snapshot: Snapshot, now: TimeInterval) {
        self.snapshot = snapshot
        self.now = now
        if let full = snapshot.fullSampledAt, full <= snapshot.sampledAt,
           Freshness.age(snapshot.sampledAt, at: now) != nil {
            freshness = Freshness.reading(full, expires: full + 3, now: now)
        } else {
            freshness = .unknown
        }
        let readings = snapshot.fleetState?.facts.map { [freshness] in
            Reading($0, now: now, sampleFreshness: freshness)
        } ?? []
        lanes = readings.filter { $0.fact.scope == "lane" }
        machines = readings.filter { $0.fact.scope == "machine" }
        if let registry = snapshot.fleetState?.registry {
            registryComplete = registry.completeness == "complete" && registry.reason == "registry_configured" &&
                Freshness.reading(Freshness.timestamp(registry.observedAt),
                                  expires: Freshness.timestamp(registry.expiresAt), now: now) == .current
        } else {
            registryComplete = snapshot.fleetState != nil
        }
    }

    // fleet_state.py: def _build_lane_facts(nodes, now)
    func coverageReason() -> String? {
        guard snapshot.fleetState != nil else { return "Fleet evidence unavailable." }
        if let error = snapshot.inference?.error { return "Inference collector failed (\(error))." }
        guard registryComplete else { return "Registry incomplete or expired." }
        guard !lanes.isEmpty else { return "No lane observations." }
        return complete ? nil : "Partial coverage."
    }

    var fullFresh: Bool { freshness == .current }

    var complete: Bool {
        fullFresh && snapshot.inference?.error == nil && registryComplete && !lanes.isEmpty &&
            lanes.allSatisfy { $0.state == "endpoint answering" || $0.state == "endpoint unavailable" }
    }

    var answering: Int? {
        guard fullFresh, snapshot.inference?.error == nil else { return nil }
        let count = lanes.filter { $0.state == "endpoint answering" }.count
        return count > 0 || complete ? count : nil
    }

    var headline: String {
        if freshness == .stale { return "Full sample stale" }
        guard let answering else { return "Endpoint coverage unknown" }
        return "\(answering) of \(lanes.count) \(lanes.count == 1 ? "lane" : "lanes") answering"
    }

    var badge: Badge {
        let memory = memoryLevel
        let text: String
        if let answering {
            let warning = memory == "tight" || memory == "critical" ? memory : nil
            text = "\(answering)/\(lanes.count)" + (warning.map { " " + $0 } ?? "")
        } else if freshness == .stale || (fullFresh && lanes.contains { $0.state == "stale" }) {
            text = "stale"
        } else {
            text = "unknown"
        }
        var details = [headline]
        if let reason = coverageReason() { details.append(reason) }
        if !registryComplete, let registry = snapshot.fleetState?.registry {
            details.append(registry.reason == "registry_invalid" ? "Registry invalid" : "Registry unknown")
        }
        details.append("Memory " + (memory ?? "unknown"))
        return Badge(text: text, detail: details.joined(separator: ". "))
    }

    private func currentAge(_ age: Double?, limit: Double) -> Bool {
        guard let elapsed = Freshness.age(snapshot.sampledAt, at: now),
              let age, age.isFinite, age >= 0 else { return false }
        return age + elapsed <= limit
    }

    // server.py: def source_current(source)
    func sourceCurrent(_ id: String) -> Bool {
        let matches = snapshot.sources.filter { $0.id == id }
        guard fullFresh || id == "mem-guard",
              matches.count == 1, let source = matches.first,
              source.state == "live" || (source.state == "recorded" && (id == "windows-worker" || id == "windows-jobs")),
              source.complete != false, source.modelsComplete != false, source.truncated != true else { return false }
        let limit: Double
        switch id {
        case "lms-ps", "lmstudio-api", "local-callers":
            return currentAge(source.ageSeconds, limit: 3)
        case "pipeline-router", "router-active", "windows-jobs":
            limit = 3
        case "windows-worker":
            limit = 60
        case "mac-gpu":
            limit = 10
        default:
            limit = 30
        }
        return currentAge(source.observationAgeSeconds ?? source.ageSeconds, limit: limit)
    }

    var memoryFresh: Bool {
        guard let age = Freshness.age(snapshot.memory?.sampledAt, at: now) else { return false }
        return age <= 10 && sourceCurrent("mem-guard")
    }

    var memoryLevel: String? {
        guard memoryFresh, let level = snapshot.memory?.level,
              ["ok", "watch", "tight", "critical"].contains(level) else { return nil }
        return level
    }

    var clientMetadataFailed: Bool {
        snapshot.sources.contains { $0.id == "client-metadata" && $0.state == "error" }
    }

    var recordedClients: [Snapshot.Client]? {
        clientMetadataFailed ? nil : snapshot.clients
    }

    var workerFresh: Bool {
        sourceCurrent("windows-worker") && currentAge(snapshot.windowsWorker?.ageSeconds, limit: 60)
    }

    var headlessOn: Bool? {
        guard workerFresh, snapshot.windowsWorker?.state == "advertised",
              let lease = snapshot.windowsWorker?.headless else { return nil }
        if lease.state == "off" { return false }
        guard lease.state == "on", let seconds = lease.expiresInSeconds, seconds >= 0 else { return nil }
        return now - snapshot.sampledAt < Double(seconds)
    }

    var macGPUFresh: Bool {
        sourceCurrent("mac-gpu") && currentAge(snapshot.macGpu?.ageSeconds, limit: 10)
    }

    // server.py: def row_is_live(row, liveness)
    func isCurrent(_ model: Snapshot.Model) -> Bool {
        guard model.loaded != nil, model.inventoryComplete != false,
              let source = model.source, sourceCurrent(source), let host = model.host else { return false }
        if host == "mac" {
            return (source == "lmstudio-api" || source == "lms-ps") && currentAge(model.ageSeconds, limit: 3)
        }
        let reports = machines.filter { $0.fact.evidence?.host == host && $0.fact.evidence?.platform == model.platform }
        return reports.count == 1 && reports.first?.state == "reported" &&
            reports.first?.fact.evidence?.state == "up" && currentAge(model.ageSeconds, limit: 30)
    }

    // web/map-layout.mjs: function runtimeModelRoster(rows, { scope = 'core', observedRows = rows } = {})
    func runtimeModels(all: Bool) -> [Snapshot.Model] {
        let core: Set<String> = [
            "openai/gpt-oss-20b", "qwen/qwen3.8-27b", "google/gemma-4-26b-a4b-qat",
            "qwen/qwen3.6-35b-a3b", "google/gemma-3-4b", "text-embedding-nomic-embed-text-v1.5"
        ]
        return snapshot.models.filter { row in
            guard row.representedByInstances != true else { return false }
            if all || row.host != "mac" || core.contains(row.modelKey ?? row.id) { return true }
            return row.loaded == true || row.state == "generating" || row.state == "busy" ||
                row.queued.map { $0 > 0 } == true
        }
    }

    var inventoryKnown: Bool {
        guard snapshot.host == "mac",
              sourceCurrent("lmstudio-api"),
              snapshot.sources.first(where: { $0.id == "lmstudio-api" })?.modelsComplete == true else { return false }
        var seen = Set<String>()
        for row in snapshot.models where row.host == "mac" {
            guard !row.id.isEmpty, seen.insert(row.id).inserted else { return false }
            if row.representedByInstances != true && !isCurrent(row) { return false }
        }
        return true
    }

    var activityKnown: Bool {
        inventoryKnown && snapshot.activityKnown == true && sourceCurrent("lms-ps") &&
            snapshot.models.filter { $0.host == "mac" && $0.loaded == true && $0.representedByInstances != true }
                .allSatisfy { $0.source == "lms-ps" && ["idle", "busy", "generating"].contains($0.state ?? "") }
    }

    // web/fleet-state.mjs: function fleetSummary(input, options)
    private func total(_ field: KeyPath<Snapshot.FactDetails, Int?>) -> Int? {
        guard fullFresh, registryComplete, !machines.isEmpty else { return nil }
        var sum = 0
        for machine in machines {
            guard machine.state == "reported", machine.fact.completeness == "complete",
                  let details = machine.fact.evidence, details.state == "up", details.modelsComplete == true,
                  let value = details[keyPath: field], value >= 0, value <= Int.max - sum else { return nil }
            sum += value
        }
        return sum
    }

    var loaded: Int? { inventoryKnown ? total(\.loadedCount) : nil }
    var busy: Int? { activityKnown ? total(\.busyCount) : nil }

    private var activityFresh: Bool {
        guard let activity = snapshot.activity,
              let age = Freshness.age(activity.sampledAt, at: now) else { return false }
        let limit = activity.maxAgeSeconds ?? 3
        return limit > 0 && age <= min(3, limit) && sourceCurrent("router-active")
    }

    // server.py: def expire_run_evidence(data, now)
    func isCurrent(_ run: Snapshot.Run) -> Bool {
        guard run.activity == "running" || run.activity == "queued",
              let key = run.traceKey, let layout = run.layout, key == "router-active:\(run.runId):\(layout)",
              snapshot.activity?.currentKeys?.contains(key) == true,
              let age = Freshness.age(run.livenessObservedAt, at: now) else { return false }
        return age <= 3 && activityFresh
    }

    var currentRunCount: Int? {
        guard activityFresh, let activity = snapshot.activity,
              let current = activity.currentEvidence, current.complete == true,
              let count = current.count, let running = current.running, let queued = current.queued,
              running >= 0, queued >= 0, count >= running, count - running == queued,
              let at = current.observedAt, let expires = current.expiresAt, expires <= at + 3,
              Freshness.reading(at, expires: expires, now: now) == .current,
              sourceCurrent("pipeline-router"), let keys = activity.currentKeys,
              keys.count == count, Set(keys).count == count else { return nil }
        let rows = activity.runs.filter { row in row.traceKey.map(keys.contains) == true }
        guard rows.count == count, Set(rows.compactMap(\.traceKey)).count == count,
              rows.allSatisfy(isCurrent),
              rows.filter({ $0.activity == "running" }).count == running else { return nil }
        return count
    }
}

extension Evidence {
    struct Workload: Identifiable, Sendable {
        let id, runId, state: String
        let attemptId, model, client, host: String?
        let run: Snapshot.Run?
        var calls: [Snapshot.Call] { run?.boundCalls ?? [] }
    }

    // web/monitor-tabs.mjs: function jobsClaimable(jobs, options)
    private func jobsClaimable(_ jobs: Snapshot.Jobs) -> Bool {
        guard sourceCurrent("windows-jobs"), jobs.liveAvailable == true,
              jobs.complete == true, jobs.truncated != true, jobs.projectionComplete != false,
              jobs.inFlightTruncated != true, jobs.availability?.state != "unknown" else { return false }
        if let sampled = jobs.sampledAt {
            return Freshness.reading(sampled, expires: sampled + 3, now: now) == .current
        }
        return currentAge(jobs.observationAgeSeconds, limit: 3)
    }

    // web/monitor-tabs.mjs: function routeFace(row, options)
    private func routeState(_ route: Snapshot.Route, run: Snapshot.Run?) -> String {
        guard sourceCurrent("pipeline-router") else { return fullFresh ? "unknown" : "stale" }
        if route.recoveryRequired == true { return "blocked" }
        guard route.live == true else { return "unknown" }
        switch route.status {
        case "running": return run?.activity == "running" ? "running" : "unknown"
        case "waiting": return "queued"
        case "admitting": return "admitting"
        default: return "unknown"
        }
    }

    // web/monitor-tabs.mjs: function sessionMonitors(snapshot, options)
    private func routeWorkload(_ route: Snapshot.Route) -> Workload? {
        guard let runId = route.runId, !runId.isEmpty, route.live == true || route.recoveryRequired == true ||
                route.status == "running" || route.status == "waiting" || route.status == "admitting" else { return nil }
        let host = route.host == "mac" || route.host == "windows" ? route.host : nil
        let id = "route:\(host ?? "unscoped"):\(runId)"
        let matches = snapshot.activity?.runs.filter {
            $0.runId == runId && $0.host == host && host != nil && $0.layout == route.layout &&
                isCurrent($0) &&
                (route.attemptId == nil ? route.layout != nil : $0.attemptId == route.attemptId)
        }
        let run = matches?.count == 1 ? matches?.first : nil
        return Workload(id: id, runId: runId, state: routeState(route, run: run),
                        attemptId: route.attemptId ?? run?.attemptId, model: route.requestedModel ?? route.model,
                        client: route.client, host: host, run: run)
    }

    private func isCurrent(_ job: Snapshot.Job) -> Bool {
        guard !job.id.isEmpty, let timeout = job.timeoutSeconds, timeout >= 0 else { return false }
        return currentAge(job.ageSeconds, limit: timeout + 30)
    }

    var inFlightJobCount: Int? {
        guard let jobs = snapshot.windowsJobs, jobsClaimable(jobs),
              let rows = jobs.inFlight, jobs.unsettled == rows.count,
              Set(rows.map(\.id)).count == rows.count, rows.allSatisfy(isCurrent) else { return nil }
        return rows.count
    }

    var workloads: [Workload] {
        var rows = snapshot.pipeline?.pipelines?.compactMap(routeWorkload) ?? []
        if let jobs = snapshot.windowsJobs, let current = jobs.inFlight {
            let claimable = jobsClaimable(jobs)
            rows += current.filter { !$0.id.isEmpty }.map {
                let state = claimable && isCurrent($0) ? "in flight" : (fullFresh ? "unknown" : "stale")
                return Workload(id: "job:\($0.id)", runId: $0.id, state: state, attemptId: $0.attemptId,
                                model: $0.model, client: $0.client, host: "windows", run: nil)
            }
        }
        var seen = Set<String>()
        let groups = Dictionary(grouping: rows, by: \.id)
        return rows.compactMap { row in
            guard seen.insert(row.id).inserted else { return nil }
            if groups[row.id]?.count == 1 { return row }
            return Workload(id: row.id, runId: row.runId, state: "unknown", attemptId: nil, model: nil,
                            client: nil, host: row.host, run: nil)
        }
    }
}
