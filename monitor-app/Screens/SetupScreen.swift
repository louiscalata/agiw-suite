import SwiftUI

private struct SetupMark {
    let word: String
    let detail: String
}

private struct SetupRow: View {
    let label: String
    let mark: SetupMark

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            LedgerRow(label: label, value: mark.word)
            Text(mark.detail).fixedSize(horizontal: false, vertical: true)
        }
    }
}

private struct SetupCommand: View {
    @Environment(\.textScale) private var scale

    var body: some View {
        Text("python3 -m pip install .")
            .font(Jaryo.font(.ui, scale: scale, figures: true))
            .textSelection(.enabled)
            .accessibilityLabel("Copyable command python3 -m pip install .")
    }
}

struct SetupScreen: View {
    let evidence: Evidence?
    let components: Page<ComponentsPage>
    let jev: Page<JevPage>
    let navigate: (SectionID) -> Void
    let refresh: () -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Jaryo.inset) {
                StatusLabel(title: leadTitle, detail: leadDetail)
                pageNotes
                SetupRow(label: "Monitor", mark: monitor)
                SetupRow(label: "LM Studio API", mark: api)
                SetupRow(label: "CLI activity", mark: cli)
                SetupRow(label: "Loaded Mac models", mark: loadedModels)
                SetupRow(label: "Package integrity", mark: package)
                SetupRow(label: "Node", mark: node)
                SetupRow(label: "Self-check", mark: selfCheck)
                Text("Jev and other machines are optional and are not counted.")
                SetupRow(label: "Jev", mark: jevMark)
                SetupRow(label: "Other machines", mark: otherMachines)
                Text("For a source checkout, copy this command. This screen does not install it.")
                SetupCommand()
                Button("Refresh prerequisites", action: refresh)
                    .buttonStyle(PrimaryAction())
                sectionButton("Open Diagnostics", .diagnostics)
                sectionButton("Open Models", .models)
                sectionButton("Open Activity", .activity)
                sectionButton("Open Components", .components)
                sectionButton("Open Machines", .machines)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder private var pageNotes: some View {
        switch components {
        case .loading:
            Treatment.loading("Loading package, Node and self-check.")
        case .failed(let reason):
            Treatment.failed(reason, retry: refresh)
        case .value:
            EmptyView()
        }
        switch jev {
        case .loading:
            Treatment.loading("Loading Jev.")
        case .failed(let reason):
            Treatment.failed(reason, retry: refresh)
        case .value:
            EmptyView()
        }
    }

    private func sectionButton(_ title: String, _ section: SectionID) -> some View {
        Button(title) { navigate(section) }
    }

    private var required: [(String, SetupMark)] {
        [
            ("Monitor", monitor), ("LM Studio API", api), ("CLI activity", cli),
            ("Loaded Mac models", loadedModels), ("Package integrity", package),
            ("Node", node), ("Self-check", selfCheck)
        ]
    }

    private var leadTitle: String {
        if required.contains(where: { $0.1.word == "Not yet" || $0.1.word == "Failed" }) { return "Remaining" }
        return required.contains(where: { $0.1.word == "Unknown" }) ? "Unknown" : "Done"
    }

    private var leadDetail: String {
        let steps = required
        let open = steps.filter { $0.1.word == "Not yet" || $0.1.word == "Failed" }
        let unknown = steps.filter { $0.1.word == "Unknown" }
        let done = steps.filter { $0.1.word == "Done" }
        var remaining: [String] = []
        if !open.isEmpty { remaining.append(sentence(open)) }
        if !unknown.isEmpty {
            remaining.append("Status is unknown for \(unknown.map(\.0).joined(separator: ", ")).")
        }
        let remain = remaining.isEmpty ? "No required prerequisite remains." : remaining.joined(separator: " ")
        let verified = done.isEmpty ? "No required step is verified done." : "Verified done: \(done.map(\.0).joined(separator: ", "))."
        return "\(remain) \(verified) Resolve the monitor in Diagnostics. Resolve LM Studio API, CLI activity and loaded Mac models in Models or Activity. Resolve package integrity, Node and self-check in Components. Jev and other machines are optional; review them in Components and Machines."
    }

    private func sentence(_ rows: [(String, SetupMark)]) -> String {
        let names = rows.map { "\($0.0) (\($0.1.word))" }.joined(separator: ", ")
        return rows.count == 1 ? "\(names) remains." : "\(names) remain."
    }

    private var monitor: SetupMark {
        guard let evidence else { return SetupMark(word: "Unknown", detail: "Monitor observation is absent.") }
        if evidence.fullFresh { return SetupMark(word: "Done", detail: "Observer sample is current.") }
        if evidence.freshness == .stale { return SetupMark(word: "Unknown", detail: "Full sample is stale.") }
        return SetupMark(word: "Unknown", detail: "Sample clock is missing or invalid.")
    }

    private var api: SetupMark {
        sourceStep("lmstudio-api", ready: "LM Studio API source is current.", absent: "LM Studio API was not measured.")
    }

    private var cli: SetupMark {
        guard let evidence, evidence.fullFresh else {
            return SetupMark(word: "Unknown", detail: "CLI activity needs a current sample.")
        }
        if verifiedMacInventory(evidence) && evidence.activityKnown { return SetupMark(word: "Done", detail: "CLI activity is current.") }
        if evidence.sourceCurrent("lms-ps") {
            return SetupMark(word: "Unknown", detail: "CLI source is live but activity is not fully known.")
        }
        return sourceStep("lms-ps", ready: "CLI activity is current.", absent: "CLI activity was not measured.")
    }

    private var loadedModels: SetupMark {
        guard let evidence, evidence.fullFresh else {
            return SetupMark(word: "Unknown", detail: "Loaded Mac models need a current sample.")
        }
        guard verifiedMacInventory(evidence) else {
            return SetupMark(word: "Unknown", detail: "Mac model inventory is not current.")
        }
        let rows = evidence.snapshot.models.filter {
            $0.host == "mac" && $0.loaded == true && $0.representedByInstances != true
        }
        if rows.isEmpty { return SetupMark(word: "Not yet", detail: "Verified inventory has no loaded Mac model.") }
        if rows.contains(where: { $0.state == "idle" }) {
            return SetupMark(word: "Done", detail: "A current local model is idle.")
        }
        return SetupMark(word: "Done", detail: "A current Mac model is loaded.")
    }

    private var package: SetupMark {
        component { page in
            page.nisi.integrity == "verified"
                ? SetupMark(word: "Done", detail: "Package \(page.nisi.version) integrity verified.")
                : SetupMark(word: "Unknown", detail: "Package integrity unavailable.")
        }
    }

    private var node: SetupMark {
        component { page in
            if page.node.requirement.isEmpty {
                return SetupMark(word: "Unknown", detail: "Node requirement was not measured.")
            }
            return page.node.found
                ? SetupMark(word: "Done", detail: page.node.requirement)
                : SetupMark(word: "Not yet", detail: page.node.requirement)
        }
    }

    private var selfCheck: SetupMark {
        component { page in
            let message = page.check.message.isEmpty ? "Self-check has no message." : page.check.message
            switch page.check.state {
            case "passed": return SetupMark(word: "Done", detail: message)
            case "failed": return SetupMark(word: "Failed", detail: message)
            case "not-run", "running", "needs-node": return SetupMark(word: "Not yet", detail: message)
            default: return SetupMark(word: "Unknown", detail: message)
            }
        }
    }

    private var jevMark: SetupMark {
        switch jev {
        case .loading: return SetupMark(word: "Optional", detail: "Jev page is loading.")
        case .failed: return SetupMark(word: "Optional", detail: "Jev page failed, so its state is unknown.")
        case .value(let page):
            let message = page.message.isEmpty ? "Jev state is \(page.state)." : page.message
            return SetupMark(word: "Optional", detail: message)
        }
    }

    private var otherMachines: SetupMark {
        guard let evidence, evidence.fullFresh, evidence.registryComplete else {
            return SetupMark(word: "Optional", detail: "Other machines are unknown outside a current complete registry.")
        }
        if evidence.machines.contains(where: { $0.fact.evidence?.host == nil }) {
            return SetupMark(word: "Optional", detail: "A machine host was not measured.")
        }
        let remote = evidence.machines.filter { $0.fact.evidence?.host != "mac" }
        if remote.isEmpty { return SetupMark(word: "Optional", detail: "No other machine is in the current registry.") }
        let state = remote.allSatisfy { $0.state == "reported" } ? "reported" : "unknown or stale"
        return SetupMark(word: "Optional", detail: "Other machines are \(state). Open Machines to review them.")
    }

    private func sourceStep(_ id: String, ready: String, absent: String) -> SetupMark {
        guard let evidence, evidence.fullFresh else {
            return SetupMark(word: "Unknown", detail: "Sample is not current.")
        }
        if evidence.sourceCurrent(id) { return SetupMark(word: "Done", detail: ready) }
        let matches = evidence.snapshot.sources.filter { $0.id == id }
        guard let source = matches.first else {
            return SetupMark(word: "Unknown", detail: absent)
        }
        guard matches.count == 1 else { return SetupMark(word: "Unknown", detail: "Duplicate source identity.") }
        let detail = source.detail?.isEmpty == false ? source.detail ?? absent : absent
        if source.state == "live" || source.state == "recorded" || source.state == nil {
            return SetupMark(word: "Unknown", detail: detail == absent ? "Observation is not current." : detail)
        }
        return SetupMark(word: "Not yet", detail: detail == absent ? "Source is not live." : detail)
    }

    private func component(_ apply: (ComponentsPage) -> SetupMark) -> SetupMark {
        switch components {
        case .loading: return SetupMark(word: "Unknown", detail: "Components page is loading.")
        case .failed: return SetupMark(word: "Unknown", detail: "Components page failed.")
        case .value(let page): return apply(page)
        }
    }
}
