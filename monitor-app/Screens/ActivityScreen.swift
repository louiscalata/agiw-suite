import SwiftUI

struct ActivityScreen: View {
    let evidence: Evidence
    let query: String
    @Binding var selection: String?
    let disconnected: [String]
    let dismiss: (String) -> Void

    var body: some View {
        Text("Activity screen pending implementation.")
    }
}
