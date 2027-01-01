import Foundation
import Combine

enum Theme: String, CaseIterable { case system, light, dark }
enum TextSize: String, CaseIterable {
    case normal = "100", large = "125", larger = "150", largest = "200"

    var scale: CGFloat {
        switch self {
        case .normal: return 1
        case .large: return 1.25
        case .larger: return 1.5
        case .largest: return 2
        }
    }
}

@MainActor
final class Preferences: ObservableObject {
    @Published private(set) var theme: Theme?
    @Published private(set) var textSize: TextSize?
    private let save: (String, String) -> Void
    static let themeKey = "preferenceTheme"
    static let sizeKey = "preferenceTextSize"

    // Monitor.swift: init(savedTheme: Any?, savedTextSize: Any?)
    init(read: (String) -> Any?, save: @escaping (String, String) -> Void) {
        let theme = read(Self.themeKey)
        let size = read(Self.sizeKey)
        self.theme = theme == nil ? .system : (theme as? String).flatMap(Theme.init(rawValue:))
        self.textSize = size == nil ? .normal : (size as? String).flatMap(TextSize.init(rawValue:))
        self.save = save
    }

    func select(_ theme: Theme) {
        self.theme = theme
        save(Self.themeKey, theme.rawValue)
    }

    func select(_ size: TextSize) {
        textSize = size
        save(Self.sizeKey, size.rawValue)
    }
}

struct Instance: Equatable {
    let bundle: String?
    let executable: String?
    let pid: Int32
    let terminated: Bool

    private var main: Bool {
        guard !terminated, pid > 0 else { return false }
        switch bundle {
        case "local.codemode.inference-monitor": return executable == "InferenceMonitor"
        case "com.louiscalata.agiw.inference-monitor.mas": return executable == "AgiwInferenceMonitor"
        default: return false
        }
    }

    // Monitor.swift: static func shouldExit(current: MonitorInstanceCandidate, others: [MonitorInstanceCandidate], phase: MonitorInstancePhase)
    func admitted(among running: [Instance]) -> Bool {
        main && !running.contains { $0.main && $0.bundle != bundle && $0.pid < pid }
    }
}

enum Placement {
    // Monitor.swift: static func restoredFrame(saved: CGRect?, screens: [CGRect], minimum: CGSize)
    static func restoredFrame(saved: CGRect?, screens: [CGRect], minimum: CGSize) -> CGRect? {
        func usable(_ rect: CGRect) -> Bool {
            [rect.origin.x, rect.origin.y, NSMaxX(rect), NSMaxY(rect)].allSatisfy(\.isFinite)
                && rect.size.width >= 1 && rect.size.height >= 1
        }
        guard let saved, usable(saved) else { return nil }
        var best: CGRect?
        var area: CGFloat = 0
        for screen in screens where usable(screen) {
            let overlap = NSIntersectionRect(screen, saved)
            let extent = overlap.size.width * overlap.size.height
            if extent > area {
                best = screen
                area = extent
            }
        }
        guard let screen = best else { return nil }
        let width = min(max(saved.size.width, minimum.width), screen.size.width)
        let height = min(max(saved.size.height, minimum.height), screen.size.height)
        let x = min(max(NSMinX(saved), NSMinX(screen)), NSMaxX(screen) - width)
        let y = min(max(NSMinY(saved), NSMinY(screen)), NSMaxY(screen) - height)
        return NSMakeRect(x, y, width, height)
    }
}
