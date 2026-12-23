import os
import platform
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


@unittest.skipUnless(platform.system() == "Darwin" and shutil.which("xcrun"), "Requires macOS Swift toolchain")
class NativeNavigationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory(prefix="monitor-navigation-")
        cls.addClassCleanup(temp.cleanup)
        stage = Path(temp.name)
        source = Path(__file__).with_name("Monitor.swift").read_text()

        def between(begin, end):
            start = source.index(begin)
            return source[start : source.index(end, start)]

        policy = between("// BEGIN MONITOR SHELL POLICY", "// END MONITOR SHELL POLICY")
        methods = between(
            "    func webView(_ webView: WKWebView, didFinish ", "    func webViewWebContentProcessDidTerminate("
        )
        controller = between("private final class AppearanceView:", "    func setControlCapability(") + between(
            "    func navigationFailed()", "final class AppDelegate:"
        )
        recovery = between(
            "    func webView(_ webView: WKWebView, didFailProvisionalNavigation", "    func userContentController("
        )
        poll_retries = between("self.popoverDashboard?.retryIfNeeded(base)", "\n            }")
        reset_retries = between("popoverDashboard?.cancelRetry()", "serviceError = nil")
        startup_loads = between("popoverDashboard.loadDashboard(url)", "pollSnapshot()")
        driver = r"""
import Cocoa
import WebKit

POLICY
final class CallbackProbe: NSObject, WKNavigationDelegate {
    var activeNavigation: WKNavigation?
    let origin = "fixture"
    let expectedOrigin = "fixture"
    var serviceError: String?
    func controller(for webView: WKWebView) -> CallbackProbe? { self }
    func allowedOrigin(_ url: URL?) -> Bool { true }
    func showDashboard() { print("showDashboard") }
    func recoverPage(_ webView: WKWebView) { print("recoverPage") }
METHODS
}

let base = URL(string: "http://127.0.0.1:54321/")!
let callback = CommandLine.arguments[1]
final class AppDelegate: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
    var popoverDashboard: DashboardController!
    var windowDashboard: DashboardController?
    var origin: URL? = base
    var serviceError: String?
    var terminating = false
    var observerHealthy = true
    func healthyPoll() {
        guard let base = origin else { return }
        observerHealthy = true
        POLL_RETRIES
    }
    func restart(at url: URL) {
        RESET_RETRIES
        observerHealthy = false
        origin = url
        STARTUP_LOADS
    }
    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {}
    RECOVERY
}

CONTROLLER

typealias ProductionPolicy = MonitorShellPolicy
extension DashboardController {
    // Record the controller's animation requests independently of visibility.
    private final class NSProgressIndicator: AppKit.NSProgressIndicator {
        private(set) var isAnimating = false

        override func startAnimation(_ sender: Any?) {
            isAnimating = true
        }

        override func stopAnimation(_ sender: Any?) {
            isAnimating = false
        }
    }

    final class WKWebView: WebKit.WKWebView {
        var result: WKNavigation?

        override func load(_ request: URLRequest) -> WKNavigation? {
            print("load", request.url?.absoluteString ?? "nil")
            return result
        }
    }

    private enum MonitorShellPolicy {
        static func landingURL(_ surface: MonitorSurface, origin: URL) -> URL? {
            if callback == "nilURL" {
                print("nil landing URL")
                return nil
            }
            return ProductionPolicy.landingURL(surface, origin: origin)
        }
    }

    func report() {
        let timer = retryTimer.map { $0.isValid ? "scheduled" : "invalid" } ?? "no timer"
        let visibility = spinner.isHidden ? "hidden" : "visible"
        let animation = spinner.isAnimating ? "spinning" : "stopped"
        print(titleLabel.stringValue, visibility, animation, retryCount, timer)
    }

    func fireRetry() {
        retryTimer?.fire()
        report()
    }

    func checkPendingRetry(_ action: () -> Void) {
        let pending = retryTimer
        detailLabel.stringValue = "unchanged"
        action()
        print(detailLabel.stringValue, "same timer", pending?.isValid == true && pending === retryTimer)
    }

    func exercise(_ scenario: String, delegate: AppDelegate) {
        defer { cancelRetry() }
        let offline = NSError(domain: NSURLErrorDomain, code: NSURLErrorNotConnectedToInternet)
        if scenario == "termination" {
            webView.result = active
            loadDashboard(base)
            print("tracking navigation", activeNavigation === active)
            report()
            delegate.webViewWebContentProcessDidTerminate(webView)
            report()
            checkPendingRetry { delegate.webViewWebContentProcessDidTerminate(webView) }
            report()
            return
        }
        if scenario == "unhealthy" { delegate.observerHealthy = false }
        if scenario == "terminating" { delegate.terminating = true }
        if scenario == "serviceError" { delegate.serviceError = "stopped" }
        if scenario == "stale" { delegate.origin = URL(string: "http://127.0.0.1:54322/")! }
        activeNavigation = active
        loadDashboard(base)
        print("expected origin", expectedOrigin == base, "no navigation", activeNavigation == nil)
        report()
        if scenario == "duplicate" {
            checkPendingRetry {
                delegate.webView(webView, didFailProvisionalNavigation: nil, withError: offline)
                delegate.webView(webView, didFail: unrelated, withError: offline)
            }
        } else if scenario == "retry" {
            for _ in 0..<5 { fireRetry() }
            delegate.observerHealthy = false
            delegate.webView(webView, didFail: nil, withError: offline)
            delegate.webView(webView, didFailProvisionalNavigation: unrelated, withError: offline)
            report()
            retryIfNeeded(base)
            report()
        } else if scenario == "lastNil" {
            for _ in 0..<4 { fireRetry() }
            delegate.observerHealthy = false
            fireRetry()
            print(detailLabel.stringValue)
        } else if scenario == "healthyAgain" {
            for _ in 0..<4 { fireRetry() }
            webView.result = active
            fireRetry()
            delegate.observerHealthy = false
            delegate.webView(webView, didFail: active, withError: offline)
            report()
            print(detailLabel.stringValue)
            delegate.healthyPoll()
            report()
            print("needs retry", needsRetry)
            webView.result = nil
            delegate.restart(at: URL(string: "http://127.0.0.1:54322/monitor")!)
            report()
            delegate.healthyPoll()
            report()
        } else if scenario == "unhealthy" {
            delegate.observerHealthy = true
            retryIfNeeded(base)
            report()
            webView.result = active
            retryTimer?.fire()
            print("tracking retry", activeNavigation === active)
            report()
            delegate.webView(webView, didFail: active, withError: offline)
            report()
        } else if ["serviceError", "terminating", "stale"].contains(scenario) {
            print("needs retry", needsRetry)
            delegate.serviceError = nil
            delegate.terminating = false
            delegate.origin = base
            loadDashboard(base)
            report()
        }
    }
}

let owner = AppDelegate()
let preferences = MonitorPreferences(savedTheme: nil, savedTextSize: nil)
owner.popoverDashboard = DashboardController(owner: owner, surface: .compact, preferences: preferences)
let view = owner.popoverDashboard.webView
let active = WKNavigation()
let unrelated = WKNavigation()
if callback == "didFinish" {
    let probe = CallbackProbe()
    probe.webView(view, didFinish: nil)
    probe.activeNavigation = active
    probe.webView(view, didFinish: nil)
    probe.webView(view, didFinish: unrelated)
    print("matching navigation")
    probe.webView(view, didFinish: active)
} else if callback == "didFail" || callback == "didFailProvisionalNavigation" {
    let probe = CallbackProbe()
    let failures = [
        ("offline", NSError(domain: NSURLErrorDomain, code: NSURLErrorNotConnectedToInternet)),
        ("cancelled", NSError(domain: NSURLErrorDomain, code: NSURLErrorCancelled)),
        ("blocked", NSError(domain: "WebKitErrorDomain", code: 102))
    ]
    let navigations: [(String, WKNavigation?)] = [("nil", nil), ("active", active), ("unrelated", unrelated)]
    for current in [nil, active] {
        print(current == nil ? "unset" : "set")
        for (label, navigation) in navigations {
            print(label)
            for (name, error) in failures {
                probe.activeNavigation = current
                print(name)
                if callback == "didFail" {
                    probe.webView(view, didFail: navigation, withError: error)
                } else {
                    probe.webView(view, didFailProvisionalNavigation: navigation, withError: error)
                }
            }
        }
    }
} else if callback == "nilURL" {
    let window = DashboardController(owner: owner, surface: .window, preferences: preferences)
    owner.windowDashboard = window
    window.exercise(callback, delegate: owner)
} else {
    owner.popoverDashboard.exercise(callback, delegate: owner)
}
"""
        swift = stage / "main.swift"
        swift.write_text(
            driver.replace("POLICY", policy)
            .replace("METHODS", methods)
            .replace("CONTROLLER", controller)
            .replace("RECOVERY", recovery)
            .replace("POLL_RETRIES", poll_retries)
            .replace("RESET_RETRIES", reset_retries)
            .replace("STARTUP_LOADS", startup_loads)
        )
        cls.binary = stage / "navigation"
        subprocess.run(
            ["xcrun", "swiftc", "-framework", "WebKit", str(swift), "-o", str(cls.binary)],
            env=dict(os.environ, CLANG_MODULE_CACHE_PATH=str(stage / "modules")),
            check=True,
            timeout=120,
        )

    def events(self, callback):
        result = subprocess.run([self.binary, callback], capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.splitlines()

    def check_failures(self, callback):
        expected = ["offline", "recoverPage", "cancelled", "blocked"]
        cases = ["nil", *expected, "active", *expected, "unrelated", *expected]
        self.assertEqual(self.events(callback), ["unset", *cases, "set", *cases])

    def test_committed_failure(self):
        self.check_failures("didFail")

    def test_provisional_failure(self):
        self.check_failures("didFailProvisionalNavigation")

    def test_only_a_matching_navigation_can_finish(self):
        self.assertEqual(self.events("didFinish"), ["matching navigation", "showDashboard"])

    compact_load = "load http://127.0.0.1:54321/monitor"

    def check_nil_load(self, scenario, *events):
        self.assertEqual(self.events(scenario), [self.compact_load, "expected origin true no navigation true", *events])

    def test_nil_landing_url_recovers_window_without_loading_web_view(self):
        self.assertEqual(
            self.events("nilURL"),
            [
                "nil landing URL",
                "expected origin true no navigation true",
                "Dashboard unavailable visible spinning 1 scheduled",
            ],
        )

    def test_nil_load_and_failure_callbacks_recover_once(self):
        self.check_nil_load(
            "duplicate", "Dashboard unavailable visible spinning 1 scheduled", "unchanged same timer true"
        )

    terminal = "Dashboard unavailable hidden stopped 5 no timer"
    terminal_detail = (
        "The local dashboard could not load after several attempts. Quit and reopen Inference Monitor to retry."
    )

    def check_five_retries(self, scenario, *events):
        retries = []
        for n in range(1, 6):
            retries.extend((f"Dashboard unavailable visible spinning {n} scheduled", self.compact_load))
        self.check_nil_load(scenario, *retries, *events)

    def test_nil_load_retries_five_times_then_stops(self):
        self.check_five_retries("retry", self.terminal, self.terminal, self.terminal)

    def test_last_nil_load_shows_terminal_error_immediately_while_unhealthy(self):
        self.check_five_retries("lastNil", self.terminal, self.terminal_detail)

    def test_last_failure_stays_terminal_on_healthy_poll_until_observer_restart(self):
        self.check_five_retries(
            "healthyAgain",
            "Connecting to the dashboard visible spinning 5 no timer",
            self.terminal,
            self.terminal_detail,
            self.terminal,
            "needs retry true",
            "load http://127.0.0.1:54322/monitor",
            "Dashboard unavailable visible spinning 0 no timer",
            "Dashboard unavailable visible spinning 1 scheduled",
        )

    def test_nil_load_waits_for_health_then_tracks_the_next_attempt(self):
        self.check_nil_load(
            "unhealthy",
            "Dashboard unavailable visible spinning 0 no timer",
            "Dashboard unavailable visible spinning 1 scheduled",
            self.compact_load,
            "tracking retry true",
            "Connecting to the dashboard visible spinning 1 no timer",
            "Dashboard unavailable visible spinning 2 scheduled",
        )

    def test_nil_load_respects_recovery_guards(self):
        for guard in ("serviceError", "terminating", "stale"):
            with self.subTest(guard=guard):
                self.check_nil_load(
                    guard,
                    "Connecting to the dashboard visible spinning 0 no timer",
                    "needs retry false",
                    self.compact_load,
                    "Dashboard unavailable visible spinning 1 scheduled",
                )

    def test_process_termination_starts_one_retry_and_preserves_a_pending_retry(self):
        self.assertEqual(
            self.events("termination"),
            [
                self.compact_load,
                "tracking navigation true",
                "Connecting to the dashboard visible spinning 0 no timer",
                "Dashboard unavailable visible spinning 1 scheduled",
                "unchanged same timer true",
                "Dashboard unavailable visible spinning 1 scheduled",
            ],
        )
