import SwiftUI

struct ActivityScreen: View {
    let evidence: Evidence
    let query: String
    @Binding var selection: String?
    let disconnected: [String]
    let dismiss: (String) -> Void
    @Environment(\.textScale) private var scale

    private typealias Field = (label: String, value: String?)

    private struct Item: Identifiable {
        let id: String
        let kind: String
        let state: String
        let line: String
        let spoken: String
    }

    private struct RowStyle: ButtonStyle {
        @Environment(\.isFocused) private var focused
        let selected: Bool

        func makeBody(configuration: Configuration) -> some View {
            configuration.label
                .overlay(Rectangle().stroke(Color.primary, lineWidth: focused ? 3 : (selected ? 2 : 0)))
                .overlay(Rectangle().inset(by: -4).stroke(focused ? Jaryo.copper : Color.clear, lineWidth: 3))
        }
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Jaryo.section) {
                StatusLabel(title: answerTitle, detail: answerDetail)
                counts
                if searchMiss {
                    Treatment.empty("No activity rows match this search", "The search missed current, queued, blocked, historical, disconnected and unknown labels. Clear the search to see every row.")
                } else {
                    selectableRows
                    recorded
                    clientsBlock
                }
                selectedDetail
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.bottom, Jaryo.inset)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }

    private var zeroDisagrees: Bool {
        evidence.currentRunCount == 0 && evidence.workloads.contains { ["running", "admitting", "queued"].contains($0.state) }
    }

    private var queuedDisagrees: Bool {
        zeroDisagrees || (evidence.snapshot.activity?.currentEvidence?.queued == 0 && evidence.workloads.contains { $0.state == "queued" })
    }

    private var answerTitle: String {
        switch evidence.freshness {
        case .stale:
            return "Stale"
        case .unknown:
            return "Unknown"
        case .current:
            guard let count = evidence.currentRunCount,
                  let running = evidence.snapshot.activity?.currentEvidence?.running,
                  let queued = evidence.snapshot.activity?.currentEvidence?.queued else { return "Unknown" }
            if running > 0 { return "Running" }
            if queued > 0 { return "Queued" }
            guard let jobs = evidence.inFlightJobCount else { return "Unknown" }
            if jobs > 0 { return "In flight" }
            return count == 0 && jobs == 0 && evidence.workloads.isEmpty && disconnected.isEmpty ? "Idle" : "Unknown"
        }
    }

    private var answerDetail: String {
        switch evidence.freshness {
        case .stale:
            if let when = recordedTime(evidence.snapshot.fullSampledAt) {
                return "Historical observation from \(when). Nothing in this sample is a current reading. Listed rows were merely recorded or are unknown."
            }
            return "Nothing in this sample is a current reading. Listed rows were merely recorded or are unknown."
        case .unknown:
            return "Current activity is unknown because the sample clock is missing or invalid. Recorded rows are not live activity."
        case .current:
            var parts: [String] = []
            if let runs = evidence.currentRunCount, !zeroDisagrees {
                parts.append("\(runs) current \(runs == 1 ? "run" : "runs") in this sample.")
                if let queued = evidence.snapshot.activity?.currentEvidence?.queued, !queuedDisagrees {
                    parts.append("\(queued) queued \(queued == 1 ? "run" : "runs").")
                } else {
                    parts.append("Queued runs are unknown.")
                }
            } else {
                parts.append("Current runs are unknown.")
                if zeroDisagrees { parts.append("Queued runs are unknown.") }
            }
            if evidence.snapshot.windowsJobs == nil {
                parts.append("In-flight jobs are not measured.")
            } else if let jobs = evidence.inFlightJobCount {
                parts.append("\(jobs) in-flight \(jobs == 1 ? "job" : "jobs").")
            } else {
                parts.append("In-flight jobs are unknown.")
            }
            let named = evidence.workloads.filter { ["running", "admitting", "in flight", "queued", "blocked"].contains($0.state) }
            if !named.isEmpty {
                parts.append(named.map { "\($0.id) is \(stateWord($0.state).lowercased())" }.joined(separator: ". ") + ".")
            }
            if let clients = evidence.recordedClients, !clients.isEmpty {
                parts.append("Client identity was recorded and does not show activity.")
            } else if evidence.recordedClients == nil {
                parts.append("Client records are not measured.")
            }
            return parts.joined(separator: " ")
        }
    }

    private var counts: some View {
        VStack(alignment: .leading, spacing: 0) {
            LedgerRow(label: "Current runs", value: currentRunsValue)
            LedgerRow(label: "Running", value: runningValue)
            LedgerRow(label: "Queued runs", value: queuedValue)
            LedgerRow(label: "In-flight jobs", value: jobsValue)
            LedgerRow(label: "Historical runs", value: historicalRunValue)
            LedgerRow(label: "Recorded events", value: eventsValue)
        }
    }

    private var currentRunsValue: String {
        guard evidence.fullFresh, let count = evidence.currentRunCount, count > 0 || !zeroDisagrees else { return "Unknown" }
        return "\(count) runs"
    }

    private var runningValue: String {
        guard evidence.fullFresh, evidence.currentRunCount != nil, !zeroDisagrees,
              let running = evidence.snapshot.activity?.currentEvidence?.running else { return "Unknown" }
        if running == 0 && evidence.workloads.contains(where: { $0.state == "running" || $0.state == "admitting" }) {
            return "Unknown"
        }
        return "\(running) runs"
    }

    private var queuedValue: String {
        guard evidence.fullFresh, evidence.currentRunCount != nil,
              let queued = evidence.snapshot.activity?.currentEvidence?.queued, !queuedDisagrees else { return "Unknown" }
        return "\(queued) runs"
    }

    private var jobsValue: String? {
        guard evidence.fullFresh else { return "Unknown" }
        guard evidence.snapshot.windowsJobs != nil else { return nil }
        guard let count = evidence.inFlightJobCount else { return "Unknown" }
        return "\(count) jobs"
    }

    private var historicalRunValue: String? {
        guard let activity = evidence.snapshot.activity else { return nil }
        guard let keys = activity.completeHistoryKeys else { return "Unknown" }
        if keys.isEmpty { return unknownRuns.isEmpty ? "0 runs" : "Unknown" }
        return keys.count == recordedRuns.count ? "\(recordedRuns.count) runs" : "Unknown"
    }

    private var eventsValue: String? {
        evidence.snapshot.events.map { "\($0.count) events" }
    }

    private var verifiedEmpty: Bool {
        needle.isEmpty && evidence.fullFresh && evidence.currentRunCount == 0 && evidence.inFlightJobCount == 0 && evidence.workloads.isEmpty && disconnected.isEmpty
    }

    private var emptyNext: String {
        guard let history = evidence.snapshot.activity?.completeHistoryKeys else {
            return "Current counts are complete. History coverage is unknown."
        }
        let noHistory = history.isEmpty && recordedRuns.isEmpty
            && unknownRuns.isEmpty && evidence.snapshot.events?.isEmpty == true
        return noHistory
            ? "Counts are complete and no history was recorded."
            : "Counts are complete. Recorded rows, if any, are listed below."
    }

    @ViewBuilder private var selectableRows: some View {
        if verifiedEmpty {
            Treatment.empty("No current work", emptyNext)
        } else if items.isEmpty && needle.isEmpty {
            Treatment.unknown(evidence.fullFresh ? "No workload rows are in this sample. Incomplete counts cannot establish that nothing is running." : "Workload rows cannot be read as current activity.")
        } else {
            ForEach(items) { item in
                select(item)
            }
        }
    }

    private func select(_ item: Item) -> some View {
        VStack(spacing: 0) {
            Button {
                selection = item.id
            } label: {
                VStack(alignment: .leading, spacing: 4) {
                    Text(item.kind).font(Jaryo.font(.ui, scale: scale))
                    ViewThatFits(in: .horizontal) {
                        HStack(alignment: .firstTextBaseline) {
                            Text(item.id).font(Jaryo.font(.body, scale: scale, figures: true)).fixedSize()
                            Spacer(minLength: Jaryo.inset)
                            Text(item.state).fixedSize()
                        }
                        VStack(alignment: .leading, spacing: 4) {
                            Text(item.id).font(Jaryo.font(.body, scale: scale, figures: true))
                                .fixedSize(horizontal: false, vertical: true)
                            Text(item.state)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    Text(item.line).fixedSize(horizontal: false, vertical: true)
                    if selection == item.id { Text("Selected") }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.vertical, Jaryo.gap)
                .contentShape(Rectangle())
            }
            .buttonStyle(RowStyle(selected: selection == item.id))
            .accessibilityLabel(item.spoken + (selection == item.id ? ", selected" : ""))
            .accessibilityAddTraits(selection == item.id ? .isSelected : [])
            Divider()
        }
    }

    @ViewBuilder private var recorded: some View {
        if !filteredRecorded.isEmpty || !filteredUnknown.isEmpty || !filteredEvents.isEmpty {
            StatusLabel(title: "Recorded", detail: "These rows were recorded. They do not show what is running now.")
            ForEach(Array(filteredRecorded.enumerated()), id: \.offset) { _, run in recordedRows(historicalFields(run)) }
            ForEach(Array(filteredUnknown.enumerated()), id: \.offset) { _, run in recordedRows(unknownFields(run)) }
            ForEach(Array(filteredEvents.enumerated()), id: \.offset) { _, event in recordedRows(eventFields(event)) }
        }
    }

    private func ledger(_ fields: [Field]) -> some View {
        ForEach(fields, id: \.label) { field in
            LedgerRow(label: field.label, value: field.value)
        }
    }

    private func recordedRows(_ fields: [Field]) -> some View {
        VStack(alignment: .leading, spacing: 0) { ledger(fields) }
            .accessibilityElement(children: .combine)
    }

    private func historicalFields(_ run: Snapshot.Run) -> [Field] {
        [("Historical run", run.runId), ("Attempt", run.attemptId.map(word) ?? "Unknown"),
         ("Recorded calls", boundPhrase(run)), ("Recorded", recordedTime(run.recordedAt))]
    }

    private func unknownFields(_ run: Snapshot.Run) -> [Field] {
        [("Unknown run", run.runId), ("Status", "Unknown"), ("Recorded", recordedTime(run.recordedAt))]
    }

    private func eventFields(_ event: Snapshot.Event) -> [Field] {
        [("Historical event", word(event.label)), ("Kind", word(event.kind)),
         ("Recorded state", word(event.state)), ("Recorded", recordedTime(event.at)),
         ("Model", word(event.model)), ("Host", word(event.host))]
    }

    private var clientsBlock: some View {
        VStack(alignment: .leading, spacing: 0) {
            StatusLabel(
                title: evidence.recordedClients == nil ? "Clients" : "Recorded clients",
                detail: evidence.recordedClients == nil
                    ? "Client records are not measured. Identity alone would not show activity."
                    : "Client identity alone says nothing about activity."
            )
            LedgerRow(label: "Clients", value: evidence.clientMetadataFailed ? "Unknown" :
                evidence.recordedClients.map { "\(Set($0.map(\.id)).count) clients" })
            ForEach(filteredClients, id: \.id) { client in recordedRows(client.fields) }
        }
    }

    private func clientFields(_ client: Snapshot.Client, ambiguous: Bool) -> [Field] {
        if ambiguous {
            return [("Client", client.id), ("Activity", "Unknown"), ("Reason", "Duplicate client ID. The record is ambiguous.")]
        }
        let age = client.recordedAge(at: evidence.now)
        return [("Client", client.label ?? client.id), ("Identity", client.id), ("Activity", "Unknown"),
                ("Recorded model", age == nil ? "Unknown" : (client.model ?? "Unknown")),
                ("Model record age", age.map { "\($0.formatted()) s" })]
    }

    @ViewBuilder private var selectedDetail: some View {
        if let id = selection {
            if let workload = evidence.workloads.first(where: { $0.id == id }) {
                workloadDetail(workload)
            } else if disconnected.contains(id) {
                retainedDetail(id)
            } else {
                Treatment.unknown("This workload is absent from the current sample.")
                Button("Clear selection") { selection = nil }
            }
        }
    }

    private func workloadDetail(_ workload: Evidence.Workload) -> some View {
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            StatusLabel(title: stateWord(workload.state), detail: "\(workload.id). Only bound calls for the current attempt are shown.")
            ledger(workloadFields(workload))
            if let attempt = workload.attemptId, !attempt.isEmpty {
                ForEach(Array(workload.calls.enumerated()), id: \.offset) { index, call in
                    ledger(callFields(index, call))
                }
            } else {
                Text("Attempt detail discarded.")
            }
            Button("Clear selection") { selection = nil }
        }
        .id(workload.attemptId ?? "no-attempt")
        .textSelection(.enabled)
    }

    private func workloadFields(_ workload: Evidence.Workload) -> [Field] {
        [("Workload", workload.id), ("Run", workload.runId), ("Attempt", workload.attemptId.map(word) ?? "Unknown"),
         ("Host", workload.host.map(word) ?? "Unknown"), ("Route client", workload.client.map(word) ?? "Unknown"),
         ("Model", workload.model), ("Bound calls", workload.run.map(boundPhrase) ?? "Unknown")]
    }

    private func callFields(_ index: Int, _ call: Snapshot.Call) -> [Field] {
        let label = "Call \(index + 1)"
        return [("\(label) role", call.role.map(word) ?? "Unknown"), ("\(label) requested model", call.requestedModel),
                ("\(label) served model", call.servedModel), ("\(label) tokens", call.totalTokens.map { "\($0) tokens" })]
    }

    private func retainedDetail(_ id: String) -> some View {
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            StatusLabel(title: "Disconnected", detail: "Retained workload \(id) is absent from this sample.")
            Button("Dismiss retained workload") {
                selection = nil
                dismiss(id)
            }
            .buttonStyle(PrimaryAction())
            .accessibilityLabel("Dismiss retained workload \(id), disconnected")
            Button("Clear selection") { selection = nil }
        }
    }

    private var needle: String {
        query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }

    private var searchMiss: Bool {
        !needle.isEmpty && items.isEmpty && filteredRecorded.isEmpty && filteredUnknown.isEmpty && filteredEvents.isEmpty && filteredClients.isEmpty
    }

    private func matches(_ parts: @autoclosure () -> [String?], fields: @autoclosure () -> [Field] = []) -> Bool {
        let term = needle
        let contains = { (text: String?) in text?.lowercased().contains(term) == true }
        return term.isEmpty || parts().contains(where: contains) || fields().contains { label, value in
            let shown = value ?? "Not measured"
            return contains(label) || contains(shown) || contains("\(label) \(shown)")
        }
    }

    private var items: [Item] {
        let workloads = evidence.workloads
        let covered = Set(workloads.map(\.id))
        let rows = workloads.sorted { rank($0.state) < rank($1.state) }.compactMap(item(for:))
        let retained = disconnected.filter { !covered.contains($0) }.map(disconnectedItem).filter {
            matches([$0.id, $0.kind, $0.state, $0.line, "Selected"])
        }
        return rows + retained
    }

    private func item(for workload: Evidence.Workload) -> Item? {
        let kind = kind(for: workload.state)
        let state = stateWord(workload.state)
        let line = lineParts(for: workload).joined(separator: ", ")
        let hasAttempt = workload.attemptId?.isEmpty == false
        let parts = [kind, state, line, "Selected", workload.id, workload.runId, workload.state, workload.model,
                     workload.client, workload.host, workload.attemptId, hasAttempt ? nil : "Attempt detail discarded."]
        if !matches(parts, fields: workloadFields(workload)) {
            guard hasAttempt, workload.calls.enumerated().contains(where: { index, call in
                matches(callMetadata(call), fields: callFields(index, call))
            }) else { return nil }
        }
        return Item(id: workload.id, kind: kind, state: state, line: line, spoken: "\(kind), \(workload.id), \(state), \(line)")
    }

    private func disconnectedItem(_ id: String) -> Item {
        Item(id: id, kind: "Disconnected", state: "Disconnected", line: "Retained workload absent from this sample", spoken: "Disconnected, \(id), retained workload absent from this sample")
    }

    private func lineParts(for workload: Evidence.Workload) -> [String] {
        let model = workload.model.map { "Model \($0)" } ?? "Model not measured"
        let host = workload.host.map { "Host \($0)" } ?? "Host unknown"
        let attempt = workload.attemptId.map { "Attempt \($0)" } ?? "Attempt unknown"
        let calls = workload.run.map(boundPhrase) ?? "Calls unknown"
        return [model, host, attempt, calls]
    }

    private func tokenPhrase(_ calls: [Snapshot.Call], complete: Bool) -> String {
        guard !calls.isEmpty else { return complete ? "0 calls" : "Calls unknown" }
        let callUnit = (complete ? "" : "reported ") + (calls.count == 1 ? "call" : "calls")
        var tokens = 0
        for call in calls {
            guard let total = call.totalTokens, total <= Int.max - tokens else {
                return "\(calls.count) \(callUnit), tokens not measured"
            }
            tokens += total
        }
        return "\(calls.count) \(callUnit), \(tokens) \(tokens == 1 ? "token" : "tokens")"
    }

    private func kind(for state: String) -> String {
        switch state {
        case "running", "admitting", "in flight": return "Current"
        case "queued": return "Queued"
        case "blocked": return "Blocked"
        default: return "Unknown"
        }
    }

    private func rank(_ state: String) -> Int {
        switch state {
        case "running", "admitting", "in flight": return 0
        case "queued": return 1
        case "blocked": return 2
        default: return 3
        }
    }

    private func stateWord(_ state: String) -> String {
        switch state {
        case "running": return "Running"
        case "queued": return "Queued"
        case "blocked": return "Blocked"
        case "in flight": return "In flight"
        case "admitting": return "Admitting"
        case "stale": return "Stale"
        default: return "Unknown"
        }
    }

    private var recordedRuns: [Snapshot.Run] {
        guard let keys = evidence.snapshot.activity?.historyKeys else { return [] }
        let keySet = Set(keys)
        return evidence.snapshot.activity?.runs.filter { run in
            guard let key = run.traceKey, keySet.contains(key) else { return false }
            return !evidence.isCurrent(run)
        } ?? []
    }

    private var unknownRuns: [Snapshot.Run] {
        let historical = Set(recordedRuns.map(\.runId))
        let covered = Set(evidence.workloads.map(\.runId))
        return evidence.snapshot.activity?.runs.filter { run in
            !evidence.isCurrent(run) && !historical.contains(run.runId) && !covered.contains(run.runId)
        } ?? []
    }

    private func callMetadata(_ call: Snapshot.Call) -> [String?] {
        [call.parentRunId, call.attemptId, call.role, call.requestedModel, call.servedModel,
         call.model, call.state, call.status, call.totalTokens.map(String.init)]
    }

    private func runMetadata(_ run: Snapshot.Run) -> [String?] {
        [run.runId, run.attemptId, run.client, run.host, run.traceKey, run.layout, run.source,
         run.status, run.stage, run.activity, run.recordedAt.map { String($0) },
         run.livenessObservedAt.map { String($0) }] + run.boundCalls.flatMap(callMetadata)
    }

    private var filteredRecorded: [Snapshot.Run] {
        recordedRuns.filter { matches(runMetadata($0), fields: historicalFields($0)) }
    }

    private var filteredUnknown: [Snapshot.Run] {
        unknownRuns.filter { matches(runMetadata($0), fields: unknownFields($0)) }
    }

    private var filteredEvents: [Snapshot.Event] {
        evidence.snapshot.events?.filter {
            matches([$0.label, $0.kind, $0.state, $0.model, $0.host, $0.before, String($0.at)], fields: eventFields($0))
        } ?? []
    }

    private func clientMetadata(_ client: Snapshot.Client) -> [String?] {
        var parts = [client.id, client.label, client.model, client.modelState, client.activity,
                     client.source, client.observedAt.map { String($0) }]
        for model in client.models ?? [] {
            parts += [model.id, model.modelState, model.source, model.observedAt.map { String($0) }]
        }
        return parts
    }

    private var filteredClients: [(id: String, fields: [Field])] {
        let clients = evidence.recordedClients ?? []
        var groups = Dictionary(grouping: clients, by: \.id)
        var rows: [(id: String, fields: [Field])] = []
        for client in clients {
            guard let group = groups.removeValue(forKey: client.id) else { continue }
            let fields = clientFields(client, ambiguous: group.count > 1)
            if matches(["Recorded clients"] + group.flatMap(clientMetadata), fields: fields) {
                rows.append((client.id, fields))
            }
        }
        return rows
    }

    private func boundPhrase(_ run: Snapshot.Run) -> String {
        guard let attempt = run.attemptId, !attempt.isEmpty else { return "Unknown" }
        return tokenPhrase(run.boundCalls, complete: run.callsComplete)
    }

    private func word(_ text: String) -> String {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? "Unknown" : trimmed
    }

    private func recordedTime(_ seconds: Double?) -> String? {
        guard let seconds, seconds.isFinite, seconds >= 0 else { return nil }
        return Date(timeIntervalSince1970: seconds).formatted(date: .abbreviated, time: .standard)
    }
}
