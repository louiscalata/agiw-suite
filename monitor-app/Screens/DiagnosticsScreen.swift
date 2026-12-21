import SwiftUI

struct DiagnosticsScreen: View {
    let evidence: Evidence?
    let phase: Phase
    let now: TimeInterval
    let readiness: Page<ReadinessPage>
    let ownerActionsEnabled: Bool
    let refresh: () -> Void
    let repair: (RepairScope) -> Void
    let headless: (Bool) -> Void

    var body: some View {
        Text("Diagnostics screen pending implementation.")
    }
}
