import SwiftUI

func verifiedMacInventory(_ evidence: Evidence) -> Bool {
    guard evidence.inventoryKnown else { return false }
    let mac = evidence.snapshot.models.filter { $0.host == "mac" }
    let instances = Dictionary(grouping: mac.filter { $0.representedByInstances != true }, by: \.id)
    for parent in mac where parent.representedByInstances == true {
        guard evidence.isCurrent(parent), parent.loaded == true,
              let key = parent.modelKey, !key.isEmpty,
              let ids = parent.loadedInstanceIds, !ids.isEmpty, Set(ids).count == ids.count else { return false }
        for id in ids {
            guard let row = instances[id]?.first, row.instanceId == id,
                  row.modelKey == key, row.loaded == true else { return false }
        }
    }
    return true
}

struct ModelsScreen: View {
    let evidence: Evidence
    let query: String
    @Binding var selection: String?
    @Binding var allModels: Bool
    let enabled: Bool
    let load: (String) -> Void
    let unload: (String) -> Void
    let autoUnload: (Bool) -> Void

    @Environment(\.textScale) private var scale

    private struct Choice: Identifiable {
        let id: String
        let model: Snapshot.Model
        let status: String
    }

    var body: some View {
        let duplicates = duplicateKeys
        let rows = choices(duplicates)
        let verified = verifiedMacInventory(evidence)
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            answer(rows.compactMap(offerLine), verified: verified)
            summary(verified: verified)
            scopeControl
            automaticUnload
            if rows.contains(where: { duplicates.contains($0.id) }) {
                Treatment.unknown("A host and exact ID is duplicated. Conflicting rows are not changeable.")
            }
            if rows.isEmpty {
                emptyInventory
                if selection != nil {
                    Button("Clear selection") { selection = nil }
                }
            } else {
                modelList(rows)
                    .frame(minHeight: 140, idealHeight: 220, maxHeight: 280)
                Divider()
                ScrollView { selectedDetail(rows) }
            }
        }
        .font(Jaryo.font(.body, scale: scale))
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }

    @ViewBuilder private func answer(_ offerLines: [String], verified: Bool) -> some View {
        if evidence.freshness == .stale {
            StatusLabel(title: "Stale", detail: staleDetail)
        } else if !evidence.fullFresh {
            StatusLabel(title: "Unknown", detail: "The sample clock is missing or invalid. No model change is offered.")
        } else if offerLines.isEmpty {
            if verified && evidence.snapshot.modelControl?.supported != nil {
                StatusLabel(title: "None", detail: "No listed Mac model or instance can be changed.")
            } else {
                StatusLabel(title: "Unknown", detail: "Inventory or control evidence is incomplete. No model change is offered.")
            }
        } else if !enabled {
            StatusLabel(title: "Held", detail: "The shell has disabled model changes.")
        } else {
            StatusLabel(title: "Changeable", detail: offerLines.joined(separator: "\n"))
        }
    }

    private var staleDetail: String {
        guard let at = evidence.snapshot.fullSampledAt else {
            return "The full sample time is not measured. No current model or instance can be changed."
        }
        let when = Date(timeIntervalSince1970: at).formatted(date: .abbreviated, time: .standard)
        return "Historical observation from \(when). No current model or instance can be changed."
    }

    private func summary(verified: Bool) -> some View {
        VStack(spacing: 0) {
            LedgerRow(label: "Scope", value: allModels ? "All" : "Core 6")
            LedgerRow(label: "Mac inventory", value: evidence.freshness == .stale ? "Stale" : (verified ? "Verified" : "Unknown"))
            LedgerRow(label: "Loaded", value: verified ? count(evidence.loaded, "models") : nil)
            LedgerRow(label: "Busy", value: verified ? count(evidence.busy, "models") : nil)
            LedgerRow(label: "Automatic unload", value: autoUnloadWord)
        }
    }

    private var scopeControl: some View {
        Button(allModels ? "Show Core 6" : "Show all models") { allModels.toggle() }
    }

    @ViewBuilder private var automaticUnload: some View {
        if evidence.fullFresh, let setting = evidence.snapshot.autoUnload?.confirmedEnabled() {
            let title = setting ? "Turn automatic unload off" : "Turn automatic unload on"
            if enabled {
                Button(title) { autoUnload(!setting) }
            } else {
                Text("\(title) held. The shell has disabled model changes.")
            }
        } else if autoUnloadWord == "Unknown", let reason = unloadBlocker, !reason.isEmpty {
            Text(reason)
        }
    }

    private func modelList(_ choices: [Choice]) -> some View {
        List(choices, selection: $selection) { choice in
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline) {
                    Text(choice.model.label ?? choice.model.name ?? choice.model.id)
                        .font(Jaryo.font(.name, scale: scale))
                    Spacer(minLength: Jaryo.gap)
                    if selection == choice.id { Text("Selected") }
                }
                Text(choice.model.id).font(Jaryo.font(.ui, scale: scale, figures: true))
                Text("\(choice.model.host ?? "Unknown"), \(choice.status)")
            }
            .tag(choice.id)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(spoken(choice))
            .padding(.vertical, 4)
        }
        .accessibilityLabel("Models")
    }

    @ViewBuilder private func selectedDetail(_ choices: [Choice]) -> some View {
        if let id = selection, let choice = choices.first(where: { $0.id == id }) {
            detail(choice)
        } else if selection != nil {
            VStack(alignment: .leading, spacing: Jaryo.gap) {
                Treatment.unknown("The selected model is absent from this list.")
                Button("Clear selection") { selection = nil }
            }
        } else {
            StatusLabel(title: "No selection", detail: "Select a host and exact ID.")
        }
    }

    private func detail(_ choice: Choice) -> some View {
        let model = choice.model
        return VStack(alignment: .leading, spacing: Jaryo.gap) {
            StatusLabel(title: model.id, detail: "\(model.host ?? "Unknown"), \(choice.status)")
            actionArea(model)
            LedgerRow(label: "Host", value: model.host ?? "Unknown")
            LedgerRow(label: "Exact ID", value: model.id)
            if let instance = model.instanceId {
                LedgerRow(label: "Instance", value: instance)
            }
            LedgerRow(label: "Model key", value: model.modelKey ?? "Unknown")
            LedgerRow(label: "Source", value: model.source ?? "Unknown")
            LedgerRow(label: "Platform", value: model.platform ?? "Unknown")
            LedgerRow(label: "State", value: choice.status)
            LedgerRow(label: "Activity", value: noted(activityWord(model.state), status: choice.status))
            LedgerRow(label: "Queued", value: noted(count(model.queued, "requests"), status: choice.status))
            LedgerRow(label: "Context", value: noted(count(model.context, "tokens"), status: choice.status))
            LedgerRow(label: "Size", value: noted(measurement(model.sizeBytes, "bytes"), status: choice.status))
            LedgerRow(label: "Age", value: noted(measurement(model.ageSeconds, "s"), status: choice.status))
            Button("Clear selection") { selection = nil }
        }
        .textSelection(.enabled)
    }

    private func action(for model: Snapshot.Model) -> ControlAction? {
        guard model.host == "mac" else { return nil }
        return ControlAction.modelAction(for: model.id, snapshot: evidence.snapshot, now: evidence.now)
    }

    @ViewBuilder private func actionArea(_ model: Snapshot.Model) -> some View {
        switch action(for: model) {
        case .load(let id): namedAction("Load model", id: id, run: load)
        case .unload(let id): namedAction("Unload model", id: id, run: unload)
        case nil where model.host != "mac": Text("Load and unload apply to this Mac only.")
        default: Text("This model cannot be changed from the current evidence.")
        }
    }

    @ViewBuilder private func namedAction(_ title: String, id: String, run: @escaping (String) -> Void) -> some View {
        if enabled {
            Button(title) { run(id) }
                .buttonStyle(PrimaryAction())
                .accessibilityLabel("\(title) \(id)")
        } else {
            Text("\(title) held. The shell has disabled model changes.")
        }
    }

    @ViewBuilder private var emptyInventory: some View {
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines)
        if !needle.isEmpty {
            Treatment.empty("No models match this search", "The \(allModels ? "All" : "Core 6") filter excluded every row. This does not mean the inventory is empty.")
        } else if !allModels && !evidence.runtimeModels(all: true).isEmpty {
            Treatment.empty("No Core 6 rows", "Show all models to include Mac models outside Core 6.")
        } else if evidence.freshness == .stale, let at = evidence.snapshot.fullSampledAt {
            Treatment.stale(Date(timeIntervalSince1970: at))
        } else if evidence.inventoryKnown && evidence.snapshot.models.isEmpty {
            Treatment.empty("Verified empty inventory", "No models are listed. Load is not available until one appears.")
        } else {
            Treatment.unknown("The model inventory is incomplete, expired or not measured.")
        }
    }

    private func choices(_ duplicates: Set<String>) -> [Choice] {
        var seen = Set<String>()
        return evidence.runtimeModels(all: allModels).compactMap { model in
            let id = Self.key(for: model)
            let status = statusWord(for: model, duplicated: duplicates.contains(id))
            guard matches(model, status: status), seen.insert(id).inserted else { return nil }
            return Choice(id: id, model: model, status: status)
        }
    }

    private var duplicateKeys: Set<String> {
        var seen = Set<String>()
        var duplicates = Set<String>()
        for model in evidence.snapshot.models {
            let key = Self.key(for: model)
            if !seen.insert(key).inserted { duplicates.insert(key) }
        }
        return duplicates
    }

    private func offerLine(_ choice: Choice) -> String? {
        switch action(for: choice.model) {
        case .load(let id): return "mac, \(id), load"
        case .unload(let id): return "mac, \(id), unload"
        default: return nil
        }
    }

    private var autoUnloadWord: String {
        if evidence.freshness == .stale { return "Stale" }
        if !evidence.fullFresh { return "Unknown" }
        guard let setting = evidence.snapshot.autoUnload?.confirmedEnabled() else { return "Unknown" }
        return setting ? "On" : "Off"
    }

    private var unloadBlocker: String? {
        evidence.snapshot.autoUnload?.configError ?? evidence.snapshot.autoUnload?.blocked
    }

    private func matches(_ model: Snapshot.Model, status: String) -> Bool {
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !needle.isEmpty else { return true }
        let fields: [String?] = [
            model.id, model.host ?? "Unknown", model.platform ?? "Unknown", model.label, model.name,
            model.source ?? "Unknown", model.state, status, activityWord(model.state), model.instanceId, model.modelKey ?? "Unknown",
            "Selected", "Host", "Exact ID", model.instanceId == nil ? nil : "Instance", "Model key", "Source", "Platform", "State",
            "Activity", noted(activityWord(model.state), status: status),
            "Queued", noted(count(model.queued, "requests"), status: status) ?? "Not measured",
            "Context", noted(count(model.context, "tokens"), status: status) ?? "Not measured",
            "Size", noted(measurement(model.sizeBytes, "bytes"), status: status) ?? "Not measured",
            "Age", noted(measurement(model.ageSeconds, "s"), status: status) ?? "Not measured"
        ]
        return fields.contains { $0?.localizedCaseInsensitiveContains(needle) == true }
    }

    private func statusWord(for model: Snapshot.Model, duplicated: Bool) -> String {
        if evidence.freshness == .stale { return "Stale" }
        if duplicated || !evidence.fullFresh { return "Unknown" }
        if !evidence.isCurrent(model) { return readingExpired(model) ? "Stale" : "Unknown" }
        if model.state == "busy" || model.state == "generating" { return "Busy" }
        if model.queued.map({ $0 > 0 }) == true { return "Queued" }
        if model.loaded == true { return "Loaded" }
        if model.loaded == false { return "Unloaded" }
        return "Unknown"
    }

    private func readingExpired(_ model: Snapshot.Model) -> Bool {
        guard let host = model.host, let source = model.source else { return false }
        if host == "mac", source != "lmstudio-api", source != "lms-ps" { return false }
        let producers = evidence.snapshot.sources.filter { $0.id == source }
        if producers.count == 1, let producer = producers.first, sourceExpired(producer, in: evidence) { return true }
        guard let age = model.ageSeconds, age.isFinite, age >= 0,
              let elapsed = Freshness.age(evidence.snapshot.sampledAt, at: evidence.now) else { return false }
        return age + elapsed > (host == "mac" ? 3 : 30)
    }

    private func count(_ value: Int?, _ unit: String) -> String? {
        guard let value, value >= 0 else { return nil }
        return "\(value) \(unit)"
    }

    private func measurement(_ value: Double?, _ unit: String) -> String? {
        guard let value, value.isFinite, value >= 0 else { return nil }
        return "\(value.formatted()) \(unit)"
    }

    private func noted(_ value: String?, status: String) -> String? {
        guard let value else { return nil }
        if value == "Unknown" || (status != "Unknown" && status != "Stale") { return value }
        return "\(value), \(status == "Stale" ? "historical" : "unknown")"
    }

    private func activityWord(_ state: String?) -> String {
        switch state {
        case "idle": return "Idle"
        case "busy", "generating": return "Busy"
        case "unloaded": return "Unloaded"
        case "loaded": return "Loaded"
        default: return "Unknown"
        }
    }

    private func spoken(_ choice: Choice) -> String {
        let selected = selection == choice.id ? "selected" : "not selected"
        let host = choice.model.host ?? "unknown host"
        let queued = noted(count(choice.model.queued, "requests"), status: choice.status) ?? "not measured"
        return "\(choice.model.id), host \(host), state \(choice.status), queued \(queued), \(selected)"
    }

    private static func key(for model: Snapshot.Model) -> String {
        let normalized = model.host?.precomposedStringWithCanonicalMapping
        let host = normalized.map { "\($0.utf8.count):\($0)" } ?? "-"
        return "\(host):\(model.id)"
    }
}
