import SwiftUI

struct CompactScreen: View {
    let lanes: [Evidence.Reading]
    let machines: [Evidence.Reading]
    let complete: Bool
    let memory: Snapshot.Memory?
    let openLane: (String) -> Void

    private struct CompactReason: Identifiable {
        let id: String
        let text: String
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            StatusLabel(title: attentionTitle, detail: attentionDetail)
            LedgerRow(label: "Memory", value: memoryWord)
            if reasonsUnmeasured {
                LedgerRow(label: "Memory reasons", value: "Unknown")
            }
            ForEach(currentReasons) { reason in
                LedgerRow(label: "Memory reason", value: reason.text)
            }
            ForEach(groupedMachines) { machine in
                VStack(alignment: .leading, spacing: 0) {
                    LedgerRow(label: machine.label, value: Self.readingValue(machine, withNote: false))
                    if let note = Self.note(machine) {
                        LedgerRow(label: "Reason", value: note)
                    }
                    laneRows(lanes(of: machine))
                }
            }
            if !orphans.isEmpty {
                VStack(alignment: .leading, spacing: 0) {
                    LedgerRow(label: "Machine", value: "Unknown")
                    laneRows(orphans)
                }
            }
        }
    }

    private var attentionTitle: String {
        if lanes.contains(where: { $0.state == "endpoint unavailable" }) { return "Unavailable" }
        if memoryWord != "Ok" && memoryWord != "Unknown" { return memoryWord }
        if lanes.contains(where: { $0.state == "stale" }) || machines.contains(where: { $0.state == "stale" }) { return "Stale" }
        if !currentReasons.isEmpty {
            return "Memory reasons · " + currentReasons.map(\.text).joined(separator: ", ")
        }
        if memoryWord == "Unknown" || reasonsUnmeasured || !flaggedLanes.isEmpty || !flaggedMachines.isEmpty || !orphans.isEmpty {
            return "Unknown"
        }
        return complete ? "Clear" : "Not confirmed"
    }

    private var attentionDetail: String {
        if attentionTitle == "Clear" {
            return "Coverage is complete. No unknown, stale, or unavailable lanes."
        }
        var parts = [complete ? "Coverage is complete." : "Coverage is not confirmed."]
        if !orphans.isEmpty { parts.append("Some probes have no host report.") }
        parts += flaggedMachines.map(phrase)
        parts += flaggedLanes.map(phrase)
        if memoryWord == "Unknown" {
            parts.append("Memory is unknown.")
        } else if memoryWord != "Ok" {
            parts.append("Memory is \(memoryWord).")
        }
        if reasonsUnmeasured {
            parts.append("Memory reasons are unknown.")
        } else if !currentReasons.isEmpty {
            parts.append("Memory reasons: \(currentReasons.map(\.text).joined(separator: ", ")).")
        }
        return parts.joined(separator: " ")
    }

    private var memoryWord: String {
        guard let level = memory?.level else { return "Unknown" }
        switch level {
        case "ok": return "Ok"
        case "watch": return "Watch"
        case "tight": return "Tight"
        case "critical": return "Critical"
        default: return "Unknown"
        }
    }

    private var reasonsUnmeasured: Bool {
        guard let memory else { return false }
        return memory.reasons == nil
    }

    private var currentReasons: [CompactReason] {
        guard let reasons = memory?.reasons else { return [] }
        return reasons.enumerated().compactMap { index, text in
            let trimmed = Self.plain(text)
            guard !trimmed.isEmpty else { return nil }
            return CompactReason(id: "\(index)-\(trimmed)", text: trimmed)
        }
    }

    private var flaggedLanes: [Evidence.Reading] {
        unique(lanes).filter {
            $0.state == "unknown" || $0.state == "stale" || $0.state == "endpoint unavailable"
        }.sorted { $0.id < $1.id }
    }

    private var flaggedMachines: [Evidence.Reading] {
        unique(machines).filter { $0.state == "unknown" || $0.state == "stale" }.sorted { $0.id < $1.id }
    }

    private var groupedMachines: [Evidence.Reading] {
        let parents = Set(lanes.compactMap(\.parentId))
        return unique(machines).filter {
            parents.contains($0.id) || $0.state == "unknown" || $0.state == "stale"
        }.sorted { $0.id < $1.id }
    }

    private var orphans: [Evidence.Reading] {
        let ids = Set(machines.map(\.id))
        return unique(lanes).filter { lane in
            guard let parent = lane.parentId else { return true }
            return !ids.contains(parent)
        }.sorted { $0.id < $1.id }
    }

    private func lanes(of machine: Evidence.Reading) -> [Evidence.Reading] {
        unique(lanes).filter { $0.parentId == machine.id }.sorted { $0.id < $1.id }
    }

    private func unique(_ rows: [Evidence.Reading]) -> [Evidence.Reading] {
        var seen = Set<String>()
        return rows.filter { seen.insert($0.id).inserted }
    }

    private func phrase(_ reading: Evidence.Reading) -> String {
        "\(reading.label) is \(Self.readingValue(reading, withNote: true))."
    }

    @ViewBuilder private func laneRows(_ rows: [Evidence.Reading]) -> some View {
        ForEach(rows) { lane in
            Button(action: { openLane(lane.id) }) {
                LedgerRow(label: "Open \(lane.label)", value: Self.readingValue(lane, withNote: true))
            }
            .accessibilityLabel("Open \(lane.label), \(Self.readingValue(lane, withNote: true))")
        }
    }

    private static func readingValue(_ reading: Evidence.Reading, withNote: Bool) -> String {
        var value = statusWord(reading.state)
        if withNote, let extra = note(reading), value != "Answering", value != "Reported" {
            value += ", \(extra)"
        }
        guard reading.state == "stale" else { return value }
        let observed = reading.fact.observedAt.flatMap { $0.isEmpty ? nil : $0 } ?? "Unknown"
        let age = reading.ageSeconds.map { "\($0.formatted()) s" } ?? "Not measured"
        return "\(value), \(observed), \(age)"
    }

    private static func statusWord(_ state: String) -> String {
        switch state {
        case "endpoint answering": return "Answering"
        case "endpoint unavailable": return "Unavailable"
        case "stale": return "Stale"
        case "reported": return "Reported"
        case "unknown": return "Unknown"
        default: return "Unknown"
        }
    }

    private static func plain(_ text: String) -> String {
        text.replacingOccurrences(of: "_", with: " ").trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func note(_ reading: Evidence.Reading) -> String? {
        guard let reason = reading.reason else { return nil }
        let text = plain(reason)
        guard !text.isEmpty, text != "reported", text != reading.state else { return nil }
        return text
    }
}
