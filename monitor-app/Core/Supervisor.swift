import Foundation

enum StartupError: String, Error {
    case tooLong = "Observer startup exceeded 4,096 bytes."
    case malformed = "Malformed observer startup line."
    case wrongPID = "The observer reported a different process ID."
    case badPort = "The observer reported an invalid port."
    case eof = "Observer output closed before startup completed."
}

struct StartupLine {
    private var bytes = Data()
    let pid: Int32

    init(pid: Int32) { self.pid = pid }

    // server.py: def main()
    mutating func receive(_ chunk: Data) throws -> UInt16? {
        guard !chunk.isEmpty else { throw StartupError.eof }
        let part = chunk.prefix(4097).prefix { $0 != 10 }
        guard part.count <= 4096 - bytes.count else { throw StartupError.tooLong }
        bytes.append(part)
        guard part.count != chunk.count else { return nil }
        guard let text = String(data: bytes, encoding: .utf8),
              text.range(of: #"^\s*\{\s*"(pid|port)"\s*:\s*-?[0-9]+\s*,\s*"(pid|port)"\s*:\s*-?[0-9]+\s*\}\s*$"#,
                         options: .regularExpression) != nil,
              let object = try? JSONDecoder().decode([String: Int64].self, from: bytes),
              let reported = object["pid"], let value = object["port"] else { throw StartupError.malformed }
        guard reported == pid, pid > 0 else { throw StartupError.wrongPID }
        guard let port = UInt16(exactly: value), port > 0, port != 1235 else { throw StartupError.badPort }
        return port
    }
}

enum Phase: Equatable, Sendable {
    case stopped, launching, binding, starting(String?), observing, degraded(String), retrying(String, Int), failed(String)

    var detail: String {
        switch self {
        case .stopped: return "Observer stopped."
        case .launching: return "Starting the local observer."
        case .binding: return "Waiting for the observer address."
        case .starting(let stage):
            if let stage { return "Waiting for the first sample from \(stage)." }
            return "Waiting for the first sample."
        case .observing: return "Observer answering."
        case .degraded(let reason), .failed(let reason): return reason
        case .retrying(let reason, let seconds): return "\(reason) Retrying after \(seconds) s."
        }
    }

    var polling: Bool {
        switch self {
        case .starting, .observing, .degraded: return true
        default: return false
        }
    }
}

struct Supervisor {
    enum Command: Equatable { case launch, connect(UInt16), poll, retire, none }
    private static let failureLimit = 5
    private static let restartDelays = [1, 2, 4]
    private(set) var phase = Phase.stopped
    private(set) var generation: UInt64 = 0
    private var parser: StartupLine?
    private var deadline: TimeInterval = 0
    private var retries = 0
    private var failedAnswers = 0
    private var stableSince: TimeInterval?
    private var lastValid: TimeInterval?
    private var polling = false
    private let clock: () -> TimeInterval

    init(clock: @escaping () -> TimeInterval) { self.clock = clock }

    mutating func start() -> Command {
        switch phase {
        case .stopped, .failed: retries = 0
        default: return .none
        }
        return launch()
    }

    private mutating func launch() -> Command {
        generation += 1
        phase = .launching
        return .launch
    }

    mutating func launched(_ id: UInt64, pid: Int32) {
        guard id == generation, phase == .launching else { return }
        phase = .binding
        parser = StartupLine(pid: pid)
        deadline = clock() + 10
    }

    mutating func stdout(_ id: UInt64, _ chunk: Data) -> Command {
        guard id == generation, phase == .binding else { return .none }
        guard clock() < deadline else { return lost(id, "No startup line within 10 seconds.") }
        do {
            guard let port = try parser?.receive(chunk) else { return .none }
            parser = nil
            phase = .starting(nil)
            deadline = clock()
            return .connect(port)
        } catch let failure as StartupError {
            return lost(id, failure.rawValue)
        } catch {
            return lost(id, StartupError.malformed.rawValue)
        }
    }

    mutating func tick(_ id: UInt64) -> Command {
        let now = clock()
        guard id == generation, now >= deadline else { return .none }
        switch phase {
        case .retrying: return launch()
        case .binding: return lost(id, "No startup line within 10 seconds.")
        default:
            guard phase.polling, !polling else { return .none }
            polling = true
            deadline = now + 1
            return .poll
        }
    }

    mutating func discardPoll(_ id: UInt64) {
        guard id == generation else { return }
        polling = false
    }

    mutating func accepted(_ id: UInt64, current: Bool) {
        guard id == generation, polling else { return }
        polling = false
        failedAnswers = 0
        if case .starting = phase { stableSince = nil }
        phase = .observing
        let now = clock()
        if !current {
            stableSince = nil
            lastValid = nil
            return
        }
        if let lastValid, now - lastValid > 3 { stableSince = nil }
        lastValid = now
        if let stableSince {
            if now - stableSince >= 60 { retries = 0 }
        } else {
            stableSince = now
        }
    }

    // Monitor.swift: func pollSnapshot()
    // server.py: def do_GET(self)
    mutating func rejected(_ id: UInt64, reply: Reply?, reason: String) -> Command {
        guard id == generation, polling else { return .none }
        polling = false
        if let reply {
            if reply.status == 404 { return fail(id, "Missing /api/snapshot. Reinstall a matching observer.") }
            if reply.status == 503,
               let body = try? JSONSerialization.jsonObject(with: reply.data) as? [String: Any],
               body["status"] as? String == "starting" {
                let rows = body["collectorDiagnostics"] as? [[String: Any]]
                let stage = rows?.compactMap { $0["stage"] as? String }.last {
                    $0.range(of: #"^[a-z][a-z0-9_]{0,47}$"#, options: .regularExpression) != nil
                }
                phase = .starting(stage)
                return .none
            }
        }
        stableSince = nil
        failedAnswers += 1
        let count = failedAnswers == 1 ? "1 failed poll." : "\(failedAnswers) failed polls."
        let detail = "\(reason) \(count)"
        if failedAnswers >= Self.failureLimit { return lost(id, detail) }
        let next = retries < Self.restartDelays.count ? "Automatic restart" : "Retry available"
        phase = .degraded("\(detail) \(next) after \(Self.failureLimit).")
        return .none
    }

    mutating func lost(_ id: UInt64, _ reason: String) -> Command {
        guard id == generation, phase == .binding || phase.polling || phase == .launching else { return .none }
        guard retries < Self.restartDelays.count else { return fail(id, reason) }
        let delay = Self.restartDelays[retries]
        retries += 1
        deadline = clock() + Double(delay)
        return retire(.retrying(reason, delay))
    }

    mutating func fail(_ id: UInt64, _ reason: String) -> Command {
        guard id == generation, phase != .stopped else { return .none }
        return retire(.failed(reason))
    }

    mutating func quit() -> Command { retire(.stopped) }

    private mutating func retire(_ phase: Phase) -> Command {
        generation += 1
        parser = nil
        stableSince = nil
        lastValid = nil
        polling = false
        failedAnswers = 0
        self.phase = phase
        return .retire
    }
}
