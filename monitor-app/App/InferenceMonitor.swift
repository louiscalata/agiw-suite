import SwiftUI
import Metal

@main
struct InferenceMonitor: App {
    @NSApplicationDelegateAdaptor(MonitorDelegate.self) private var delegate

    var body: some Scene {
        MenuBarExtra {
            Surface(preferences: delegate.preferences) {
                CompactHost(model: delegate.model, open: delegate.openDashboard)
            }
        } label: {
            BadgeLabel(model: delegate.model)
        }
        .menuBarExtraStyle(.window)
        .commands {
            CommandGroup(after: .windowArrangement) {
                Button("Open Dashboard") { delegate.openDashboard(nil) }
                    .keyboardShortcut("1")
            }
        }
    }
}

private struct BadgeLabel: View {
    @ObservedObject var model: MonitorModel

    var body: some View {
        let badge = model.display.live.badge
        HStack(spacing: 4) {
            Image("MenuBarMark").renderingMode(.template).resizable().frame(width: 22, height: 16)
            Text(badge.text)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Inference Monitor")
        .accessibilityValue("\(badge.text). \(badge.detail) \(model.display.live.phase.detail)")
    }
}

private final class InstanceLock {
    enum Failure: Error { case occupied, access }
    private let descriptor: Int32

    // Monitor.swift: init()
    init() throws {
        let directory = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".local/state/inference-monitor", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        let path = directory.appendingPathComponent("app.lock").path
        let fd = open(path, O_CREAT | O_RDWR | O_CLOEXEC | O_NOFOLLOW, S_IRUSR | S_IWUSR)
        guard fd >= 0 else { throw Failure.access }
        guard flock(fd, LOCK_EX | LOCK_NB) == 0 else {
            let failure: Failure = errno == EWOULDBLOCK ? .occupied : .access
            close(fd)
            throw failure
        }
        descriptor = fd
    }

    deinit { close(descriptor) }
}

@MainActor
final class MonitorDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    let preferences = Preferences(read: UserDefaults.standard.object(forKey:),
                                  save: { UserDefaults.standard.set($1, forKey: $0) })
    let model = MonitorModel(plan: {
        try LaunchPlan(choice: Bundle.main.object(forInfoDictionaryKey: "AGIWMonitorServer") as? String,
                       resources: Bundle.main.resourceURL,
                       ceiling: MTLCreateSystemDefaultDevice()?.recommendedMaxWorkingSetSize)
    })
    private var lock: InstanceLock?
    private var observation: NSKeyValueObservation?
    private var dashboard: NSWindow?
    private let frameKey = "dashboardWindowFrame"

    private func alert(_ message: String) {
        let alert = NSAlert()
        alert.messageText = "Inference Monitor"
        alert.informativeText = message
        alert.runModal()
    }

    // Monitor.swift: func start() -> Bool
    private func admitted() -> Bool {
        func instance(_ app: NSRunningApplication) -> Instance {
            Instance(bundle: app.bundleIdentifier, executable: app.executableURL?.lastPathComponent,
                     pid: app.processIdentifier, terminated: app.isTerminated)
        }
        return instance(.current).admitted(among: NSWorkspace.shared.runningApplications.map(instance))
    }

    // Monitor.swift: func applicationDidFinishLaunching(_ notification: Notification)
    func applicationDidFinishLaunching(_ notification: Notification) {
        do { lock = try InstanceLock() }
        catch InstanceLock.Failure.occupied { NSApp.terminate(nil); return }
        catch {
            alert("Cannot open the single-instance lock. Check permissions for the Inference Monitor state folder.")
            NSApp.terminate(nil)
            return
        }
        guard admitted() else { NSApp.terminate(nil); return }
        _ = Jaryo.fonts
        observation = NSWorkspace.shared.observe(\.runningApplications, options: [.new]) { [weak self] _, _ in
            DispatchQueue.main.async { [weak self] in
                guard let self, self.observation != nil, !self.admitted() else { return }
                NSApp.terminate(nil)
            }
        }
        guard admitted() else { NSApp.terminate(nil); return }
        guard Bundle.main.image(forResource: "MenuBarMark") != nil else {
            alert("The menu bar mark is missing. Reinstall this build.")
            NSApp.terminate(nil)
            return
        }
        NSApp.setActivationPolicy(.accessory)
        model.start()
    }

    func applicationWillTerminate(_ notification: Notification) {
        observation?.invalidate()
        observation = nil
        model.quit()
        lock = nil
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        openDashboard(nil)
        return false
    }

    // Monitor.swift: func openDashboardWindow(_ sender: Any?)
    func openDashboard(_ factID: String?) {
        guard let screen = NSScreen.main?.visibleFrame else {
            alert("No visible screen is available for the dashboard.")
            return
        }
        if dashboard == nil {
            let root = Surface(preferences: preferences) { [model, preferences, navigation, weak self] in
                Dashboard(model: model, preferences: preferences, navigation: navigation, configure: { self?.configure() })
            }
            let window = NSWindow(contentViewController: NSHostingController(rootView: root))
            window.styleMask = [.titled, .closable, .miniaturizable, .resizable]
            window.title = "Inference Monitor"
            window.minSize = NSSize(width: 640, height: 460)
            window.isReleasedWhenClosed = false
            window.setContentSize(NSSize(width: min(1150, screen.width - 48), height: min(800, screen.height - 64)))
            window.delegate = self
            dashboard = window
        }
        guard let window = dashboard else { return }
        if !window.isVisible {
            let saved = UserDefaults.standard.string(forKey: frameKey).map(NSRectFromString)
            if let frame = Placement.restoredFrame(saved: saved, screens: NSScreen.screens.map(\.visibleFrame),
                                                   minimum: window.minSize) {
                window.setFrame(frame, display: false)
            } else { window.center() }
        }
        if let factID { navigation.inspect(factID) }
        if window.isMiniaturized { window.deminiaturize(nil) }
        model.show(navigation.section)
        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
    }

    let navigation = Navigation()

    // Monitor.swift: private func rememberWindowFrame(_ notification: Notification)
    private func rememberFrame() {
        guard let dashboard, dashboard.isVisible, !dashboard.isMiniaturized,
              !dashboard.styleMask.contains(.fullScreen) else { return }
        UserDefaults.standard.set(NSStringFromRect(dashboard.frame), forKey: frameKey)
    }

    func windowDidMove(_ notification: Notification) { rememberFrame() }
    func windowDidResize(_ notification: Notification) { rememberFrame() }
    func windowWillClose(_ notification: Notification) { model.show(nil) }
    func windowDidMiniaturize(_ notification: Notification) { model.show(nil) }
    func windowDidDeminiaturize(_ notification: Notification) { model.show(navigation.section) }

    // Monitor.swift: func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage)
    private func configure() {
        guard !model.controls.busy, !model.paused else {
            alert("Resume the display and finish the current operation before changing Jev settings.")
            return
        }
        guard model.configurationHelper?.isRunning != true else { return }
        guard let tool = Bundle.main.executableURL?.deletingLastPathComponent().appendingPathComponent("JevKeychain"),
              FileManager.default.isExecutableFile(atPath: tool.path) else {
            alert("The Jev Keychain helper is missing. Reinstall this build.")
            return
        }
        let generation = model.generation
        let process = Process()
        process.executableURL = tool
        process.arguments = ["configure"]
        process.environment = ["PATH": "/usr/bin:/bin"]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        process.terminationHandler = { [weak self] stopped in
            let status = stopped.terminationStatus
            DispatchQueue.main.async { [weak self] in
                guard let self, self.model.configurationHelper === stopped, self.model.generation == generation else { return }
                if status != 0 { self.alert("Jev configuration did not finish successfully.") }
                self.model.refresh()
            }
        }
        do { try process.run(); model.configurationHelper = process }
        catch { alert("The Jev Keychain helper could not start. Reinstall this build.") }
    }
}
