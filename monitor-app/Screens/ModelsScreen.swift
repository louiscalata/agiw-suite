import SwiftUI

struct ModelsScreen: View {
    let evidence: Evidence
    let query: String
    @Binding var selection: String?
    @Binding var allModels: Bool
    let enabled: Bool
    let load: (String) -> Void
    let unload: (String) -> Void
    let autoUnload: (Bool) -> Void

    var body: some View {
        Text("Models screen pending implementation.")
    }
}
