import SwiftUI

// Core/Evidence.swift: Evidence.sourceCurrent(_:)
func sourceExpired(_ source: Snapshot.Source, in evidence: Evidence) -> Bool {
    guard evidence.fullFresh || source.id == "mem-guard" else { return false }
    if source.state == "stale" || source.state == "expired" { return true }
    guard source.complete != false, source.modelsComplete != false, source.truncated != true,
          source.state == "live" || (source.state == "recorded" && ["windows-worker", "windows-jobs"].contains(source.id)),
          let elapsed = Freshness.age(evidence.snapshot.sampledAt, at: evidence.now),
          let age = sourceAge(source), age.isFinite, age >= 0 else { return false }
    let limit: Double
    switch source.id {
    case "lms-ps", "lmstudio-api", "local-callers", "pipeline-router", "router-active", "windows-jobs": limit = 3
    case "windows-worker": limit = 60
    case "mac-gpu": limit = 10
    default: limit = 30
    }
    return age + elapsed > limit
}

private func sourceAge(_ source: Snapshot.Source) -> Double? {
    switch source.id {
    case "lms-ps", "lmstudio-api", "local-callers": return source.ageSeconds
    default: return source.observationAgeSeconds ?? source.ageSeconds
    }
}

struct DiagnosticsScreen: View {
    let evidence: Evidence?
    let phase: Phase
    let now: TimeInterval
    let readiness: Page<ReadinessPage>
    let ownerActionsEnabled: Bool
    let refresh: () -> Void
    let repair: (RepairScope) -> Void
    let headless: (Bool) -> Void

    @Environment(\.textScale) private var scale

    private struct FailureLine: Identifiable, Sendable {
        let id: String
        let stage: String
        let code: String
        let age: String?
        let successAge: String?
    }

    private struct SourceLine: Identifiable, Sendable {
        let id: String
        let state: String
        let age: String?
        let route: String?
        let endpoint: String?
        let listener: String?
        let detail: String?
    }

    private struct RouteLine: Identifiable, Sendable {
        let id: String
        let state: String
        let host: String
        let client: String
        let layout: String
        let model: String
    }

    private struct MachineLine: Identifiable, Sendable {
        let id: String
        let label: String
        let state: String
        let reason: String
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Jaryo.section) {
                StatusLabel(title: leadTitle, detail: leadDetail)
                LedgerRow(label: "Observer", value: observerWord)
                sampleRows
                readinessRows
                remedyRows
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .font(Jaryo.font(.body, scale: scale))
        }
    }

    private var isObserving: Bool {
        if case .observing = phase { return true }
        return false
    }

    private var leadTitle: String {
        if case .value(let page) = readiness, page.isCurrent(at: now), !isObserving {
            return "\(observerWord). \(readinessTitle)"
        }
        if let evidence {
            if evidence.freshness == .stale { return "Full sample stale" }
            if !evidence.fullFresh { return "Sample clock unknown" }
            if let reason = evidence.coverageReason() { return reason }
        }
        return readinessTitle
    }

    private var leadDetail: String {
        [phase.detail, collectorNote, readinessNote, remedySentence].compactMap { $0 }.joined(separator: " ")
    }

    private var readinessTitle: String {
        switch readiness {
        case .loading: return "Cached readiness loading"
        case .failed: return "Cached readiness failed"
        case .value(let page):
            guard page.isCurrent(at: now) else {
                return staleReadinessDate(page) == nil ? "Cached readiness unknown" : "Cached readiness stale"
            }
            let setup = setupWord(page.setupState)
            return setup == "Observed" ? "Inference readiness unknown" : "Cached setup \(setup.lowercased())"
        }
    }

    private var readinessNote: String? {
        switch readiness {
        case .loading: return nil
        case .failed(let reason): return reason
        case .value(let page):
            guard page.isCurrent(at: now) else { return nil }
            return "\(page.message) Inference readiness is unknown."
        }
    }

    private var collectorNote: String? {
        guard let evidence, evidence.fullFresh,
              let rows = evidence.snapshot.collectorDiagnostics, !rows.isEmpty else { return nil }
        let stages = rows.compactMap { blankToNil($0.stage) }
        return stages.isEmpty ? "A collector stage failed." : "Collector stage \(stages.joined(separator: ", ")) failed."
    }

    private var remedySentence: String {
        let gate = "Reviewed repairs require an open L2 gate. When L2 is closed, only cached observations are available."
        guard ownerActionsEnabled else { return "\(gate) Reviewed repairs are not permitted." }
        let direction = headlessOn == nil ? "Headless direction is not verified." : "A verified headless direction is permitted."
        return "\(gate) Reviewed local, route and Nisi repairs are permitted. \(direction)"
    }

    private var observerWord: String {
        switch phase {
        case .stopped: return "Stopped"
        case .launching: return "Launching"
        case .binding: return "Binding"
        case .starting: return "Waiting"
        case .observing: return "Observing"
        case .degraded: return "Degraded"
        case .retrying: return "Retrying"
        case .failed: return "Failed"
        }
    }

    private var headlessOn: Bool? {
        guard ownerActionsEnabled, let snapshot = evidence?.snapshot,
              let action = ControlAction.headlessAction(snapshot: snapshot, now: now) else { return nil }
        if case .headless(let on) = action { return on }
        return nil
    }

    @ViewBuilder private var sampleRows: some View {
        if let evidence {
            if evidence.freshness == .stale, let at = evidence.snapshot.fullSampledAt {
                Treatment.stale(Date(timeIntervalSince1970: at))
            } else if !evidence.fullFresh {
                Treatment.unknown("The sample clock is missing or invalid.")
            } else {
                currentSample(evidence)
            }
        } else {
            LedgerRow(label: "Collector stages", value: nil)
            LedgerRow(label: "Sources", value: nil)
            LedgerRow(label: "Route components", value: nil)
            LedgerRow(label: "Pipeline markers", value: nil)
        }
    }

    @ViewBuilder private func currentSample(_ evidence: Evidence) -> some View {
        collectors(evidence)
        sources(evidence)
        routes(evidence)
        markers(evidence)
    }

    @ViewBuilder private func collectors(_ evidence: Evidence) -> some View {
        if evidence.snapshot.collectorDiagnostics == nil {
            LedgerRow(label: "Collector stages", value: nil)
        } else if failureLines(evidence).isEmpty {
            Treatment.empty("No collector failures", "The current sample recorded no collector stage failures.")
        } else {
            ForEach(failureLines(evidence)) { row in
                LedgerRow(label: "Stage", value: token(row.stage))
                LedgerRow(label: "Code", value: token(row.code))
                LedgerRow(label: "Failure age", value: row.age)
                LedgerRow(label: "Last success age", value: row.successAge)
            }
        }
    }

    @ViewBuilder private func sources(_ evidence: Evidence) -> some View {
        let rows = sourceLines(evidence)
        if evidence.snapshot.sources.isEmpty {
            Treatment.empty("No sources", "The current sample lists no collector sources.")
        } else {
            ForEach(rows) { row in
                LedgerRow(label: "Source", value: row.id)
                LedgerRow(label: "State", value: row.state)
                LedgerRow(label: "Age", value: row.age)
                if let route = row.route { LedgerRow(label: "Route", value: route) }
                if let endpoint = row.endpoint { LedgerRow(label: "Endpoint", value: endpoint) }
                if let listener = row.listener { LedgerRow(label: "Listener", value: listener) }
                if let detail = row.detail { LedgerRow(label: "Detail", value: detail) }
            }
        }
    }

    @ViewBuilder private func routes(_ evidence: Evidence) -> some View {
        if evidence.snapshot.pipeline?.pipelines == nil {
            LedgerRow(label: "Route components", value: nil)
        } else if !evidence.sourceCurrent("pipeline-router") {
            Treatment.unknown("Route components are not current.")
        } else if evidence.snapshot.pipeline?.pipelines?.isEmpty == true {
            Treatment.empty("No route components", "The current router sample has no route components.")
        } else {
            identifiedRows(routeLines(evidence), "route component") { row in
                LedgerRow(label: "Route", value: row.id)
                LedgerRow(label: "State", value: row.state)
                LedgerRow(label: "Host", value: row.host)
                LedgerRow(label: "Client", value: row.client)
                LedgerRow(label: "Layout", value: row.layout)
                LedgerRow(label: "Model", value: row.model)
            }
        }
    }

    @ViewBuilder private func markers(_ evidence: Evidence) -> some View {
        if let pipeline = evidence.snapshot.pipeline {
            if evidence.sourceCurrent("pipeline-router") {
                LedgerRow(label: "Marker", value: markerWord(pipeline))
                LedgerRow(label: "Marker owner", value: token(pipeline.pendingMarkerOwner))
                LedgerRow(label: "Marker attribution", value: token(pipeline.pendingMarkerAttributedTo))
                LedgerRow(label: "Marker age", value: seconds(pipeline.pendingMarkerAgeSeconds))
                LedgerRow(label: "Recovery", value: recoveryWord(pipeline.recoveryRequired))
                LedgerRow(label: "Pipeline stage", value: token(pipeline.stage))
            } else {
                Treatment.unknown("Pipeline markers are not current.")
            }
        } else {
            LedgerRow(label: "Pipeline markers", value: nil)
        }
    }

    @ViewBuilder private var readinessRows: some View {
        switch readiness {
        case .loading:
            Treatment.loading(loadingDetail)
        case .failed(let reason):
            Treatment.failed(reason, retry: refresh)
        case .value(let page):
            readinessValue(page)
        }
    }

    private var loadingDetail: String {
        if case .observing = phase { return "Waiting for cached readiness." }
        return phase.detail
    }

    @ViewBuilder private func readinessValue(_ page: ReadinessPage) -> some View {
        let current = page.isCurrent(at: now)
        if current {
            LedgerRow(label: "Cached status", value: "Observed")
        } else if let date = staleReadinessDate(page) {
            Treatment.stale(date)
        } else {
            Treatment.unknown(unknownReadiness(page))
        }
        LedgerRow(label: "Setup", value: setupWord(page.setupState))
        LedgerRow(label: "Inference readiness", value: "Unknown")
        LedgerRow(label: "Reason", value: token(page.reasonCode))
        if current {
            LedgerRow(label: "Age", value: ageSince(page.sampledAt))
            if let at = page.sampledAt {
                LedgerRow(label: "Sampled", value: Date(timeIntervalSince1970: at).formatted(date: .abbreviated, time: .standard))
            }
            if let message = blankToNil(page.message) {
                Text(message).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            }
            readinessMachines(page)
        }
    }

    private func staleReadinessDate(_ page: ReadinessPage) -> Date? {
        guard let sampled = page.sampledAt, Freshness.age(sampled, at: now) != nil,
              page.reasonCode == "stale" || (page.status == "observed" && !page.isCurrent(at: now)) else { return nil }
        return Date(timeIntervalSince1970: sampled)
    }

    @ViewBuilder private func readinessMachines(_ page: ReadinessPage) -> some View {
        if page.machines.isEmpty {
            Treatment.empty("No readiness machines", "The current cached observation lists no machines.")
        } else {
            identifiedRows(machineLines(page), "readiness machine") { row in
                LedgerRow(label: "\(row.label) state", value: row.state)
                LedgerRow(label: "\(row.label) reason", value: row.reason)
            }
        }
    }

    @ViewBuilder private func identifiedRows<Row: Identifiable, Content: View>(
        _ rows: [Row]?, _ kind: String, @ViewBuilder content: @escaping (Row) -> Content
    ) -> some View {
        if let rows {
            if Set(rows.map(\.id)).count == rows.count {
                ForEach(rows, content: content)
            } else {
                Treatment.unknown("A \(kind) identity is duplicated.")
            }
        } else {
            Treatment.unknown("A \(kind) has no identity.")
        }
    }

    @ViewBuilder private var remedyRows: some View {
        LedgerRow(label: "Reviewed repair", value: ownerActionsEnabled ? "Permitted" : "Unavailable")
        LedgerRow(label: "Headless direction", value: headlessWord)
        if ownerActionsEnabled {
            remedyButton("Repair local API") { repair(.local) }
            remedyButton("Repair routing") { repair(.route) }
            remedyButton("Repair Nisi Inference") { repair(.nisi) }
            if let on = headlessOn {
                remedyButton(on ? "Turn headless mode on" : "Turn headless mode off") { headless(on) }
            }
        }
        if case .failed = readiness {
            EmptyView()
        } else {
            Button("Refresh readiness", action: refresh)
        }
    }

    private func remedyButton(_ title: String, action: @escaping () -> Void) -> some View {
        Button(title, action: action).accessibilityHint("Starts a reviewed request")
    }

    private var headlessWord: String {
        guard let on = headlessOn else { return ownerActionsEnabled ? "Unknown" : "Unavailable" }
        return on ? "On" : "Off"
    }

    private func failureLines(_ evidence: Evidence) -> [FailureLine] {
        var seen = Set<String>()
        return (evidence.snapshot.collectorDiagnostics ?? []).compactMap { row in
            let id = "\(row.stage)|\(row.code)|\(row.failedAt)"
            guard seen.insert(id).inserted else { return nil }
            return FailureLine(id: id, stage: row.stage, code: row.code,
                               age: ageSince(row.failedAt), successAge: ageSince(row.lastSuccessfulSampleAt))
        }
    }

    private func sourceLines(_ evidence: Evidence) -> [SourceLine] {
        var counts: [String: Int] = [:]
        for source in evidence.snapshot.sources { counts[source.id, default: 0] += 1 }
        var seen = Set<String>()
        return evidence.snapshot.sources.compactMap { source in
            guard seen.insert(source.id).inserted else { return nil }
            guard counts[source.id] == 1 else {
                return SourceLine(id: source.id, state: "Unknown", age: nil, route: nil, endpoint: nil,
                                  listener: nil, detail: "Duplicate source ID. The observation is ambiguous.")
            }
            if evidence.sourceCurrent(source.id) {
                return SourceLine(id: source.id, state: stateWord(source.state),
                                  age: seconds(sourceAge(source)),
                                  route: blankToNil(source.route), endpoint: blankToNil(source.endpoint),
                                  listener: blankToNil(source.verifiedListener?.kind), detail: blankToNil(source.detail))
            }
            let measured = seconds(source.observationAgeSeconds) ?? seconds(source.ageSeconds)
            return SourceLine(id: source.id, state: offlineSource(source, in: evidence), age: measured == nil ? nil : "Unknown",
                              route: nil, endpoint: nil, listener: nil, detail: blankToNil(source.detail))
        }
    }

    private func routeLines(_ evidence: Evidence) -> [RouteLine]? {
        let states = Dictionary(evidence.workloads.map { ($0.id, $0.state) }, uniquingKeysWith: { current, _ in current })
        var rows: [RouteLine] = []
        for route in evidence.snapshot.pipeline?.pipelines ?? [] {
            guard let runId = route.runId, blankToNil(runId) != nil else { return nil }
            let scoped = route.host == "mac" || route.host == "windows" ? route.host : nil
            let id = "route:\(scoped ?? "unscoped"):\(runId)"
            let matched = states[id]
            rows.append(RouteLine(id: id,
                                  state: matched == nil ? unavailableWord(route.status) : stateWord(matched),
                                  host: scoped ?? blankToNil(route.host).map { "Unscoped \($0)" } ?? "Unknown",
                                  client: matched == nil ? "Unknown" : token(route.client),
                                  layout: matched == nil ? "Unknown" : token(route.layout),
                                  model: matched == nil ? "Unknown" : token(route.requestedModel ?? route.model)))
        }
        return rows
    }

    private func machineLines(_ page: ReadinessPage) -> [MachineLine]? {
        let identities = page.machines.map { [$0.id, $0.host, $0.platform].map(blankToNil) }
        var labels = identities.compactMap { $0.compactMap { $0 }.last }
        guard labels.count == page.machines.count else { return nil }
        var unqualified = Dictionary(grouping: labels.indices, by: { labels[$0] })
        var conflicts = unqualified.filter { $0.value.count > 1 }.map(\.key)
        while let label = conflicts.popLast() {
            for index in unqualified.removeValue(forKey: label) ?? [] {
                labels[index] = zip(["ID", "Host", "Platform"], identities[index]).compactMap { name, value in
                    value.map { "\(name) \($0)" }
                }.joined(separator: ", ")
                if unqualified[labels[index]] != nil { conflicts.append(labels[index]) }
            }
        }
        let groups = Dictionary(grouping: labels, by: { $0 })
        let byIdentity = Dictionary(grouping: identities.indices, by: { identities[$0] })
        return page.machines.indices.compactMap { index in
            let machine = page.machines[index]
            let label = labels[index]
            let id = identities[index].map { $0.map { "\($0.count):\($0)" } ?? "-" }.joined()
            if groups[label]?.count != 1 {
                guard let same = byIdentity[identities[index]], same.first == index else { return nil }
                let reason = same.count > 1 ? "A readiness machine identity is duplicated." : "Readiness machine label is ambiguous."
                return MachineLine(id: id, label: label, state: "Unknown", reason: reason)
            }
            return MachineLine(id: id, label: label, state: stateWord(machine.state), reason: token(machine.reasonCode))
        }
    }

    private func setupWord(_ state: String) -> String {
        switch state {
        case "fresh": return "Observed"
        case "expired": return "Stale"
        case "absent": return "Absent"
        case "invalid": return "Invalid"
        case "unknown": return "Unknown"
        default: return "Unavailable"
        }
    }

    private func stateWord(_ value: String?) -> String {
        switch value?.lowercased() {
        case "up": return "Up"
        case "down": return "Down"
        case "live": return "Live"
        case "recorded": return "Recorded"
        case "running": return "Running"
        case "waiting", "queued": return "Queued"
        case "admitting": return "Admitting"
        case "blocked": return "Blocked"
        case "stale", "expired": return "Stale"
        case "absent": return "Absent"
        case "invalid": return "Invalid"
        case "unavailable", "unreachable": return "Unavailable"
        case "observed", "fresh": return "Observed"
        case "unknown", "not_measured", "not-measured", "", nil: return "Unknown"
        default: return "Unknown"
        }
    }

    private func offlineSource(_ source: Snapshot.Source, in evidence: Evidence) -> String {
        if sourceExpired(source, in: evidence) { return "Stale" }
        switch source.state?.lowercased() {
        case "live", "recorded", "stale", "expired": return "Unknown"
        default: return unavailableWord(source.state)
        }
    }

    private func unavailableWord(_ status: String?) -> String {
        switch status?.lowercased() {
        case "stale", "expired": return "Stale"
        case nil, "", "unknown", "unverified", "not_measured", "not-measured": return "Unknown"
        default: return "Unavailable"
        }
    }

    private func markerWord(_ pipeline: Snapshot.Pipeline) -> String {
        if pipeline.pendingMarkerUnreadable == true { return "Unavailable" }
        if pipeline.pendingMarkerObserved == true { return "Observed" }
        if pipeline.pendingMarkerObserved == false { return "Absent" }
        return "Unknown"
    }

    private func recoveryWord(_ value: Bool?) -> String {
        switch value {
        case true: return "Required"
        case false: return "Clear"
        case nil: return "Unknown"
        }
    }

    private func unknownReadiness(_ page: ReadinessPage) -> String {
        if let sampled = page.sampledAt, sampled > now { return "Readiness clock skew." }
        switch page.reasonCode {
        case "clock_skew": return "Readiness clock skew."
        case "not_observed": return "Readiness has not been observed."
        default: return "Cached readiness is unknown."
        }
    }

    private func blankToNil(_ value: String?) -> String? {
        guard let value else { return nil }
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    private func token(_ value: String?) -> String {
        guard let trimmed = blankToNil(value), trimmed != "-", trimmed != "?", !trimmed.contains("?") else { return "Unknown" }
        return trimmed
    }

    private func seconds(_ value: Double?) -> String? {
        guard let value, value.isFinite, value >= 0 else { return nil }
        return "\(value.formatted()) s"
    }

    private func ageSince(_ timestamp: Double?) -> String? {
        seconds(Freshness.age(timestamp, at: now))
    }
}
