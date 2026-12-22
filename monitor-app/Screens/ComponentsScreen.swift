import SwiftUI

struct ComponentsScreen: View {
    let components: Page<ComponentsPage>
    let jev: Page<JevPage>
    let enabled: Bool
    let checkNisi: () -> Void
    let checkJev: () -> Void
    let configure: () -> Void
    let refresh: () -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Jaryo.section) {
                StatusLabel(title: leadWord, detail: leadDetail)
                packageSection
                jevSection
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .textSelection(.enabled)
        }
    }

    private var leadWord: String {
        switch components {
        case .loading: return "Loading"
        case .failed: return "Failed"
        case .value(let page): return page.nisi.integrity == "verified" ? "Intact" : integrityWord(page.nisi.integrity)
        }
    }

    private var leadDetail: String {
        let package: String
        switch components {
        case .loading:
            package = "Bundled component evidence is still loading. No Nisi self-check can be chosen yet."
        case .failed(let reason):
            package = reason
        case .value(let page):
            package = packageClause(page)
        }
        let connection: String
        switch jev {
        case .loading:
            connection = "Jev configuration is still loading. No Jev connection check can be chosen yet."
        case .failed(let reason):
            connection = "Jev page failed. \(reason)"
        case .value(let page):
            connection = jevClause(page)
        }
        return joined([package, connection])
    }

    @ViewBuilder private var packageSection: some View {
        switch components {
        case .loading:
            Treatment.loading("Waiting for bundled components.")
        case .failed(let reason):
            Treatment.failed(reason, retry: refresh)
        case .value(let page):
            packageValue(page)
        }
    }

    @ViewBuilder private var jevSection: some View {
        switch jev {
        case .loading:
            Treatment.loading("Waiting for Jev configuration.")
        case .failed(let reason):
            Treatment.failed(reason, retry: refresh)
        case .value(let page):
            jevValue(page)
        }
    }

    private func packageValue(_ page: ComponentsPage) -> some View {
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            StatusLabel(title: integrityWord(page.nisi.integrity), detail: integrityDetail(page))
            StatusLabel(title: nodeWord(page), detail: reported(page.node.requirement))
            StatusLabel(title: checkWord(page.check.state), detail: reported(page.check.message))
            VStack(spacing: 0) {
                LedgerRow(label: "Version", value: page.nisi.version)
                LedgerRow(label: "Entry", value: page.nisi.entry)
                LedgerRow(label: "Node path", value: page.node.path)
                LedgerRow(label: "Node version", value: page.check.nodeVersion)
                LedgerRow(label: "Model calls", value: calls(page.check.modelCalls))
            }
            if nisiRunnable(page) {
                Button("Run Nisi self-check", action: checkNisi)
                    .disabled(!enabled)
                    .buttonStyle(PrimaryAction())
                    .accessibilityLabel(nisiLabel(page))
            }
        }
    }

    private func jevValue(_ page: JevPage) -> some View {
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            StatusLabel(title: jevWord(page.state), detail: reported(page.message))
            LedgerRow(label: "Configuration", value: page.configured ? "Configured" : "Unconfigured")
            jevActions(page)
        }
    }

    @ViewBuilder private func jevActions(_ page: JevPage) -> some View {
        if jevCheckAllowed(page) {
            Button("Check Jev connection", action: checkJev)
                .disabled(!enabled)
                .buttonStyle(PrimaryAction())
                .accessibilityLabel("Check Jev connection, \(jevWord(page.state))")
            Button(saveTitle(page), action: configure)
                .disabled(!enabled)
                .accessibilityLabel("\(saveTitle(page)), \(page.configured ? "configured" : "unconfigured")")
            credentialHold
        } else if page.state != "unavailable" {
            Button(saveTitle(page), action: configure)
                .disabled(!enabled)
                .buttonStyle(PrimaryAction())
                .accessibilityLabel("\(saveTitle(page)), \(page.configured ? "configured" : "unconfigured")")
            credentialHold
        }
    }

    @ViewBuilder private var credentialHold: some View {
        if !enabled {
            Text("Credential changes cannot be sent now.")
        }
    }

    private func packageClause(_ page: ComponentsPage) -> String {
        let integrity: String
        switch page.nisi.integrity {
        case "verified": integrity = "Bundled Nisi is intact."
        case "unavailable": integrity = "Bundled Nisi is unavailable."
        default: integrity = "Bundled Nisi integrity is unknown."
        }
        let node = page.node.found ? "" : "Node.js was not found."
        return joined([integrity, checkClause(page), node, nisiOffer(page)])
    }

    private func checkClause(_ page: ComponentsPage) -> String {
        switch page.check.state {
        case "passed":
            if let calls = page.check.modelCalls { return "Self-check passed with \(calls) model calls." }
            return "Self-check passed. Model calls were not measured."
        case "failed": return "Self-check failed."
        case "needs-node": return "Self-check needs Node.js."
        case "running": return "Self-check is running."
        case "not-run": return "Self-check has not run."
        default: return "Self-check state is unknown."
        }
    }

    private func nisiOffer(_ page: ComponentsPage) -> String {
        guard nisiRunnable(page) else {
            if page.check.state == "running" { return "The Nisi self-check cannot run again while it is running." }
            return "The Nisi self-check cannot run."
        }
        return enabled ? "The Nisi self-check can run." : "The Nisi self-check cannot be sent now."
    }

    private func jevClause(_ page: JevPage) -> String {
        let detail = reported(page.message)
        switch page.state {
        case "unavailable":
            return joined([detail, "The Jev connection check cannot run."])
        case "not-configured":
            let next = enabled ? "Save credentials before a connection check." : "Credential changes cannot be sent now."
            return joined([detail, next])
        case "checking":
            return joined([detail, "The Jev connection check is running."])
        default:
            guard page.configured else { return "Jev configuration is unknown. The Jev connection check cannot run." }
            let offer = enabled ? "The Jev connection check can run." : "The Jev connection check cannot be sent now."
            return joined([detail, offer])
        }
    }

    private func nisiRunnable(_ page: ComponentsPage) -> Bool {
        page.nisi.integrity == "verified" && page.check.state != "running"
    }

    private func jevCheckAllowed(_ page: JevPage) -> Bool {
        page.configured && page.state != "checking" && page.state != "unavailable" && page.state != "not-configured"
    }

    private func saveTitle(_ page: JevPage) -> String {
        page.configured ? "Save or remove Jev credentials" : "Save Jev credentials"
    }

    private func integrityWord(_ value: String) -> String {
        switch value {
        case "verified": return "Verified"
        case "unavailable": return "Unavailable"
        default: return "Unknown"
        }
    }

    private func integrityDetail(_ page: ComponentsPage) -> String {
        switch page.nisi.integrity {
        case "verified": return "Package identity is verified."
        case "unavailable": return "Package identity is unavailable."
        default: return "Package identity is unknown."
        }
    }

    private func nodeWord(_ page: ComponentsPage) -> String {
        page.node.found ? "Found" : "Needs node"
    }

    private func checkWord(_ value: String) -> String {
        switch value {
        case "not-run": return "Not run"
        case "running": return "Running"
        case "needs-node": return "Needs node"
        case "failed": return "Failed"
        case "passed": return "Passed"
        default: return "Unknown"
        }
    }

    private func jevWord(_ value: String) -> String {
        switch value {
        case "not-configured": return "Unconfigured"
        case "unavailable": return "Unavailable"
        case "idle": return "Idle"
        case "checking": return "Running"
        case "connected": return "Connected"
        case "auth-failed": return "Auth failed"
        case "rate-limited": return "Rate limited"
        case "network-error": return "Network error"
        case "invalid-response": return "Invalid response"
        case "error": return "Error"
        default: return "Unknown"
        }
    }

    private func calls(_ count: Int?) -> String? {
        count.map { "\($0) model calls" }
    }

    private func reported(_ text: String) -> String {
        text.isEmpty ? "No detail was reported." : text
    }

    private func joined(_ parts: [String]) -> String {
        parts.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }.joined(separator: " ")
    }

    private func nisiLabel(_ page: ComponentsPage) -> String {
        var parts = ["Run Nisi self-check", checkWord(page.check.state), "version \(page.nisi.version)"]
        if let calls = calls(page.check.modelCalls) {
            parts.append(calls)
        } else {
            parts.append("model calls not measured")
        }
        return parts.joined(separator: ", ")
    }
}
