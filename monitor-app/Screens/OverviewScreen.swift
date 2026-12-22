import SwiftUI

struct OverviewScreen: View {
    let evidence: Evidence
    let query: String
    let inspect: (String) -> Void
    let navigate: (SectionID) -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Jaryo.section) {
                StatusLabel(title: verifiedEmpty ? "No lane observations" : evidence.headline, detail: answerDetail)
                summary
                lanes
                actions
            }
            .frame(maxWidth: .infinity, alignment: .topLeading)
        }
    }

    private var needle: String {
        query.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var verifiedEmpty: Bool {
        evidence.fullFresh && evidence.coverageReason() == "No lane observations."
    }

    private var coverage: (word: String, detail: String) {
        guard let reason = evidence.coverageReason() else { return ("Complete", "Coverage complete.") }
        switch reason {
        case "Partial coverage.":
            guard evidence.freshness == .stale else { return ("Partial", reason) }
            let unresolved = evidence.lanes.contains { $0.state == "unknown" || $0.state == "stale" }
            return unresolved ? ("Stale, partial", "Stale. \(reason)") : ("Stale", "Stale.")
        case "No lane observations.":
            if verifiedEmpty { return ("Empty", reason) }
            return evidence.freshness == .stale ? ("Stale", "Stale.") : ("Unknown", "Unknown.")
        case "Registry incomplete or expired.": return ("Incomplete", reason)
        default: return ("Unknown", reason)
        }
    }

    private var answerDetail: String {
        let memory = evidence.memoryLevel.map { "Memory \(memoryWord($0))." } ?? "Memory unknown."
        return [coverage.detail, memory, memoryReasonsDetail].joined(separator: " ")
    }

    private var currentReasons: [String]? {
        guard evidence.memoryFresh, let reasons = evidence.snapshot.memory?.reasons else { return nil }
        return reasons.filter { !$0.isEmpty }
    }

    private var memoryReasonsDetail: String {
        guard let reasons = currentReasons else { return "Memory reasons not measured." }
        if reasons.isEmpty { return "No memory reasons." }
        return "Memory reasons \(reasons.joined(separator: ", "))."
    }

    private var memoryReasonsValue: String? {
        guard let reasons = currentReasons else { return nil }
        return reasons.isEmpty ? "None" : reasons.joined(separator: ", ")
    }

    private var answeringValue: String? {
        if verifiedEmpty { return "No lanes observed" }
        if let count = evidence.answering {
            return "\(count) of \(evidence.lanes.count) lanes"
        }
        return evidence.freshness == .stale ? "Stale" : "Unknown"
    }

    private var registryWord: String? {
        guard !evidence.registryComplete, let registry = evidence.snapshot.fleetState?.registry else { return nil }
        return registry.reason == "registry_invalid" ? "Invalid" : "Unknown"
    }

    private var summary: some View {
        VStack(alignment: .leading, spacing: 0) {
            LedgerRow(label: "Coverage", value: coverage.word)
            LedgerRow(label: "Endpoints answering", value: answeringValue)
            if count("endpoint unavailable") > 0 {
                LedgerRow(label: "Unavailable lanes", value: "\(count("endpoint unavailable")) lanes")
            }
            if count("stale") > 0 {
                LedgerRow(label: "Stale lanes", value: "\(count("stale")) lanes")
            }
            if count("unknown") > 0 {
                LedgerRow(label: "Unknown lanes", value: "\(count("unknown")) lanes")
            }
            LedgerRow(label: "Memory", value: evidence.memoryLevel.map(memoryWord) ?? "Unknown")
            LedgerRow(label: "Memory reasons", value: memoryReasonsValue)
            if let registryWord {
                LedgerRow(label: "Registry", value: registryWord)
            }
        }
    }

    private var visibleLanes: [Evidence.Reading] {
        let rows = needle.isEmpty ? evidence.lanes : evidence.lanes.filter(matches)
        return rows.enumerated().sorted { left, right in
            let order = rank(left.element.state)
            let other = rank(right.element.state)
            if order != other { return order < other }
            return left.offset < right.offset
        }.map(\.element)
    }

    private var lanes: some View {
        VStack(alignment: .leading, spacing: 0) {
            if evidence.lanes.isEmpty {
                emptyLanes
            } else if visibleLanes.isEmpty {
                Treatment.empty("No endpoints match this search", "Clear search to see every lane in this sample.")
            } else {
                if !needle.isEmpty {
                    LedgerRow(label: "Search matches", value: "\(visibleLanes.count) of \(evidence.lanes.count) lanes")
                }
                ForEach(visibleLanes) { lane in
                    Button {
                        inspect(lane.id)
                    } label: {
                        LedgerRow(label: lane.label, value: laneReading(lane))
                    }
                    .buttonStyle(.plain)
                    .contentShape(Rectangle())
                    .accessibilityLabel(spoken(lane))
                    .accessibilityHint("Shows this endpoint in Machines")
                }
            }
        }
    }

    @ViewBuilder private var emptyLanes: some View {
        if verifiedEmpty {
            Treatment.empty("No lane observations", "Open Diagnostics to review absent endpoints.")
        } else if evidence.snapshot.fleetState != nil, evidence.freshness == .stale, let at = evidence.snapshot.fullSampledAt {
            Treatment.stale(Date(timeIntervalSince1970: at))
        } else {
            Treatment.unknown(evidence.coverageReason() ?? "Endpoint coverage unknown.")
        }
    }

    private var actions: some View {
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            Button("Open Models") { navigate(.models) }
            Button("Open Activity") { navigate(.activity) }
            Button("Open Diagnostics") { navigate(.diagnostics) }
        }
    }

    private func count(_ state: String) -> Int {
        evidence.lanes.filter { $0.state == state }.count
    }

    private func matches(_ lane: Evidence.Reading) -> Bool {
        let parent = lane.parentId.flatMap { id in evidence.machines.first { $0.id == id }?.label }
        let fields = [lane.id, lane.label, lane.state, laneReading(lane), lane.reason, lane.fact.source, parent]
        return fields.compactMap { $0 }.contains { $0.localizedCaseInsensitiveContains(needle) }
    }

    private func laneReading(_ lane: Evidence.Reading) -> String {
        var parts = [statusWord(lane.state)]
        if let reason = lane.reason, !reason.isEmpty, reason != "stale" {
            parts.append(reason.replacingOccurrences(of: "_", with: " "))
        }
        if lane.state == "stale", let observed = lane.fact.observedAt, !observed.isEmpty {
            parts.append(observed)
        }
        if let age = lane.ageSeconds {
            parts.append("\(age.formatted()) s")
        }
        return parts.joined(separator: ", ")
    }

    private func spoken(_ lane: Evidence.Reading) -> String {
        var parts = [lane.label, lane.id, statusWord(lane.state)]
        if let reason = lane.reason, !reason.isEmpty, reason != "stale" {
            parts.append(reason.replacingOccurrences(of: "_", with: " "))
        }
        if lane.state == "stale", let observed = lane.fact.observedAt, !observed.isEmpty {
            parts.append("observed \(observed)")
        }
        if let age = lane.ageSeconds {
            parts.append("\(age.formatted()) seconds")
        } else {
            parts.append("age not measured")
        }
        return parts.joined(separator: ", ")
    }

    private func memoryWord(_ level: String) -> String {
        switch level {
        case "ok": return "OK"
        case "watch": return "Watch"
        case "tight": return "Tight"
        case "critical": return "Critical"
        default: return "Unknown"
        }
    }

    private func statusWord(_ state: String) -> String {
        switch state {
        case "endpoint answering": return "Answering"
        case "endpoint unavailable": return "Unavailable"
        case "stale": return "Stale"
        case "unknown": return "Unknown"
        default: return "Unknown"
        }
    }

    private func rank(_ state: String) -> Int {
        switch state {
        case "endpoint unavailable": return 0
        case "stale": return 1
        case "unknown": return 2
        default: return 3
        }
    }
}
