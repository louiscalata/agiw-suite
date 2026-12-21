import SwiftUI

struct EvaluationScreen: View {
    let evaluation: Page<EvaluationPage>
    let jobs: Page<JobsPage>
    @Binding var selection: String?
    let refresh: () -> Void

    var body: some View {
        Text("Evaluation screen pending implementation.")
    }
}
