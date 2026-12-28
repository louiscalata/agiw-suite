import SwiftUI

struct StatusLabel: View {
    let title: String
    let detail: String
    @Environment(\.textScale) private var scale

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(Jaryo.font(.name, scale: scale))
            Text(detail).fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }
}

struct LedgerRow: View {
    let label: String
    let value: String?
    @Environment(\.textScale) private var scale

    private var reading: some View {
        Text(value ?? "Not measured").font(Jaryo.font(.body, scale: scale, figures: true))
    }

    var body: some View {
        VStack(spacing: Jaryo.gap) {
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline) {
                    Text(label).fixedSize()
                    Spacer(minLength: Jaryo.inset)
                    reading.fixedSize()
                }
                VStack(alignment: .leading) { Text(label); reading }
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
        }
        .padding(.top, Jaryo.gap)
        .accessibilityElement(children: .combine)
    }
}

struct EvidenceInspector: View {
    let reading: Evidence.Reading
    let close: () -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Jaryo.gap) {
                StatusLabel(title: reading.label, detail: reading.displayWord)
                LedgerRow(label: "Identity", value: reading.id)
                LedgerRow(label: "Reason", value: reading.reason)
                LedgerRow(label: "Source", value: reading.fact.source)
                LedgerRow(label: "Observed", value: reading.fact.observedAt)
                LedgerRow(label: "Expires", value: reading.fact.expiresAt)
                LedgerRow(label: "Age", value: reading.ageSeconds.map { "\($0.formatted()) s" })
                LedgerRow(label: "Model at observation", value: reading.fact.evidence?.modelId)
                LedgerRow(label: "Last successful probe", value: reading.fact.evidence?.lastSuccessAt)
            }
            .textSelection(.enabled)
        }
        .safeAreaInset(edge: .bottom) {
            Button("Close evidence", action: close).keyboardShortcut(.cancelAction)
        }
        .padding(Jaryo.inset)
    }
}

enum Treatment: View {
    case loading(String)
    case empty(String, String)
    case stale(Date)
    case unknown(String)
    case failed(String, retry: () -> Void)

    @ViewBuilder var body: some View {
        switch self {
        case .loading(let phase):
            StatusLabel(title: "Loading", detail: phase)
        case .empty(let scope, let next):
            StatusLabel(title: scope, detail: next)
        case .stale(let at):
            StatusLabel(title: "Stale", detail: "Historical observation from \(at.formatted(date: .abbreviated, time: .standard)).")
        case .unknown(let reason):
            StatusLabel(title: "Unknown", detail: reason)
        case .failed(let reason, let retry):
            VStack(alignment: .leading, spacing: Jaryo.inset) {
                StatusLabel(title: "Failed", detail: reason)
                Button("Retry", action: retry).buttonStyle(PrimaryAction())
            }
        }
    }
}

struct ReviewSheet: View {
    let review: ControlReview
    let confirm: (ControlReview) -> Void
    let cancel: () -> Void
    @Environment(\.textScale) private var scale

    var body: some View {
        VStack(alignment: .leading, spacing: Jaryo.inset) {
            Text(review.title).font(Jaryo.font(.title, scale: scale)).accessibilityAddTraits(.isHeader)
            ScrollView {
                VStack(alignment: .leading, spacing: Jaryo.inset) {
                    LedgerRow(label: "Target", value: review.target)
                    Text(review.effects)
                    Text(review.duration)
                }
                .textSelection(.enabled)
            }
            HStack {
                Button("Cancel", action: cancel).keyboardShortcut(.cancelAction)
                Spacer()
                Button("Confirm") { confirm(review) }.buttonStyle(PrimaryAction())
            }
        }
        .padding(Jaryo.section)
        .frame(width: 480, height: 420)
    }
}
