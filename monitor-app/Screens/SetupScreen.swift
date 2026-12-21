import SwiftUI

struct SetupScreen: View {
    let evidence: Evidence?
    let components: Page<ComponentsPage>
    let jev: Page<JevPage>
    let navigate: (SectionID) -> Void
    let refresh: () -> Void

    var body: some View {
        Text("Setup screen pending implementation.")
    }
}
