import SwiftUI

struct CompactScreen: View {
    let lanes: [Evidence.Reading]
    let machines: [Evidence.Reading]
    let complete: Bool
    let memory: Snapshot.Memory?
    let openLane: (String) -> Void

    var body: some View {
        Text("Compact screen pending implementation.")
    }
}
