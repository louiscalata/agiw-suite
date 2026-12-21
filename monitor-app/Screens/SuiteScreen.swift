import SwiftUI

struct SuiteScreen: View {
    let page: Page<SuitePage>
    let now: TimeInterval
    @Binding var selection: String?
    let refresh: () -> Void

    var body: some View {
        Text("Suite screen pending implementation.")
    }
}
