import SwiftUI

@MainActor
final class Navigation: ObservableObject {
    @Published var section = SectionID.overview
    @Published var queries = [SectionID: String]()
    @Published var selections = [SectionID: String]()
    @Published var muted = Set<String>()
    @Published var allModels = false
    @Published var factID: String?
    @Published var settings = false

    func inspect(_ id: String) {
        section = .machines
        factID = id
    }
}

struct CompactHost: View {
    @ObservedObject var model: MonitorModel
    let open: (String?) -> Void
    @Environment(\.textScale) private var scale

    var body: some View {
        let capture = model.display.shown
        VStack(alignment: .leading, spacing: Jaryo.inset) {
            HStack {
                Text("AGIW").font(Jaryo.font(.emphasis, scale: scale))
                Spacer()
                Text("Inference Monitor")
            }
            ScrollView {
                VStack(alignment: .leading, spacing: Jaryo.inset) {
                    Connection(model: model)
                    if capture.phase == .observing, let evidence = capture.evidence {
                        StatusLabel(title: evidence.headline, detail: [evidence.coverageReason(),
                            "Memory " + (evidence.memoryLevel ?? "unknown")].compactMap { $0 }.joined(separator: " "))
                        CompactScreen(lanes: evidence.lanes, machines: evidence.machines,
                                      complete: evidence.complete, memory: evidence.memoryFresh ? evidence.snapshot.memory : nil,
                                      openLane: { open($0) })
                    }
                }
            }
            Button(action: { open(nil) }) {
                Text("Open dashboard").frame(maxWidth: .infinity)
            }
            .keyboardShortcut("1")
            .buttonStyle(PrimaryAction())
            HStack {
                PauseButton(model: model)
                Spacer()
                Button("Quit") { NSApp.terminate(nil) }.keyboardShortcut("q")
            }
        }
        .padding(Jaryo.inset)
        .frame(width: 384, height: NSScreen.main.map { min(488, $0.visibleFrame.height - 48) })
    }
}

private struct PauseButton: View {
    @ObservedObject var model: MonitorModel
    var body: some View {
        Button(model.paused ? "Resume display" : "Pause display", action: model.togglePause)
            .disabled(!model.paused && model.display.live.phase != .observing)
    }
}

private struct Connection: View {
    @ObservedObject var model: MonitorModel

    var body: some View {
        let capture = model.display.shown
        if model.paused {
            let at = Date(timeIntervalSince1970: capture.now)
            StatusLabel(title: "Display paused", detail: "Historical capture at \(at.formatted(date: .abbreviated, time: .standard)).")
        }
        switch model.display.live.phase {
        case .failed(let detail): Treatment.failed(detail, retry: model.start)
        case .degraded(let detail): Treatment.unknown(detail)
        case .observing:
            if let evidence = capture.evidence {
                if evidence.freshness == .stale, let at = evidence.snapshot.fullSampledAt {
                    Treatment.stale(Date(timeIntervalSince1970: at))
                } else if evidence.freshness == .unknown {
                    Treatment.unknown("The sample clock is missing or invalid.")
                }
            }
        default: Treatment.loading(model.display.live.phase.detail)
        }
    }
}

struct Dashboard: View {
    @ObservedObject var model: MonitorModel
    @ObservedObject var preferences: Preferences
    @ObservedObject var navigation: Navigation
    let configure: () -> Void
    @Environment(\.textScale) private var scale

    var body: some View {
        NavigationSplitView {
            List(SectionID.allCases, selection: $navigation.section) { section in
                Text(section.rawValue).tag(section)
            }
            .navigationSplitViewColumnWidth(min: 150, ideal: 220)
        } detail: {
            VStack(alignment: .leading, spacing: Jaryo.inset) {
                header
                Connection(model: model)
                content.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                if let message = model.controlNotice ?? model.controls.message {
                    Text(message).textSelection(.enabled)
                }
                Divider()
                HStack {
                    Text(model.display.live.phase.detail)
                    Spacer()
                    PauseButton(model: model)
                }
            }
            .padding(Jaryo.inset)
        }
        .onChange(of: navigation.section) { section in
            if section != .machines { navigation.factID = nil }
            model.show(section)
        }
        .sheet(isPresented: $navigation.settings) {
            VStack {
                PreferenceFields(preferences: preferences)
                Button("Done") { navigation.settings = false }.keyboardShortcut(.cancelAction)
            }
            .frame(minWidth: 340)
            .padding(Jaryo.inset)
        }
        .sheet(item: Binding(get: { model.controls.review }, set: { value in
            if value == nil && model.controls.review != nil { model.cancelReview() }
        })) { review in
            ReviewSheet(review: review, confirm: model.confirm, cancel: model.cancelReview)
        }
    }

    private var header: some View {
        HStack {
            Text(navigation.section.rawValue)
                .font(Jaryo.font(.title, scale: scale))
                .accessibilityAddTraits(.isHeader)
            Spacer()
            if [.overview, .machines, .models, .activity].contains(navigation.section) {
                TextField("Search", text: Binding(get: { query }, set: {
                    navigation.queries[navigation.section] = $0
                }))
                .frame(maxWidth: 220)
            }
            Button("Preferences") { navigation.settings = true }.keyboardShortcut(",")
        }
    }

    private var query: String { navigation.queries[navigation.section] ?? "" }

    private var selection: Binding<String?> {
        let section = navigation.section
        return Binding(get: { navigation.selections[section] }, set: { id in
            if id != navigation.selections[section] { model.cancelReview() }
            navigation.selections[section] = id
        })
    }

    @ViewBuilder private var content: some View {
        let capture = model.display.shown
        let pages = model.pages
        let enabled = !model.paused && !model.controls.busy && capture.phase == .observing &&
            capture.evidence?.fullFresh == true
        switch navigation.section {
        case .suite:
            SuiteScreen(page: pages.suite, now: capture.now, selection: selection, refresh: model.refresh)
        case .evaluation:
            EvaluationScreen(evaluation: pages.evaluation, jobs: pages.jobs, selection: selection, refresh: model.refresh)
        case .components:
            ComponentsScreen(components: pages.components, jev: pages.jev, enabled: enabled,
                             checkNisi: { model.review(.nisiCheck) }, checkJev: { model.review(.jevCheck) },
                             configure: configure, refresh: model.refresh)
        case .diagnostics:
            DiagnosticsScreen(evidence: capture.evidence, phase: capture.phase, now: capture.now, readiness: pages.readiness,
                              ownerActionsEnabled: enabled && model.ownerActionsOpen,
                              refresh: model.refresh, repair: { model.review(.repair($0)) },
                              headless: { model.review(.headless($0)) })
        case .setup:
            SetupScreen(evidence: capture.evidence, components: pages.components, jev: pages.jev,
                        navigate: { navigation.section = $0 }, refresh: model.refresh)
        case .overview, .machines, .models, .activity:
            if capture.phase == .observing, let evidence = capture.evidence {
                snapshotScreen(evidence, enabled: enabled)
            }
        }
    }

    @ViewBuilder private func snapshotScreen(_ evidence: Evidence, enabled: Bool) -> some View {
        switch navigation.section {
        case .overview:
            OverviewScreen(evidence: evidence, query: query, inspect: navigation.inspect,
                           navigate: { navigation.section = $0 })
        case .machines:
            FactLayout(evidence: evidence, selection: $navigation.factID) {
                MachinesScreen(evidence: evidence, query: query, selection: $navigation.factID, muted: $navigation.muted)
            }
        case .models:
            ModelsScreen(evidence: evidence, query: query, selection: selection, allModels: $navigation.allModels,
                         enabled: enabled, load: { model.review(.load($0)) }, unload: { model.review(.unload($0)) },
                         autoUnload: { model.review(.autoUnload($0)) })
        case .activity:
            ActivityScreen(evidence: evidence, query: query, selection: selection,
                           disconnected: model.disconnected, dismiss: model.dismissDisconnected)
        default: EmptyView()
        }
    }
}

private struct FactLayout<Content: View>: View {
    let evidence: Evidence
    @Binding var selection: String?
    @ViewBuilder let content: () -> Content

    var body: some View {
        GeometryReader { geometry in
            let narrow = geometry.size.width < 740
            HStack {
                content().frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                if !narrow && selection != nil {
                    Divider()
                    inspector.frame(width: 300)
                }
            }
            .sheet(isPresented: Binding(get: { narrow && selection != nil }, set: {
                if !$0 && narrow { selection = nil }
            })) {
                inspector.frame(width: 360, height: 420)
            }
        }
    }

    @ViewBuilder private var inspector: some View {
        if let reading = (evidence.machines + evidence.lanes).first(where: { $0.id == selection }) {
            EvidenceInspector(reading: reading, close: { selection = nil })
        } else {
            VStack {
                Treatment.unknown("This observation is absent from the current sample.")
                Button("Close") { selection = nil }.keyboardShortcut(.cancelAction)
            }
            .padding(Jaryo.inset)
        }
    }
}
