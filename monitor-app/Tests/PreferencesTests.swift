import Foundation

@main
struct PreferencesTests {
    @MainActor
    static func main() throws {
        var store: [String: Any] = [:]
        func load() -> Preferences {
            Preferences(read: { store[$0] }, save: { store[$0] = $1 })
        }
        let prefs = load()
        expect(prefs.theme == .system && prefs.textSize == .normal && store.isEmpty, "clean first launch")
        for theme in Theme.allCases {
            prefs.select(theme)
            for size in TextSize.allCases {
                prefs.select(size)
                let restored = load()
                expect(restored.theme == theme && restored.textSize == size, "restore offered pair")
            }
        }
        expect(TextSize.allCases.map(\.scale) == [1, 1.25, 1.5, 2], "type scale")
        store["preferenceTheme"] = "invalid"
        expect(load().theme == nil && load().textSize == .largest, "corrupt theme exposed")
        store["preferenceTextSize"] = 100
        expect(load().textSize == nil, "corrupt size exposed")
        try display()
        admission()
        try launch()
    }

    private static func display() throws {
        let sample = try Snapshot.decode(fixture("snapshot.json"))
        var display = Display()
        display.update(.observing, snapshot: sample, now: sample.sampledAt)
        expect(display.live.badge.text == "3/4", "current count")
        display.togglePause()
        display.update(.observing, snapshot: sample, now: sample.sampledAt + 20)
        expect(display.live.badge.text == "stale" && display.shown.badge.text == "3/4", "badge ages while paused")
        display.togglePause()
        expect(display.shown.badge.text == "stale", "resume")
        display.update(.degraded("timeout"), snapshot: sample, now: sample.sampledAt)
        expect(display.live.evidence == nil, "failed read cannot republish prior evidence")
        expect(display.live.badge.text == "unknown", "no live claim after transport failure")
    }

    private static func admission() {
        let own = Instance(bundle: "local.codemode.inference-monitor", executable: "InferenceMonitor", pid: 20, terminated: false)
        let peer = Instance(bundle: "com.louiscalata.agiw.inference-monitor.mas", executable: "AgiwInferenceMonitor", pid: 10, terminated: false)
        let helper = Instance(bundle: own.bundle, executable: "JevKeychain", pid: 1, terminated: false)
        expect(own.admitted(among: [own, helper]), "exclude helper")
        expect(!own.admitted(among: [peer]) && peer.admitted(among: [own]), "deterministic winner")
        let screens = [NSMakeRect(0, 0, 800, 600), NSMakeRect(800, 0, 1000, 700)]
        let size = NSMakeSize(640, 460)
        let frame = Placement.restoredFrame(saved: NSMakeRect(780, 180, 1200, 200), screens: screens, minimum: size)
        expect(frame?.origin.x == 800 && frame?.size.width == 1000 && frame?.size.height == 460, "clamp most overlap")
        expect(Placement.restoredFrame(saved: NSMakeRect(-900, 10, 10, 10), screens: screens, minimum: size) == nil, "detached")
    }

    private static func launch() throws {
        let resources = URL(fileURLWithPath: "/Resources", isDirectory: true)
        func plan(_ name: String?, regular: Bool = true, valid: Bool = true) throws -> LaunchPlan {
            try LaunchPlan(choice: name, resources: resources, ceiling: valid ? 700 : 0, parent: 42,
                           environment: ["PYTHONPATH": "bad", "AGIW_GPU_WORKING_SET_BYTES": "0"],
                           regular: { _ in regular }, executableFile: { _ in true },
                           manifest: { _ in valid ? "[project]\nname = \"agiw\"" : "[project]\nname = \"other\"" })
        }
        let python = try plan("python")
        expect(python.arguments == ["-I", "-B", "-u", "/Resources/server.py", "--port", "0", "--parent-pid", "42"], "isolated")
        expect(python.environment["PYTHONPATH"] == nil && python.environment["AGIW_GPU_WORKING_SET_BYTES"] == "700", "environment")
        expect(try plan("python", valid: false).environment["AGIW_GPU_WORKING_SET_BYTES"] == nil, "no zero ceiling")
        let rust = try plan("rust")
        expect(rust.executable.lastPathComponent == "agiw-monitor" && rust.arguments == ["--port", "0", "--parent-pid", "42"], "Rust only")
        expect((try? plan(nil)) == nil && (try? plan("other")) == nil, "no unstamped server")
        expect((try? plan("rust", regular: false)) == nil && (try? plan("rust", valid: false)) == nil, "invalid installation")
        expect((try? plan("python", regular: false)) == nil, "no Python fallback")
    }
}
