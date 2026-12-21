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
        Text("Components screen pending implementation.")
    }
}
