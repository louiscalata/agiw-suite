import Cocoa
import WebKit
import Darwin
import Metal

private let bundleIdentifier = "local.codemode.inference-monitor"
private let appName = "Inference Monitor"

// BEGIN MONITOR INSTANCE POLICY
struct MonitorInstanceCandidate: Equatable, Sendable {
    let bundleIdentifier: String
    let executableName: String?
    let processIdentifier: Int32
    let launchDate: Date?
    let isTerminated: Bool
}

enum MonitorInstancePhase { case startup, running }

enum MonitorInstancePolicy {
    static let executableNames: [String: String] = [
        "local.codemode.inference-monitor": "InferenceMonitor",
        "com.louiscalata.agiw.inference-monitor.mas": "AgiwInferenceMonitor"
    ]
    static let bundleIdentifiers = Set(executableNames.keys)

    static func shouldExit(current: MonitorInstanceCandidate,
                           others: [MonitorInstanceCandidate],
                           phase: MonitorInstancePhase) -> Bool {
        guard bundleIdentifiers.contains(current.bundleIdentifier), !current.isTerminated else { return false }
        // AppKit helpers can inherit the enclosing application's bundle ID.
        // Only the two main executables may participate in this election.
        guard executableNames[current.bundleIdentifier] == current.executableName else { return true }
        let peers = others.filter {
            bundleIdentifiers.contains($0.bundleIdentifier) && !$0.isTerminated &&
                executableNames[$0.bundleIdentifier] == $0.executableName &&
                $0.processIdentifier != current.processIdentifier
        }
        let candidates = [current] + peers
        // A fixed PID ordering cannot change when another candidate's date is
        // missing or that candidate departs. It makes no chronology claim.
        switch phase {
        case .startup, .running:
            let winner = candidates.min { $0.processIdentifier < $1.processIdentifier }
            return winner?.processIdentifier != current.processIdentifier
        }
    }
}
// END MONITOR INSTANCE POLICY

/// Coordinates only the two Monitor apps; it never discovers or signals worker processes.
final class MonitorInstanceCoordinator {
    private var cancelObservation: (() -> Void)?
    private let current: () -> MonitorInstanceCandidate
    private let snapshot: () -> [MonitorInstanceCandidate]
    private let subscribe: (@escaping () -> Void) -> (() -> Void)
    private let requestSelfTermination: () -> Void
    private var stopping = false

    init(current: @escaping () -> MonitorInstanceCandidate,
         snapshot: @escaping () -> [MonitorInstanceCandidate],
         subscribe: @escaping (@escaping () -> Void) -> (() -> Void),
         requestSelfTermination: @escaping () -> Void) {
        self.current = current
        self.snapshot = snapshot
        self.subscribe = subscribe
        self.requestSelfTermination = requestSelfTermination
    }

    convenience init(requestSelfTermination: @escaping () -> Void) {
        func candidate(_ app: NSRunningApplication) -> MonitorInstanceCandidate {
            MonitorInstanceCandidate(bundleIdentifier: app.bundleIdentifier ?? "",
                                     executableName: app.executableURL?.lastPathComponent,
                                     processIdentifier: app.processIdentifier,
                                     launchDate: app.launchDate, isTerminated: app.isTerminated)
        }
        self.init(current: { candidate(.current) },
                  snapshot: { NSWorkspace.shared.runningApplications.map(candidate) },
                  subscribe: { changed in
                      let token = NSWorkspace.shared.observe(\.runningApplications, options: [.new]) { _, _ in
                          DispatchQueue.main.async(execute: changed)
                      }
                      return { token.invalidate() }
                  }, requestSelfTermination: requestSelfTermination)
    }

    private func shouldExit(_ phase: MonitorInstancePhase) -> Bool {
        MonitorInstancePolicy.shouldExit(current: current(), others: snapshot(), phase: phase)
    }

    func start() -> Bool {
        guard !shouldExit(.startup) else { return false }
        // LSUIElement apps do not produce Workspace didLaunch notifications.
        cancelObservation = subscribe { [weak self] in
            guard let self = self, !self.stopping, self.shouldExit(.running) else { return }
            self.stop()
            self.requestSelfTermination()
        }
        // Close the snapshot/subscription gap before any status item or observer starts.
        guard !shouldExit(.startup) else { stop(); return false }
        return true
    }

    func stop() {
        stopping = true
        cancelObservation?()
        cancelObservation = nil
    }
}
// END MONITOR INSTANCE COORDINATOR

// BEGIN MONITOR SHELL POLICY
/// The two native surfaces. The compact popover keeps the map; the dashboard window opens Overview.
enum MonitorSurface { case compact, window }

/// Theme and text size as the pages store them. Both are closed sets; any other value is refused.
struct MonitorPreferences: Equatable {
    static let themeKey = "agiw-theme"
    static let textSizeKey = "agiw-text-size"
    static let themes = ["system", "light", "dark"]
    static let textSizes = ["100", "125", "150", "200"]

    let theme: String
    let textSize: String

    /// Saved values. A missing or unoffered value falls back to the page default for that field only.
    init(savedTheme: Any?, savedTextSize: Any?) {
        let theme = savedTheme as? String
        let textSize = savedTextSize as? String
        self.theme = theme.flatMap { Self.themes.contains($0) ? $0 : nil } ?? "system"
        self.textSize = textSize.flatMap { Self.textSizes.contains($0) ? $0 : nil } ?? "100"
    }

    /// A pair reported by a page. Nil unless both values are offered, so a malformed report changes nothing.
    static func reported(theme: Any?, textSize: Any?) -> MonitorPreferences? {
        guard let theme = theme as? String, themes.contains(theme),
              let textSize = textSize as? String, textSizes.contains(textSize) else { return nil }
        return MonitorPreferences(savedTheme: theme, savedTextSize: textSize)
    }

    /// True only when the page held a different pair before its write; a same-value rewrite is no choice.
    static func isChange(_ reported: MonitorPreferences, previousTheme: Any?, previousTextSize: Any?) -> Bool {
        let theme = previousTheme as? String
        let textSize = previousTextSize as? String
        return theme != reported.theme || textSize != reported.textSize
    }
}

// BEGIN MONITOR PYTHON POLICY
enum MonitorPythonPolicy {
    static func chosenPath(
        _ candidates: [String],
        isExecutable: (String) -> Bool,
        developerDirectory: () -> String?
    ) -> String? {
        for candidate in candidates {
            if candidate == "/usr/bin/python3" {
                guard isExecutable(candidate) else { continue }
                guard let directory = developerDirectory(), !directory.isEmpty else { continue }
                let root = directory.hasSuffix("/") ? String(directory.dropLast()) : directory
                guard isExecutable(root + "/usr/bin/python3") else { continue }
                return candidate
            }
            if isExecutable(candidate) {
                return candidate
            }
        }
        return nil
    }

    static func activeDeveloperDirectory() -> String? {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/xcode-select")
        process.arguments = ["-p"]
        let output = Pipe()
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            return nil
        }
        process.waitUntilExit()
        guard process.terminationStatus == 0 else { return nil }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        guard let text = String(data: data, encoding: .utf8) else { return nil }
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}
// END MONITOR PYTHON POLICY

enum MonitorShellPolicy {
    static func landingPath(_ surface: MonitorSurface) -> String {
        switch surface {
        case .compact: return "/monitor"
        case .window: return "/"
        }
    }

    /// The page a surface opens, on the observer's own origin.
    static func landingURL(_ surface: MonitorSurface, origin: URL) -> URL? {
        URL(string: landingPath(surface), relativeTo: origin)?.absoluteURL
    }

    /// A saved window frame moved and shrunk to fit the visible screen it overlaps most.
    /// Nil when nothing usable was saved or the frame overlaps no screen; the caller then centres.
    static func restoredFrame(saved: CGRect?, screens: [CGRect], minimum: CGSize) -> CGRect? {
        func usable(_ rect: CGRect) -> Bool {
            [rect.origin.x, rect.origin.y, rect.width, rect.height].allSatisfy { $0.isFinite }
                && rect.width >= 1 && rect.height >= 1
        }
        guard let saved = saved, usable(saved) else { return nil }
        var best: CGRect?
        var bestArea: CGFloat = 0
        for screen in screens where usable(screen) {
            let overlap = screen.intersection(saved)
            let area = overlap.isNull ? 0 : overlap.width * overlap.height
            if area > bestArea {
                best = screen
                bestArea = area
            }
        }
        guard let screen = best else { return nil }
        let width = min(max(saved.width, minimum.width), screen.width)
        let height = min(max(saved.height, minimum.height), screen.height)
        let x = min(max(saved.minX, screen.minX), screen.maxX - width)
        let y = min(max(saved.minY, screen.minY), screen.maxY - height)
        return CGRect(x: x, y: y, width: width, height: height)
    }

    /// A cancelled load, or one the navigation policy stopped (an external documentation link),
    /// leaves the current page in place. Any other failure leaves no usable page.
    static func recoversFromNavigationFailure(domain: String, code: Int) -> Bool {
        if code == NSURLErrorCancelled { return false }
        if domain == "WebKitErrorDomain" && code == 102 { return false }
        return true
    }

    /// Document-start script: writes the kept pair into the page's own storage keys, then reports
    /// later writes to those two keys. The web store stays nonpersistent; the shell keeps the pair.
    static func preferenceScript(_ preferences: MonitorPreferences, origin: String) -> String? {
        guard let data = try? JSONSerialization.data(withJSONObject: [
                  "origin": origin, "themeKey": MonitorPreferences.themeKey,
                  "textSizeKey": MonitorPreferences.textSizeKey,
                  "theme": preferences.theme, "textSize": preferences.textSize]),
              let settings = String(data: data, encoding: .utf8) else { return nil }
        let seed = """
        (() => {
          const settings = \(settings);
          if (location.origin !== settings.origin) return;
          let store = null;
          try { store = window.localStorage; } catch (_) { return; }
          if (!store) return;
          try {
            store.setItem(settings.themeKey, settings.theme);
            store.setItem(settings.textSizeKey, settings.textSize);
          } catch (_) { return; }
          const write = Storage.prototype.setItem;
          const pair = () => {
            try { return [store.getItem(settings.themeKey), store.getItem(settings.textSizeKey)]; }
            catch (_) { return null; }
          };
          Storage.prototype.setItem = function (key) {
            const watched = this === store &&
              (String(key) === settings.themeKey || String(key) === settings.textSizeKey);
            const before = watched ? pair() : null;
            write.apply(this, arguments);
            if (!watched || !before) return;
            const after = pair();
            // A rewrite of the value the page already held (a stale page repainting 'system') is not a choice.
            if (!after || (after[0] === before[0] && after[1] === before[1])) return;
            try {
              window.webkit.messageHandlers.monitor.postMessage({action: 'preferences',
                theme: after[0], textSize: after[1], previousTheme: before[0], previousTextSize: before[1]});
            } catch (_) { /* no native bridge: the page keeps its own value */ }
          };
        })();
        """
        return seed
    }
}
// END MONITOR SHELL POLICY

// This lock belongs only to the observer app. Pipeline and model locks are never touched.
final class InstanceLock {
    private var descriptor: Int32 = -1

    init() throws {
        let directory = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".local/state/inference-monitor", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        let path = directory.appendingPathComponent("app.lock").path
        descriptor = open(path, O_CREAT | O_RDWR | O_CLOEXEC, S_IRUSR | S_IWUSR)
        guard descriptor >= 0 else { throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno)) }
        guard flock(descriptor, LOCK_EX | LOCK_NB) == 0 else {
            close(descriptor)
            descriptor = -1
            throw NSError(domain: NSPOSIXErrorDomain, code: Int(EWOULDBLOCK))
        }
        // A server child must never retain the single-instance lock after its parent exits.
        _ = fcntl(descriptor, F_SETFD, FD_CLOEXEC)
    }

    deinit {
        if descriptor >= 0 {
            flock(descriptor, LOCK_UN)
            close(descriptor)
        }
    }
}

/// NSViewController has no appearance callback. The root view does, since macOS 10.14.
private final class AppearanceView: NSView {
    weak var chrome: DashboardController?
    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        chrome?.paintChrome()
    }
}

final class DashboardController: NSViewController {
    private unowned let owner: AppDelegate
    let webView: WKWebView
    let surface: MonitorSurface
    /// The observer origin this surface was last asked to show.
    private(set) var expectedOrigin: URL?
    private(set) var activeNavigation: WKNavigation?
    private var preferences: MonitorPreferences
    private var scriptOrigin: String?
    private var capabilityScript: String?
    private(set) var needsRetry = false
    private var retryCount = 0
    private var retryTimer: Timer?
    private let waiting = NSView()
    private let titleLabel = NSTextField(labelWithString: "Starting Inference Monitor")
    private let detailLabel = NSTextField(wrappingLabelWithString: "Connecting to the local observation service…")
    private let spinner = NSProgressIndicator()

    init(owner: AppDelegate, surface: MonitorSurface, preferences: MonitorPreferences) {
        self.owner = owner
        self.surface = surface
        self.preferences = preferences
        let configuration = WKWebViewConfiguration()
        // Each surface keeps its own nonpersistent store. Theme and text size are kept by the
        // shell and written back at document start, so no other site data outlives the process.
        configuration.websiteDataStore = .nonPersistent()
        configuration.preferences.javaScriptCanOpenWindowsAutomatically = false
        configuration.userContentController.add(owner, name: "monitor")
        webView = WKWebView(frame: .zero, configuration: configuration)
        super.init(nibName: nil, bundle: nil)
        webView.navigationDelegate = owner
        webView.underPageBackgroundColor = .black
    }

    /// Black or white from the system appearance. The waiting copy stays ink on paper, with no gray.
    fileprivate func paintChrome() {
        let dark = view.effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) != .aqua
        let paper = dark ? NSColor.black : NSColor.white
        let ink = dark ? NSColor.white : NSColor.black
        view.layer?.backgroundColor = paper.cgColor
        waiting.wantsLayer = true
        waiting.layer?.backgroundColor = paper.cgColor
        titleLabel.textColor = ink
        detailLabel.textColor = ink
        webView.underPageBackgroundColor = paper
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    override func loadView() {
        let root = AppearanceView(frame: NSRect(x: 0, y: 0, width: 820, height: 660))
        root.chrome = self
        root.wantsLayer = true
        root.layer?.backgroundColor = NSColor.black.cgColor
        view = root
        webView.translatesAutoresizingMaskIntoConstraints = false
        waiting.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(webView)
        root.addSubview(waiting)
        NSLayoutConstraint.activate([
            webView.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            webView.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            webView.topAnchor.constraint(equalTo: root.topAnchor),
            webView.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            waiting.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            waiting.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            waiting.topAnchor.constraint(equalTo: root.topAnchor),
            waiting.bottomAnchor.constraint(equalTo: root.bottomAnchor)
        ])
        titleLabel.font = .systemFont(ofSize: 22, weight: .semibold)
        detailLabel.font = .systemFont(ofSize: 14)
        detailLabel.alignment = .center
        detailLabel.maximumNumberOfLines = 5
        spinner.style = .spinning
        spinner.controlSize = .regular
        spinner.startAnimation(nil)
        let stack = NSStackView(views: [spinner, titleLabel, detailLabel])
        stack.orientation = .vertical
        stack.alignment = .centerX
        stack.spacing = 18
        stack.translatesAutoresizingMaskIntoConstraints = false
        waiting.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.centerXAnchor.constraint(equalTo: waiting.centerXAnchor),
            stack.centerYAnchor.constraint(equalTo: waiting.centerYAnchor),
            stack.widthAnchor.constraint(lessThanOrEqualTo: waiting.widthAnchor, constant: -64),
            detailLabel.widthAnchor.constraint(lessThanOrEqualToConstant: 560)
        ])
        webView.isHidden = true
        paintChrome()
    }

    func loadDashboard(_ origin: URL) {
        _ = view
        expectedOrigin = origin
        needsRetry = false
        showMessage("Connecting to the dashboard", detail: "Reading live, observed model activity…", isError: false)
        activeNavigation = loadLandingPage(origin)
        if activeNavigation == nil { owner.recoverPage(webView) }
    }

    private func loadLandingPage(_ origin: URL) -> WKNavigation? {
        guard let url = MonitorShellPolicy.landingURL(surface, origin: origin) else { return nil }
        return webView.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10))
    }

    func setControlCapability(_ capability: String?, origin: URL) {
        capabilityScript = nil
        scriptOrigin = origin.port.map { "http://127.0.0.1:\($0)" }
        defer { installUserScripts() }
        guard let capability = capability,
              let data = try? JSONSerialization.data(withJSONObject: ["capability": capability,
                  "origin": "http://127.0.0.1:\(origin.port!)"]),
              let settings = String(data: data, encoding: .utf8) else { return }
        // Only this nonpersistent native page receives the per-launch capability.
        let source = """
        (() => {
          const settings = \(settings);
          if (location.origin !== settings.origin) return;
          const original = window.fetch.bind(window);
          window.fetch = (input, init) => {
            const outgoing = new Request(typeof input === 'string' ? new URL(input, location.href) : input, init);
            if (outgoing.method === 'POST' && new URL(outgoing.url).origin === settings.origin) {
              outgoing.headers.set('X-AGIW-Control', settings.capability);
            }
            return original(outgoing);
          };
        })();
        """
        capabilityScript = source
    }

    /// Takes effect at the next document start in this surface; a page already shown is not repainted.
    func setPreferences(_ updated: MonitorPreferences) {
        guard updated != preferences else { return }
        preferences = updated
        installUserScripts()
    }

    private func installUserScripts() {
        let scripts = webView.configuration.userContentController
        scripts.removeAllUserScripts()
        let seed = scriptOrigin.flatMap { MonitorShellPolicy.preferenceScript(preferences, origin: $0) }
        // Preferences first: the page reads its storage keys as soon as its own scripts run.
        for source in [seed, capabilityScript].compactMap({ $0 }) {
            scripts.addUserScript(WKUserScript(source: source, injectionTime: .atDocumentStart, forMainFrameOnly: true))
        }
    }

    func navigationFailed() {
        needsRetry = true
        showMessage("Dashboard unavailable", detail: "Reconnecting to the local dashboard…", isError: false)
    }

    func retryIfNeeded(_ url: URL) {
        guard needsRetry, expectedOrigin == url, retryTimer == nil else { return }
        guard retryCount < 5 else {
            showMessage("Dashboard unavailable", detail: "The local dashboard could not load after several attempts. Quit and reopen Inference Monitor to retry.", isError: true)
            return
        }
        guard owner.observerHealthy else { return }
        let delay = min(4.0, 0.25 * pow(2.0, Double(retryCount)))
        retryCount += 1
        retryTimer = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { [weak self] _ in
            guard let self = self else { return }
            self.retryTimer = nil
            guard self.needsRetry, self.expectedOrigin == url else { return }
            self.loadDashboard(url)
        }
        if let timer = retryTimer { RunLoop.main.add(timer, forMode: .common) }
    }

    func cancelRetry() {
        retryTimer?.invalidate()
        retryTimer = nil
        retryCount = 0
        needsRetry = false
        expectedOrigin = nil
        activeNavigation = nil
        webView.stopLoading()
    }

    func showMessage(_ title: String, detail: String, isError: Bool) {
        _ = view
        titleLabel.stringValue = title
        detailLabel.stringValue = detail
        waiting.isHidden = false
        webView.isHidden = true
        if isError { spinner.stopAnimation(nil) } else { spinner.startAnimation(nil) }
        spinner.isHidden = isError
    }

    func showDashboard() {
        retryTimer?.invalidate()
        retryTimer = nil
        retryCount = 0
        needsRetry = false
        waiting.isHidden = true
        webView.isHidden = false
        spinner.stopAnimation(nil)
    }

    func invalidate() {
        cancelRetry()
        webView.configuration.userContentController.removeScriptMessageHandler(forName: "monitor")
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate, WKNavigationDelegate, WKScriptMessageHandler, NSWindowDelegate {
    private var instanceLock: InstanceLock?
    private var instanceCoordinator: MonitorInstanceCoordinator?
    private var statusItem: NSStatusItem!
    private var popover: NSPopover!
    private var popoverDashboard: DashboardController!
    private var windowDashboard: DashboardController?
    private var dashboardWindow: NSWindow?
    private var observer: Process?
    private var jevSetupProcess: Process?
    private var stdoutPipe: Pipe?
    private var stderrPipe: Pipe?
    private var startupBytes = Data()
    private var errorBytes = Data()
    private var startupTimer: Timer?
    private var pollingTimer: Timer?
    private var restartTimer: Timer?
    private var stableTimer: Timer?
    private var restartDelay: TimeInterval = 1
    private var observerGeneration: UInt64 = 0
    private var origin: URL?
    private var controlCapability: String?
    private var requestInFlight = false
    private var pollFailures = 0
    fileprivate private(set) var observerHealthy = false
    private var terminating = false
    private var serviceError: String?
    private let defaults = UserDefaults.standard
    private static let themeDefault = "preferenceTheme"
    private static let textSizeDefault = "preferenceTextSize"
    private static let windowFrameDefault = "dashboardWindowFrame"
    private lazy var preferences = MonitorPreferences(
        savedTheme: defaults.string(forKey: Self.themeDefault),
        savedTextSize: defaults.string(forKey: Self.textSizeDefault))
    private let session: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.timeoutIntervalForRequest = 1
        configuration.timeoutIntervalForResource = 1
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.urlCache = nil
        return URLSession(configuration: configuration)
    }()

    func applicationDidFinishLaunching(_ notification: Notification) {
        do {
            instanceLock = try InstanceLock()
        } catch {
            // LaunchServices normally coalesces opens; flock handles simultaneous direct launches.
            NSApp.terminate(nil)
            return
        }
        let coordinator = MonitorInstanceCoordinator { NSApp.terminate(nil) }
        instanceCoordinator = coordinator
        guard coordinator.start() else {
            NSApp.terminate(nil)
            return
        }
        NSApp.setActivationPolicy(.accessory)
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        if let button = statusItem.button {
            // The AGIW letters as a template image (macOS tints it); the system symbol is only a fallback.
            let mark = Bundle.main.image(forResource: "MenuBarMark")
            mark?.size = NSSize(width: 22, height: 16)
            mark?.accessibilityDescription = "Inference Monitor"
            button.image = mark ?? NSImage(systemSymbolName: "cpu", accessibilityDescription: "Inference Monitor")
            button.image?.isTemplate = true
            button.imagePosition = .imageLeading
            button.title = " ?"
            button.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
            button.toolTip = "Inference Monitor · starting observer"
            button.target = self
            button.action = #selector(statusClicked(_:))
            button.sendAction(on: [.leftMouseUp, .rightMouseUp])
            button.setAccessibilityLabel("Inference Monitor")
        }
        popoverDashboard = DashboardController(owner: self, surface: .compact, preferences: preferences)
        popover = NSPopover()
        popover.behavior = .transient
        popover.animates = true
        popover.contentViewController = popoverDashboard
        popover.contentSize = NSSize(width: 820, height: 660)
        configureApplicationMenu()
        launchObserver()
        // Explicit diagnostic launch; ordinary background opens remain menu-only.
        if CommandLine.arguments.contains("--show-window") {
            openDashboardWindow(nil)
        }
    }

    // Repeated background opens must neither create another observer nor steal focus.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool { false }

    private func configureApplicationMenu() {
        let menuBar = NSMenu()
        let applicationItem = NSMenuItem(title: appName, action: nil, keyEquivalent: "")
        let applicationMenu = NSMenu(title: appName)
        let compact = NSMenuItem(title: "Show Compact Monitor", action: #selector(toggleCompactMonitor(_:)), keyEquivalent: "m")
        compact.keyEquivalentModifierMask = [.command, .shift]
        compact.target = self
        applicationMenu.addItem(compact)
        let dashboard = NSMenuItem(title: "Open Dashboard", action: #selector(openDashboardWindow(_:)), keyEquivalent: "1")
        dashboard.keyEquivalentModifierMask = [.command]
        dashboard.target = self
        applicationMenu.addItem(dashboard)
        applicationMenu.addItem(.separator())
        let quit = NSMenuItem(title: "Quit Inference Monitor", action: #selector(quitMonitor(_:)), keyEquivalent: "q")
        quit.keyEquivalentModifierMask = [.command]
        quit.target = self
        applicationMenu.addItem(quit)
        applicationItem.submenu = applicationMenu
        menuBar.addItem(applicationItem)
        NSApp.mainMenu = menuBar
    }

    @objc private func statusClicked(_ sender: Any?) {
        if NSApp.currentEvent?.type == .rightMouseUp {
            popover.performClose(nil)
            let menu = NSMenu()
            let open = NSMenuItem(title: "Open Dashboard Window", action: #selector(openDashboardWindow(_:)), keyEquivalent: "")
            open.target = self
            menu.addItem(open)
            menu.addItem(.separator())
            let quit = NSMenuItem(title: "Quit Inference Monitor", action: #selector(quitMonitor(_:)), keyEquivalent: "q")
            quit.target = self
            menu.addItem(quit)
            statusItem.menu = menu
            statusItem.button?.performClick(nil)
            statusItem.menu = nil
            return
        }
        toggleCompactMonitor(sender)
    }

    @objc private func toggleCompactMonitor(_ sender: Any?) {
        if popover.isShown { popover.performClose(nil); return }
        guard let button = statusItem.button else { return }
        let screen = button.window?.screen ?? NSScreen.main
        let visible = screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1280, height: 800)
        popover.contentSize = NSSize(width: min(820, max(360, visible.width - 32)),
                                    height: min(660, max(300, visible.height - 48)))
        NSApp.activate(ignoringOtherApps: true)
        popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        popover.contentViewController?.view.window?.makeKey()
    }

    @objc func openDashboardWindow(_ sender: Any?) {
        popover.performClose(nil)
        if dashboardWindow == nil {
            let controller = DashboardController(owner: self, surface: .window, preferences: preferences)
            let screen = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
            let frame = NSRect(x: 0, y: 0, width: min(1150, screen.width - 48), height: min(800, screen.height - 64))
            let window = NSWindow(contentRect: frame,
                                  styleMask: [.titled, .closable, .miniaturizable, .resizable],
                                  backing: .buffered, defer: false)
            window.title = appName
            window.contentViewController = controller
            window.minSize = NSSize(width: 640, height: 460)
            window.isReleasedWhenClosed = false
            // AppKit adopts the controller's initial 820×660 view when attached.
            // Restore the requested full-window content size after attachment.
            window.setContentSize(frame.size)
            window.center()
            // Reopen where the window was left, kept inside a screen that is attached now.
            let saved = defaults.string(forKey: Self.windowFrameDefault).map { NSRectFromString($0) }
            if let restored = MonitorShellPolicy.restoredFrame(
                saved: saved, screens: NSScreen.screens.map { $0.visibleFrame }, minimum: window.minSize) {
                window.setFrame(restored, display: false)
            }
            // Attached after placement, so the placement above is never recorded as a move.
            window.delegate = self
            dashboardWindow = window
            windowDashboard = controller
            if let error = serviceError {
                controller.showMessage("Observer unavailable", detail: error, isError: true)
            } else if let url = origin {
                controller.setControlCapability(controlCapability, origin: url)
                controller.loadDashboard(url)
            }
        }
        NSApp.activate(ignoringOtherApps: true)
        dashboardWindow?.makeKeyAndOrderFront(nil)
    }

    private func rememberWindowFrame(_ notification: Notification) {
        guard let window = notification.object as? NSWindow, window === dashboardWindow,
              !window.styleMask.contains(.fullScreen), !window.isMiniaturized else { return }
        defaults.set(NSStringFromRect(window.frame), forKey: Self.windowFrameDefault)
    }

    func windowDidMove(_ notification: Notification) { rememberWindowFrame(notification) }

    func windowDidResize(_ notification: Notification) { rememberWindowFrame(notification) }

    @objc func quitMonitor(_ sender: Any?) { NSApp.terminate(nil) }

    private func launchObserver() {
        observerGeneration += 1
        restartTimer?.invalidate()
        restartTimer = nil
        popoverDashboard?.cancelRetry()
        windowDashboard?.cancelRetry()
        serviceError = nil
        origin = nil
        controlCapability = UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
            + UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
        requestInFlight = false
        pollFailures = 0
        observerHealthy = false
        startupBytes.removeAll()
        errorBytes.removeAll()
        popoverDashboard?.showMessage("Connecting to the dashboard", detail: "Starting the local observer…", isError: false)
        windowDashboard?.showMessage("Connecting to the dashboard", detail: "Starting the local observer…", isError: false)
        guard let resources = Bundle.main.resourceURL else {
            failService("The application resources are missing. Rebuild Inference Monitor.")
            return
        }
        let process = Process()
        let arguments = ["--port", "0", "--parent-pid", String(getpid())]
        switch Bundle.main.infoDictionary?["AGIWMonitorServer"] as? String {
        case "rust":
            let server = resources.appendingPathComponent("bin/agiw-monitor")
            guard let file = try? server.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey]),
                  file.isRegularFile == true, file.isSymbolicLink == false,
                  FileManager.default.isExecutableFile(atPath: server.path) else {
                failService("The Rust observer (bin/agiw-monitor) is missing or is not a regular executable file. Rebuild Inference Monitor.")
                return
            }
            process.executableURL = server
            process.arguments = arguments
        case "python":
            let candidates = ["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"]
            guard let python = MonitorPythonPolicy.chosenPath(
                candidates,
                isExecutable: { FileManager.default.isExecutableFile(atPath: $0) },
                developerDirectory: { MonitorPythonPolicy.activeDeveloperDirectory() }
            ) else {
                failService("Python 3 is unavailable. Install Python 3, then reopen Inference Monitor.")
                return
            }
            let script = resources.appendingPathComponent("server.py")
            guard FileManager.default.fileExists(atPath: script.path) else {
                failService("The bundled observer is missing. Rebuild Inference Monitor.")
                return
            }
            process.executableURL = URL(fileURLWithPath: python)
            process.arguments = ["-I", "-B", "-u", script.path] + arguments
        default:
            failService("The app’s AGIWMonitorServer setting is missing or invalid. Rebuild Inference Monitor.")
            return
        }
        let output = Pipe()
        let errors = Pipe()
        let controlInput = Pipe()
        process.currentDirectoryURL = resources
        var environment = ProcessInfo.processInfo.environment
        for key in environment.keys.filter({ $0.hasPrefix("PYTHON") }) {
            environment.removeValue(forKey: key)
        }
        environment["PYTHONUNBUFFERED"] = "1"
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        // launchd and Finder start apps with /usr/bin:/bin:/usr/sbin:/sbin. Give
        // owner commands the same tool lookup a login shell has, so the monitor
        // does not diverge from the command line (Homebrew python3, lms, node).
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        environment["PATH"] = ["/opt/homebrew/bin", "/usr/local/bin", "\(home)/.lmstudio/bin",
                               "/usr/bin", "/bin", "/usr/sbin", "/sbin"].joined(separator: ":")
        // The unified-memory ceiling (how much shared memory the GPU may use) is only readable
        // from a Metal client. Read it once here and hand it to the observer, which labels it with
        // this source; without it the ceiling is reported as unknown, never 0.
        if let ceiling = MTLCreateSystemDefaultDevice()?.recommendedMaxWorkingSetSize, ceiling > 0 {
            environment["AGIW_GPU_WORKING_SET_BYTES"] = String(ceiling)
        } else {
            environment.removeValue(forKey: "AGIW_GPU_WORKING_SET_BYTES")
        }
        process.environment = environment
        process.standardOutput = output
        process.standardError = errors
        process.standardInput = controlInput
        stdoutPipe = output
        stderrPipe = errors
        output.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty {
                handle.readabilityHandler = nil
            } else {
                DispatchQueue.main.async { self?.consumeStartup(data) }
            }
        }
        errors.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty {
                handle.readabilityHandler = nil
            } else {
                DispatchQueue.main.async {
                    guard let self = self else { return }
                    self.errorBytes.append(data)
                    if self.errorBytes.count > 2048 { self.errorBytes = self.errorBytes.suffix(2048) }
                }
            }
        }
        process.terminationHandler = { [weak self] stopped in
            DispatchQueue.main.async {
                guard let self = self, !self.terminating, self.observer === stopped else { return }
                self.scheduleObserverRestart("The local observer stopped (exit \(stopped.terminationStatus)).")
            }
        }
        observer = process
        defer {
            try? controlInput.fileHandleForReading.close()
            try? controlInput.fileHandleForWriting.close()
        }
        do {
            try process.run()
            try controlInput.fileHandleForWriting.write(contentsOf: Data((controlCapability! + "\n").utf8))
            startupTimer = Timer.scheduledTimer(withTimeInterval: 10, repeats: false) { [weak self] _ in
                guard let self = self, self.origin == nil else { return }
                self.failService("The local observer did not become ready. Reconnecting…")
                if self.observer?.isRunning == true { self.observer?.terminate() }
            }
        } catch {
            if process.isRunning { process.terminate() }
            scheduleObserverRestart("Could not start the local observer: \(error.localizedDescription)")
        }
    }

    private func scheduleObserverRestart(_ reason: String) {
        guard !terminating, restartTimer == nil else { return }
        observerGeneration += 1
        stableTimer?.invalidate()
        stableTimer = nil
        popoverDashboard?.cancelRetry()
        windowDashboard?.cancelRetry()
        origin = nil
        requestInFlight = false
        pollFailures = 0
        observerHealthy = false
        let delay = restartDelay
        restartDelay = min(30, restartDelay * 2)
        failService("\(reason) Retrying in \(Int(delay)) second\(delay == 1 ? "" : "s")…")
        restartTimer = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { [weak self] _ in
            guard let self = self, !self.terminating else { return }
            self.restartTimer = nil
            self.launchObserver()
        }
        if let timer = restartTimer { RunLoop.main.add(timer, forMode: .common) }
    }

    private func consumeStartup(_ data: Data) {
        guard origin == nil, serviceError == nil, !terminating else { return }
        startupBytes.append(data)
        guard startupBytes.count <= 4096 else {
            failService("The observer returned an invalid startup response. Reconnecting…")
            if observer?.isRunning == true { observer?.terminate() }
            return
        }
        guard let newline = startupBytes.firstIndex(of: 10) else { return }
        let line = startupBytes.prefix(upTo: newline)
        guard let object = try? JSONSerialization.jsonObject(with: line) as? [String: Any],
              let port = object["port"] as? Int, (1...65535).contains(port),
              let pid = object["pid"] as? Int, pid == Int(observer?.processIdentifier ?? -1),
              let url = URL(string: "http://127.0.0.1:\(port)/monitor") else {
            failService("The observer returned an invalid startup response. Reconnecting…")
            if observer?.isRunning == true { observer?.terminate() }
            return
        }
        startupTimer?.invalidate()
        startupTimer = nil
        origin = url
        popoverDashboard.setControlCapability(controlCapability, origin: url)
        windowDashboard?.setControlCapability(controlCapability, origin: url)
        startupBytes.removeAll()
        // Reset exponential backoff only after the observer stays up, so a
        // process that repeatedly starts and crashes cannot retry every second.
        stableTimer?.invalidate()
        stableTimer = Timer.scheduledTimer(withTimeInterval: 60, repeats: false) { [weak self] _ in
            self?.restartDelay = 1
            self?.stableTimer = nil
        }
        popoverDashboard.loadDashboard(url)
        windowDashboard?.loadDashboard(url)
        pollSnapshot()
        pollingTimer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.pollSnapshot() }
        if let timer = pollingTimer { RunLoop.main.add(timer, forMode: .common) }
    }

    private func pollSnapshot() {
        guard !requestInFlight, !terminating, let base = origin,
              let process = observer, serviceError == nil else { return }
        let generation = observerGeneration
        requestInFlight = true
        let url = URL(string: "/api/snapshot", relativeTo: base)!.absoluteURL
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 1)
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        session.dataTask(with: request) { [weak self] data, response, error in
            DispatchQueue.main.async {
                guard let self = self, !self.terminating, self.observerGeneration == generation,
                      self.observer === process, self.origin == base else { return }
                self.requestInFlight = false
                guard error == nil, (response as? HTTPURLResponse)?.statusCode == 200,
                      let data = data, data.count < 2_000_000,
                      let snapshot = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                    self.observerHealthy = false
                    self.showUnknownBadge("Observer data unavailable; fleet coverage is unknown")
                    // A missing route is not evidence that the observer process died.
                    if (response as? HTTPURLResponse)?.statusCode == 404 { return }
                    self.pollFailures += 1
                    if self.pollFailures == 5, self.observer?.isRunning == true {
                        self.observer?.terminate()
                    }
                    return
                }
                self.pollFailures = 0
                self.observerHealthy = true
                self.updateBadge(snapshot)
                self.popoverDashboard?.retryIfNeeded(base)
                self.windowDashboard?.retryIfNeeded(base)
            }
        }.resume()
    }

    private func updateBadge(_ snapshot: [String: Any]) {
        guard let fleet = snapshot["fleetState"] as? [String: Any],
              let schema = fleet["schemaVersion"] as? NSNumber, CFGetTypeID(schema) != CFBooleanGetTypeID(),
              schema.doubleValue == 1,
              let facts = fleet["facts"] as? [[String: Any]], !facts.isEmpty else {
            showUnknownBadge("Fleet coverage unknown; fleet evidence unavailable")
            return
        }
        let now = Date().timeIntervalSince1970
        let fractionalDate = ISO8601DateFormatter()
        fractionalDate.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let wholeDate = ISO8601DateFormatter()
        func date(_ value: Any?) -> Double? {
            guard let stamp = value as? String,
                  let parsed = fractionalDate.date(from: stamp) ?? wholeDate.date(from: stamp) else { return nil }
            return parsed.timeIntervalSince1970
        }
        var lanes = 0
        var answering = 0
        var incomplete = false
        var lines: [String] = []
        var registryNote = ""
        if let registry = fleet["registry"] as? [String: Any] {
            let observed = date(registry["observedAt"])
            let expiry = date(registry["expiresAt"])
            let current = observed != nil && expiry != nil && expiry! >= observed!
                && now >= observed! - 2 && now <= expiry!
            if registry["completeness"] as? String != "complete"
                || registry["reason"] as? String != "registry_configured" || !current {
                incomplete = true
                registryNote = registry["reason"] as? String == "registry_invalid"
                    ? "Partial coverage; registry invalid; " : "Partial coverage; registry unknown; "
            }
        }
        var identities = Set<String>()
        for fact in facts {
            guard let id = fact["id"] as? String, !id.isEmpty, !identities.contains(id),
                  let scope = fact["scope"] as? String, ["machine", "lane"].contains(scope) else {
                showUnknownBadge("Fleet coverage unknown; invalid fact identity")
                return
            }
            identities.insert(id)
            let label = fact["label"] as? String ?? id
            let original = fact["state"] as? String ?? "unknown"
            let observed = date(fact["observedAt"])
            let expiry = date(fact["expiresAt"])
            let age = observed.map { now - $0 }
            let current = observed != nil && expiry != nil && expiry! >= observed!
                && age!.isFinite && age! >= -2 && now <= expiry!
            let state: String
            if let age = age, age >= -2, let observed = observed, let expiry = expiry,
               expiry >= observed, now > expiry {
                state = "stale"
            } else if current && ["endpoint answering", "endpoint unavailable", "reported", "stale"].contains(original) {
                state = original
            } else {
                state = "unknown"
            }
            if scope == "lane" {
                lanes += 1
                if state == "endpoint answering" { answering += 1 }
                if state == "unknown" || state == "stale" { incomplete = true }
            }
            let ageText = state == "stale" ? " (\(Int(max(0, age ?? 0))) s old)" : ""
            let model = (fact["evidence"] as? [String: Any])?["modelId"] as? String
            let modelText = scope == "lane" && model != nil ? "; reported model: \(model!)" : ""
            lines.append("\(label) (\(id)): \(state)\(ageText)\(modelText)")
        }
        let countUnknown = answering == 0 && incomplete
        let summary = lanes == 0 ? "Lane coverage unknown" : countUnknown
            ? "Answering count unknown; \(lanes) lanes configured" : "\(answering) of \(lanes) lanes answering"
        let sample = snapshot["sampledAt"] as? Double
        let memory = Self.memoryBadge(snapshot, elapsed: sample.map { max(0, now - $0) } ?? .infinity)
        applyMemoryTint(memory?.level)
        statusItem.button?.title = " " + (lanes > 0 ? (countUnknown ? "?/\(lanes)" : "\(answering)/\(lanes)") : "?")
            + (memory?.level == "critical" ? " !" : "")
        let detail = registryNote + summary + "; host health and fleet activity unknown\n" + lines.joined(separator: "\n")
        statusItem.button?.toolTip = "Inference Monitor · " + detail
        statusItem.button?.setAccessibilityValue(detail + (memory.map { ". Memory \($0.level)" } ?? ""))
    }

    private func showUnknownBadge(_ detail: String) {
        applyMemoryTint(nil)
        statusItem?.button?.title = " ?"
        statusItem?.button?.toolTip = "Inference Monitor · \(detail)"
        statusItem?.button?.setAccessibilityValue("Fleet coverage unknown")
    }

    /// Amber when memory is tight, red when critical; the normal menu bar colour otherwise.
    private func applyMemoryTint(_ level: String?) {
        statusItem?.button?.contentTintColor = level == "critical" ? .systemRed
            : level == "tight" ? .systemOrange : nil
    }

    /// Closed reader for snapshot["memory"] (written by mem_guard.py): only the known levels, only while the
    /// sample is fresh, and bounded printable text for the tooltip.
    static func memoryBadge(_ snapshot: [String: Any], elapsed: Double) -> (level: String, summary: String)? {
        guard elapsed <= 10, let memory = snapshot["memory"] as? [String: Any],
              let level = memory["level"] as? String,
              ["ok", "watch", "tight", "critical"].contains(level) else { return nil }
        func clean(_ value: Any?) -> String? {
            guard let text = value as? String else { return nil }
            let printable = String(text.unicodeScalars.filter { $0.value >= 0x20 && $0.value != 0x7F }
                .map(Character.init)).trimmingCharacters(in: .whitespaces)
            return printable.isEmpty ? nil : String(printable.prefix(80))
        }
        var parts: [String] = []
        if let reasons = memory["reasons"] as? [Any], let reason = clean(reasons.first) { parts.append(reason) }
        if let consumers = memory["consumers"] as? [Any], let top = consumers.first as? [String: Any],
           let name = clean(top["label"]), let bytes = top["residentBytes"] as? Double,
           bytes.isFinite, bytes > 0, bytes < 1e15 {
            parts.append(String(format: "%@ about %.1f GB", name, bytes / 1_000_000_000))
        }
        return (level, parts.joined(separator: " · "))
    }

    private func failService(_ detail: String) {
        serviceError = detail
        startupTimer?.invalidate()
        pollingTimer?.invalidate()
        showUnknownBadge(detail)
        popoverDashboard?.showMessage("Observer unavailable", detail: detail, isError: true)
        windowDashboard?.showMessage("Observer unavailable", detail: detail, isError: true)
    }

    private func allowedOrigin(_ url: URL?) -> Bool {
        guard let url = url, let origin = origin else { return false }
        return url.scheme == "http" && url.host == "127.0.0.1" && url.port == origin.port
            && url.user == nil && url.password == nil
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        let documentation = Set(["https://nodejs.org/en/download", "https://docs.typesafe.ai/",
                                 "https://typesafe.ai/legal/privacy-policy",
                                 "https://github.com/louiscalata/nisi/tree/v0.3.3#command-line",
                                 "https://github.com/andududu/jeview"])
        if navigationAction.navigationType == .linkActivated,
           let url = navigationAction.request.url, documentation.contains(url.absoluteString) {
            NSWorkspace.shared.open(url)
            decisionHandler(.cancel)
            return
        }
        // Only the explicit documentation links above may leave this origin.
        // Subframes, file URLs and arbitrary loopback services remain blocked.
        decisionHandler(navigationAction.targetFrame?.isMainFrame == true && allowedOrigin(navigationAction.request.url) ? .allow : .cancel)
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationResponse: WKNavigationResponse,
                 decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        decisionHandler(navigationResponse.isForMainFrame && allowedOrigin(navigationResponse.response.url) ? .allow : .cancel)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard let navigation = navigation, let controller = controller(for: webView),
              controller.activeNavigation === navigation, controller.expectedOrigin == origin,
              allowedOrigin(webView.url), serviceError == nil else { return }
        controller.showDashboard()
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation _: WKNavigation!, withError error: Error) {
        navigationFailed(webView, error: error)
    }

    func webView(_ webView: WKWebView, didFail _: WKNavigation!, withError error: Error) {
        navigationFailed(webView, error: error)
    }

    private func navigationFailed(_ webView: WKWebView, error: Error) {
        let failure = error as NSError
        guard MonitorShellPolicy.recoversFromNavigationFailure(domain: failure.domain, code: failure.code) else { return }
        // The first load and every later navigation in the page recover the same way.
        recoverPage(webView)
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) { recoverPage(webView) }

    /// Replace a page that can no longer be shown with the waiting view, then reload the
    /// surface's landing page once the observer answers. The retry limit still applies.
    fileprivate func recoverPage(_ webView: WKWebView) {
        guard let origin = origin, let controller = controller(for: webView), controller.expectedOrigin == origin,
              serviceError == nil, !terminating, !controller.needsRetry else { return }
        controller.navigationFailed()
        controller.retryIfNeeded(origin)
    }

    private func controller(for webView: WKWebView) -> DashboardController? {
        if webView === popoverDashboard?.webView { return popoverDashboard }
        if webView === windowDashboard?.webView { return windowDashboard }
        return nil
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.name == "monitor", message.frameInfo.isMainFrame,
              let webView = message.webView, controller(for: webView) != nil, allowedOrigin(webView.url),
              let origin = origin else { return }
        let sender = message.frameInfo.securityOrigin
        guard sender.protocol == "http", sender.host == "127.0.0.1", sender.port == origin.port,
              let body = message.body as? [String: Any],
              let action = body["action"] as? String else { return }
        if action == "preferences" {
            // Reported by the document-start script only when a page's write changed its own pair.
            // A report that does not carry a different previous pair is not a new choice and is ignored.
            guard body.count == 5, let reported = MonitorPreferences.reported(
                theme: body["theme"], textSize: body["textSize"]),
                  MonitorPreferences.isChange(reported, previousTheme: body["previousTheme"],
                                              previousTextSize: body["previousTextSize"]),
                  reported != preferences else { return }
            preferences = reported
            defaults.set(reported.theme, forKey: Self.themeDefault)
            defaults.set(reported.textSize, forKey: Self.textSizeDefault)
            popoverDashboard?.setPreferences(reported)
            windowDashboard?.setPreferences(reported)
            return
        }
        guard body.count == 1 else { return }
        switch action {
        case "expand": openDashboardWindow(nil)
        case "quit": quitMonitor(nil)
        case "jev-configure":
            guard jevSetupProcess?.isRunning != true,
                  let executable = Bundle.main.executableURL?.deletingLastPathComponent().appendingPathComponent("JevKeychain") else { return }
            let setup = Process()
            setup.executableURL = executable
            setup.arguments = ["configure"]
            setup.environment = ["PATH": "/usr/bin:/bin"]
            setup.standardInput = FileHandle.nullDevice
            setup.standardOutput = FileHandle.nullDevice
            setup.standardError = FileHandle.nullDevice
            setup.terminationHandler = { [weak webView] _ in
                DispatchQueue.main.async {
                    webView?.evaluateJavaScript("window.dispatchEvent(new Event('focus'))", completionHandler: nil)
                }
            }
            do { try setup.run(); jevSetupProcess = setup } catch {
                let alert = NSAlert()
                alert.messageText = "Jev setup is unavailable"
                alert.informativeText = "The signed Keychain helper could not start. Reinstall this AGIW build."
                alert.runModal()
            }
        default: break
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        terminating = true
        instanceCoordinator?.stop()
        instanceCoordinator = nil
        startupTimer?.invalidate()
        pollingTimer?.invalidate()
        restartTimer?.invalidate()
        stableTimer?.invalidate()
        session.invalidateAndCancel()
        popoverDashboard?.invalidate()
        windowDashboard?.invalidate()
        stdoutPipe?.fileHandleForReading.readabilityHandler = nil
        stderrPipe?.fileHandleForReading.readabilityHandler = nil
        if let process = observer, process.isRunning {
            process.terminate()
            // Only our still-running Process is targeted. Never signal a discovered model/server PID.
            let deadline = Date().addingTimeInterval(1.5)
            while process.isRunning && Date() < deadline { Thread.sleep(forTimeInterval: 0.025) }
            if process.isRunning { kill(process.processIdentifier, SIGKILL) }
        }
        instanceLock = nil
    }
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
