import SwiftUI

struct MachinesScreen: View {
    let evidence: Evidence
    let query: String
    @Binding var selection: String?
    @Binding var muted: Set<String>
    private struct HostGroup: Identifiable, Sendable {
        let id: String
        let machine: Evidence.Reading?
        let lanes: [Evidence.Reading]
    }
    var body: some View {
        List(selection: $selection) {
            Section {
                StatusLabel(title: answerTitle, detail: supportSentence)
                if evidence.freshness == .stale, let at = evidence.snapshot.fullSampledAt {
                    Treatment.stale(Date(timeIntervalSince1970: at))
                } else if evidence.freshness != .current {
                    Treatment.unknown(evidence.freshness == .stale ? "Full sample time is missing." : "The sample clock is missing or invalid.")
                }
                if evidence.snapshot.fleetState == nil {
                    Treatment.unknown("Fleet evidence unavailable.")
                } else if groups.isEmpty {
                    if !needle.isEmpty {
                        Treatment.empty("No match for \(needle)", "Clear search to see every host and probe.")
                    } else if verifiedEmpty {
                        Treatment.empty("No host or probe observations", "Wait for machine and lane facts.")
                    } else if evidence.fullFresh {
                        Treatment.unknown(evidence.coverageReason() ?? "Host and probe support is unknown.")
                    } else if evidence.snapshot.inference?.error != nil || !evidence.registryComplete,
                              let reason = evidence.coverageReason() {
                        Treatment.unknown("Recorded in this sample. \(reason)")
                    }
                }
            }
            ForEach(groups) { group in
                Section {
                    if let machine = group.machine {
                        hostRow(machine).tag(machine.id)
                    } else {
                        StatusLabel(title: "Unscoped probes", detail: "Unknown")
                    }
                    ForEach(group.lanes) { lane in
                        probeRow(lane).tag(lane.id)
                    }
                }
            }
            Section {
                listenerBlock
                workerBlock
                capacityBlock
                gpuBlock
                memoryBlock
            }
        }
    }
    private var needle: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var verifiedEmpty: Bool {
        evidence.fullFresh && evidence.machines.isEmpty && evidence.coverageReason() == "No lane observations."
    }
    private var answerTitle: String {
        guard evidence.freshness == .current, evidence.snapshot.fleetState != nil else { return "Unknown" }
        if let id = selection, let lane = evidence.lanes.first(where: { $0.id == id }) { return displayWord(lane.state) }
        if let id = selection, let machine = evidence.machines.first(where: { $0.id == id }) { return displayWord(machine.state) }
        if selection != nil { return "Unknown" }
        if verifiedEmpty { return "Empty" }
        guard evidence.complete else { return evidence.coverageReason() == "Partial coverage." ? "Partial" : "Unknown" }
        let hosts = Set(evidence.machines.map(\.id))
        let scoped = evidence.lanes.allSatisfy { $0.parentId.map(hosts.contains) == true }
        return scoped && evidence.machines.allSatisfy { $0.state == "reported" } ? "Current" : "Partial"
    }
    private var supportSentence: String {
        let suffix = (needle.isEmpty ? "" : " Search \(needle).") + (evidence.coverageReason().map { " \($0)" } ?? "")
        guard evidence.freshness == .current else { return "Current host and probe support is unknown. \(evidence.headline)." }
        guard evidence.snapshot.fleetState != nil else { return "Fleet evidence unavailable." }
        if let id = selection { return sentence(id) + suffix }
        if groups.isEmpty {
            if !needle.isEmpty { return "No host or probe matches this search." + suffix }
            return verifiedEmpty ? "No host or probe observations." : evidence.coverageReason() ?? "Host and probe support is unknown."
        }
        let body = groups.map { group -> String in
            let name = group.machine?.label ?? "No host report"
            let state = group.machine.map { word($0.state).lowercased() } ?? "unknown"
            return "\(name) host is \(state). Probes: \(probeSummary(group.lanes))."
        }.joined(separator: " ")
        return body + suffix
    }
    private var groups: [HostGroup] {
        let parents = Set(evidence.machines.map(\.id))
        var rows = evidence.machines.compactMap { machine -> HostGroup? in
            let child = evidence.lanes.filter { $0.parentId == machine.id }
            let match = matches(machine)
            let hits = match ? child : child.filter(matches)
            guard match || !hits.isEmpty else { return nil }
            return HostGroup(id: "machine:\(machine.id)", machine: machine, lanes: hits)
        }
        let loose = evidence.lanes.filter { ($0.parentId.map { !parents.contains($0) } ?? true) && matches($0) }
        if !loose.isEmpty { rows.append(HostGroup(id: "unscoped-lanes", machine: nil, lanes: loose)) }
        return rows
    }
    private func matches(_ reading: Evidence.Reading) -> Bool {
        let term = needle
        guard !term.isEmpty else { return true }
        let details = reading.fact.evidence
        var fields: [String?] = [
            reading.id, reading.label, reading.state, displayWord(reading.state), reading.reason, reading.parentId,
            reading.fact.source ?? "Unknown", details?.host, details?.modelId, details?.endpoint,
            "Endpoint identity", "Producer clock", clockWord(reading), "Age", seconds(reading.ageSeconds) ?? "Not measured",
            "Selected", "Presentation", "Muted", "Mute \(reading.label)", "Unmute \(reading.label)"
        ]
        if reading.fact.scope == "machine" {
            let report = reported(reading) ? details : nil
            let counts = counted(reading) ? details : nil
            fields += [
                "Host report", "Reason", reasonText(reading.reason), "Host source",
                "Trust", report?.trust ?? "Unknown", "Platform", report?.platform ?? "Unknown",
                "Host loaded models", count(counts?.loadedCount, "models") ?? "Not measured",
                "Host busy models", count(counts?.busyCount, "models") ?? "Not measured"
            ]
        } else {
            let live = probeLive(reading) ? details : nil
            fields += [
                "Endpoint", soleNode(reading.id)?.endpoint ?? details?.endpoint ?? details?.configuredEndpoint ?? "Not measured",
                "Source", "Connection", connection(reading) ?? "Unknown", "Model at observation", details?.modelId ?? "Not measured",
                "Observed", reading.fact.observedAt ?? "Not measured", "Probe health", health(live?.health) ?? "Not measured",
                "Generation", rate(live?.generationTokensPerSecond) ?? "Not measured",
                "Prompt", rate(live?.promptTokensPerSecond) ?? "Not measured",
                "Queue depth", count(live?.queueDepth, "requests") ?? "Not measured",
                "Measured context", live?.measuredContext ?? "Not measured",
                "Configured context", count(live?.contextTokens, "tokens") ?? "Not measured",
                "Slots busy", count(live?.slotsBusy, "slots") ?? "Not measured",
                "Slots total", count(live?.slotsTotal, "slots") ?? "Not measured"
            ]
        }
        return fields.contains { $0?.localizedCaseInsensitiveContains(term) == true }
    }
    private func sentence(_ id: String) -> String {
        if let lane = evidence.lanes.first(where: { $0.id == id }) {
            let host = evidence.machines.first { $0.id == lane.parentId }
            let hostText = host.map { "\($0.label) host is \(word($0.state).lowercased())" } ?? "no host report"
            return "\(lane.label) probe is \(word(lane.state).lowercased()). \(hostText). \(connection(lane) ?? "Connection unknown")."
        }
        if let machine = evidence.machines.first(where: { $0.id == id }) {
            return "\(machine.label) host is \(word(machine.state).lowercased()). Probes: \(probeSummary(evidence.lanes.filter { $0.parentId == machine.id }))."
        }
        return "This observation is absent from the current sample."
    }
    private func probeSummary(_ lanes: [Evidence.Reading]) -> String {
        guard !lanes.isEmpty else {
            return evidence.coverageReason() == nil ? "none grouped" : "probe observations are unknown"
        }
        return lanes.map { "\($0.label) \(word($0.state).lowercased())" }.joined(separator: ", ")
    }
    private func hostRow(_ machine: Evidence.Reading) -> some View {
        let report = reported(machine) ? machine.fact.evidence : nil
        return VStack(alignment: .leading, spacing: Jaryo.gap) {
            labeled(machine) {
                StatusLabel(title: machine.label, detail: displayWord(machine.state))
                if selection == machine.id { Text("Selected") }
                LedgerRow(label: "Endpoint identity", value: machine.id)
                LedgerRow(label: "Host report", value: displayWord(machine.state))
                LedgerRow(label: "Reason", value: reasonText(machine.reason))
                LedgerRow(label: "Host source", value: machine.fact.source ?? "Unknown")
                LedgerRow(label: "Producer clock", value: clockWord(machine))
                LedgerRow(label: "Age", value: seconds(machine.ageSeconds))
                LedgerRow(label: "Trust", value: report?.trust ?? "Unknown")
                LedgerRow(label: "Platform", value: report?.platform ?? "Unknown")
                if muted.contains(machine.id) {
                    LedgerRow(label: "Presentation", value: "Muted")
                } else {
                    LedgerRow(label: "Host loaded models", value: counted(machine) ? count(machine.fact.evidence?.loadedCount, "models") : nil)
                    LedgerRow(label: "Host busy models", value: counted(machine) ? count(machine.fact.evidence?.busyCount, "models") : nil)
                }
            }
            muteButton(machine)
        }
    }
    private func probeRow(_ lane: Evidence.Reading) -> some View {
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            labeled(lane) {
                StatusLabel(title: lane.label, detail: displayWord(lane.state))
                if selection == lane.id { Text("Selected") }
                LedgerRow(label: "Endpoint identity", value: lane.id)
                LedgerRow(label: "Endpoint", value: soleNode(lane.id)?.endpoint ?? lane.fact.evidence?.endpoint ?? lane.fact.evidence?.configuredEndpoint)
                LedgerRow(label: "Source", value: lane.fact.source ?? "Unknown")
                LedgerRow(label: "Connection", value: connection(lane) ?? "Unknown")
                LedgerRow(label: "Model at observation", value: lane.fact.evidence?.modelId)
                LedgerRow(label: "Producer clock", value: clockWord(lane))
                LedgerRow(label: "Observed", value: lane.fact.observedAt)
                LedgerRow(label: "Age", value: seconds(lane.ageSeconds))
                if muted.contains(lane.id) {
                    LedgerRow(label: "Presentation", value: "Muted")
                } else {
                    LedgerRow(label: "Probe health", value: probeLive(lane) ? health(lane.fact.evidence?.health) : nil)
                    LedgerRow(label: "Generation", value: probeLive(lane) ? rate(lane.fact.evidence?.generationTokensPerSecond) : nil)
                    LedgerRow(label: "Prompt", value: probeLive(lane) ? rate(lane.fact.evidence?.promptTokensPerSecond) : nil)
                    LedgerRow(label: "Queue depth", value: probeLive(lane) ? count(lane.fact.evidence?.queueDepth, "requests") : nil)
                    LedgerRow(label: "Measured context", value: probeLive(lane) ? lane.fact.evidence?.measuredContext : nil)
                    LedgerRow(label: "Configured context", value: probeLive(lane) ? count(lane.fact.evidence?.contextTokens, "tokens") : nil)
                    LedgerRow(label: "Slots busy", value: probeLive(lane) ? count(lane.fact.evidence?.slotsBusy, "slots") : nil)
                    LedgerRow(label: "Slots total", value: probeLive(lane) ? count(lane.fact.evidence?.slotsTotal, "slots") : nil)
                }
            }
            muteButton(lane)
        }
    }
    private func muteButton(_ reading: Evidence.Reading) -> some View {
        Button(muted.contains(reading.id) ? "Unmute \(reading.label)" : "Mute \(reading.label)") { toggleMute(reading.id) }
            .buttonStyle(.bordered).frame(minHeight: 44, alignment: .leading)
    }
    private func labeled<Content: View>(_ reading: Evidence.Reading, @ViewBuilder content: () -> Content) -> some View {
        content().accessibilityElement(children: .combine).accessibilityAddTraits(selection == reading.id ? .isSelected : [])
    }
    @ViewBuilder private var listenerBlock: some View {
        StatusLabel(title: "Listener", detail: listeners.isEmpty ? "Unknown" : "Verified")
        if listeners.isEmpty { LedgerRow(label: "Listener", value: nil) } else {
            ForEach(Array(listeners.enumerated()), id: \.offset) { item in
                LedgerRow(label: "Listener \(item.element.id)", value: item.element.kind)
            }
        }
    }
    private var listeners: [(id: String, kind: String)] {
        guard evidence.fullFresh else { return [] }
        return evidence.snapshot.sources.compactMap { source in
            guard evidence.sourceCurrent(source.id), let kind = source.verifiedListener?.kind, !kind.isEmpty else { return nil }
            return (source.id, kind)
        }
    }
    @ViewBuilder private var workerBlock: some View {
        let worker = evidence.workerFresh ? evidence.snapshot.windowsWorker : nil
        StatusLabel(title: "Worker", detail: worker?.state ?? "Unknown")
        LedgerRow(label: "Worker age", value: seconds(worker?.ageSeconds))
        LedgerRow(label: "Headless", value: evidence.headlessOn.map { $0 ? "on" : "off" } ?? "Unknown")
        if let gpus = worker?.gpus, !gpus.isEmpty {
            ForEach(gpus, id: \.index) { gpu in
                LedgerRow(label: "Worker GPU \(gpu.index) utilization", value: finite(gpu.utilizationPercent, "%"))
                LedgerRow(label: "Worker GPU \(gpu.index) memory used", value: finite(gpu.memoryUsedMiB, "MiB"))
            }
        } else { LedgerRow(label: "Worker GPU", value: nil) }
        if let error = worker?.lanesError {
            LedgerRow(label: "Worker lanes", value: error)
        } else if let lanes = worker?.lanes, !lanes.isEmpty {
            ForEach(lanes.keys.sorted(), id: \.self) { key in
                if let lane = lanes[key] {
                    LedgerRow(label: "Worker lane \(key)", value: lane.up ? "Up" : "Down")
                    LedgerRow(label: "Worker lane \(key) slots busy", value: count(lane.slotsBusy, "slots"))
                    LedgerRow(label: "Worker lane \(key) slots total", value: count(lane.slotsTotal, "slots"))
                }
            }
        } else { LedgerRow(label: "Worker lanes", value: worker?.lanes?.isEmpty == true ? "None" : nil) }
    }
    @ViewBuilder private var capacityBlock: some View {
        let verified = verifiedMacInventory(evidence)
        let loaded = verified ? evidence.loaded : nil
        let busy = verified ? evidence.busy : nil
        StatusLabel(title: "Capacity", detail: loaded != nil && busy != nil ? "Current" : "Unknown")
        LedgerRow(label: "Fleet loaded models", value: count(loaded, "models"))
        LedgerRow(label: "Fleet busy models", value: count(busy, "models"))
    }
    @ViewBuilder private var gpuBlock: some View {
        let gpu = evidence.macGPUFresh ? evidence.snapshot.macGpu : nil
        StatusLabel(title: "GPU", detail: gpu == nil ? "Unknown" : "Current")
        LedgerRow(label: "GPU model", value: gpu == nil ? nil : (gpu?.model ?? "Unknown"))
        LedgerRow(label: "GPU utilization", value: percent(gpu?.utilizationPercent))
        LedgerRow(label: "GPU memory in use", value: bytes(gpu?.inUseBytes))
        LedgerRow(label: "GPU memory ceiling", value: bytes(gpu?.unifiedMemoryCeilingBytes))
    }
    @ViewBuilder private var memoryBlock: some View {
        let memory = evidence.memoryFresh ? evidence.snapshot.memory : nil
        StatusLabel(title: "Memory", detail: evidence.memoryFresh ? (evidence.memoryLevel ?? "Unknown") : "Unknown")
        LedgerRow(label: "Memory level", value: evidence.memoryLevel ?? "Unknown")
        LedgerRow(label: "Available memory", value: percent(memory?.availablePercent))
        LedgerRow(label: "Memory reasons", value: memory?.reasons.map { $0.isEmpty ? "None" : $0.joined(separator: ", ") })
        LedgerRow(label: "Memory age", value: seconds(Freshness.age(memory?.sampledAt, at: evidence.now)))
    }
    private func soleNode(_ id: String) -> Snapshot.Node? {
        guard evidence.snapshot.inference?.error == nil else { return nil }
        let hits = evidence.snapshot.inference?.nodes.filter { $0.id == id } ?? []
        return hits.count == 1 ? hits.first : nil
    }
    private func connection(_ lane: Evidence.Reading) -> String? {
        guard evidence.freshness == .current, evidence.snapshot.inference?.error == nil, let edges = evidence.snapshot.inference?.edges else { return nil }
        let hits = edges.filter { $0.kind == "hosts" && $0.to == lane.id }
        guard hits.count == 1, let edge = hits.first else { return nil }
        return "\((evidence.machines.first { $0.id == edge.from })?.label ?? edge.from) hosts \(lane.label)"
    }
    private func toggleMute(_ id: String) {
        var next = muted
        if next.contains(id) { next.remove(id) } else { next.insert(id) }
        muted = next
    }
    private func reported(_ machine: Evidence.Reading) -> Bool { evidence.fullFresh && machine.state == "reported" }
    private func counted(_ machine: Evidence.Reading) -> Bool {
        reported(machine) && machine.fact.completeness == "complete" && machine.fact.evidence?.state == "up" && machine.fact.evidence?.modelsComplete == true
    }
    private func probeLive(_ lane: Evidence.Reading) -> Bool {
        evidence.fullFresh && (lane.state == "endpoint answering" || lane.state == "endpoint unavailable")
    }
    private func word(_ state: String) -> String {
        ["endpoint answering": "Answering", "endpoint unavailable": "Unavailable", "reported": "Reported", "stale": "Stale"][state] ?? "Unknown"
    }
    private func displayWord(_ state: String) -> String {
        evidence.freshness == .current ? word(state) : (evidence.freshness == .stale ? "Stale" : "Unknown")
    }
    private func clockWord(_ reading: Evidence.Reading) -> String {
        guard evidence.freshness == .current else { return evidence.freshness == .stale ? "Stale" : "Unknown" }
        return reading.state == "stale" || reading.state == "unknown" ? word(reading.state) : "Current"
    }
    private func reasonText(_ reason: String?) -> String {
        guard let reason, !reason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return "Unknown" }
        return reason.replacingOccurrences(of: "_", with: " ").capitalized
    }
    private func health(_ raw: String?) -> String? {
        guard let value = raw?.trimmingCharacters(in: .whitespacesAndNewlines),
              !value.isEmpty, value != "not_measured" else { return nil }
        return value == "ok" ? "OK" : value
    }
    private func count(_ value: Int?, _ unit: String) -> String? { value.flatMap { $0 >= 0 ? "\($0) \(unit)" : nil } }
    private func seconds(_ value: Double?) -> String? { finite(value, "s") }
    private func rate(_ value: Double?) -> String? { finite(value, "tokens/s") }
    private func percent(_ value: Double?) -> String? { finite(value, "%") }
    private func finite(_ value: Double?, _ unit: String) -> String? {
        guard let value, value.isFinite, value >= 0 else { return nil }
        return "\(value.formatted()) \(unit)"
    }
    private func bytes(_ value: Double?) -> String? {
        guard let value, value.isFinite, value >= 0, value <= Double(Int64.max), let whole = Int64(exactly: value.rounded()) else { return nil }
        return "\(whole) B"
    }
}
