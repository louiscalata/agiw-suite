import Foundation

@main
struct SupervisorTests {
    private final class Clock { var now: Double = 0 }
    private static let startup = Data("{\"port\":54321,\"pid\":4123}\n".utf8)
    private static let starting = Reply(status: 503, data: Data(
        #"{"status":"starting","collectorDiagnostics":[{"stage":"collect_snapshot","code":"timeout","failedAt":1000}]}"#.utf8))

    static func main() throws {
        try lines()
        lifecycle()
        retries()
        stable()
    }

    private static func lines() throws {
        var parser = StartupLine(pid: 4123)
        expect(try parser.receive(startup.prefix(4)) == nil, "split line pending")
        expect(try parser.receive(startup.dropFirst(4)) == 54321, "complete split line")
        func reject(_ text: String, _ reason: StartupError) {
            var parser = StartupLine(pid: 4123)
            do {
                _ = try parser.receive(Data(text.utf8))
                expect(false, "invalid line accepted")
            } catch {
                expect(error as? StartupError == reason, "specific failure \(reason)")
            }
        }
        reject("", .eof)
        reject(String(repeating: " ", count: 4097), .tooLong)
        reject("{\"pid\":100,\"port\":42}\n", .wrongPID)
        for port in ["0", "65536", "-1", "1235"] {
            reject("{\"port\":\(port),\"pid\":4123}\n", .badPort)
        }
        for port in ["true", "1.2", "1e3", "null", "\"42\""] {
            reject("{\"port\":\(port),\"pid\":4123}\n", .malformed)
        }
        reject("{\"port\":3,\"pid\":4123,\"pid\":4123}\n", .malformed)
    }

    private static func quitFrom(_ value: Supervisor) {
        var state = value
        let old = value.generation
        expect(state.quit() == .retire && state.phase == .stopped, "quit from \(value.phase)")
        state.launched(old, pid: 4123)
        expect(state.stdout(old, startup) == .none, "stdout after quit")
        expect(state.lost(old, "late") == .none, "exit after quit")
        expect(state.tick(old) == .none, "timer after quit")
        state.accepted(old, current: true)
        expect(state.rejected(old, reply: starting, reason: "late") == .none && state.phase == .stopped, "response after quit")
    }

    private static func connect(_ state: inout Supervisor) {
        let id = state.generation
        state.launched(id, pid: 4123)
        quitFrom(state)
        expect(state.stdout(id, startup) == .connect(54321), "connection")
        quitFrom(state)
        expect(state.tick(id) == .poll && state.tick(id) == .none, "exactly one immediate request")
    }

    private static func lifecycle() {
        let clock = Clock()
        var state = Supervisor { clock.now }
        quitFrom(state)
        expect(state.start() == .launch, "initial launch")
        quitFrom(state)
        let id = state.generation
        connect(&state)
        for _ in 0..<100 {
            expect(state.rejected(id, reply: starting, reason: "503") == .none, "starting should not retire")
            expect(state.phase == .starting("collect_snapshot"), "stage surfaced")
            clock.now += 1
            expect(state.tick(id) == .poll, "keep polling same child")
        }
        let minimal = Reply(status: 503, data: Data(#"{"status":"starting"}"#.utf8))
        _ = state.rejected(id, reply: minimal, reason: "503")
        expect(state.phase == .starting(nil), "starting without diagnostics")
        clock.now += 1
        _ = state.tick(id)
        _ = state.rejected(id, reply: nil, reason: "timeout")
        expect(state.phase == .degraded("timeout"), "timeout degrades")
        quitFrom(state)
        clock.now += 1
        _ = state.tick(id)
        state.accepted(id, current: true)
        expect(state.phase == .observing, "recover")
        quitFrom(state)
        clock.now += 1
        _ = state.tick(id)
        expect(state.rejected(id, reply: Reply(status: 404, data: Data()), reason: "404") == .retire, "404 permanent")
        clock.now += 120
        expect(state.tick(state.generation) == .none, "no automatic restart after 404")
        if case .failed = state.phase {} else { expect(false, "404 failed phase") }
        quitFrom(state)
        _ = state.start()
        connect(&state)
        expect(state.stdout(id, startup) == .none, "old startup ignored")
        state.accepted(id, current: true)
        expect(state.phase == .starting(nil), "old poll ignored")
        _ = state.fail(state.generation, "Unsupported snapshot schema.")
        clock.now += 120
        expect(state.tick(state.generation) == .none, "unsupported schema permanent")
    }

    private static func retries() {
        let clock = Clock()
        var state = Supervisor { clock.now }
        _ = state.start()
        for delay in [1, 2, 4] {
            let old = state.generation
            connect(&state)
            expect(state.lost(old, "exit 7") == .retire && state.phase == .retrying("exit 7", delay), "retry delay")
            quitFrom(state)
            clock.now += Double(delay) - 0.25
            expect(state.tick(state.generation) == .none, "no early restart")
            clock.now += 0.25
            expect(state.tick(state.generation) == .launch, "scheduled restart")
            state.launched(state.generation, pid: 4123)
            expect(state.stdout(old, startup) == .none && state.phase == .binding, "old pipe cannot bind")
            expect(state.lost(old, "late") == .none, "old exit ignored")
        }
        _ = state.lost(state.generation, "exit 8")
        expect(state.phase == .failed("exit 8"), "final cause")
        expect(state.start() == .launch, "explicit retry")
        state.launched(state.generation, pid: 4123)
        clock.now += 10
        var late = state
        expect(late.stdout(late.generation, startup) == .retire, "deadline enforced before next timer tick")
        expect(state.tick(state.generation) == .retire && state.phase == .retrying("No startup line within 10 seconds.", 1),
               "startup timeout and retry budget")
    }

    private static func stable() {
        let clock = Clock()
        var state = Supervisor { clock.now }
        _ = state.start()
        _ = state.lost(state.generation, "exit")
        clock.now = 1
        _ = state.tick(state.generation)
        connect(&state)
        let id = state.generation
        for second in 0...60 {
            if second > 0 { clock.now += 1; _ = state.tick(id) }
            state.accepted(id, current: true)
            var copy = state
            _ = copy.lost(id, "exit")
            expect(copy.phase == .retrying("exit", second < 60 ? 2 : 1), "60 consecutive seconds to reset")
        }
    }
}
