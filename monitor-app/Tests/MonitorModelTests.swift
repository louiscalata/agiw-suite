import Foundation
import os

@main
@MainActor
struct MonitorModelTests {
    @MainActor private final class Child {
        var receiver: ObserverProcess.Receiver?
        var generation: UInt64 = 0

        func bind() {
            receiver?(generation, .stdout(Data("{\"port\":54321,".utf8)))
            receiver?(generation, .stdout(Data("\"pid\":4123}\n".utf8)))
        }
    }

    private final class Helper: Process, @unchecked Sendable {
        var stops = 0
        override var isRunning: Bool { true }
        override func terminate() { stops += 1 }
    }

    private actor Script {
        let data: Data
        let suite: Data
        var gets = [String]()

        init() throws {
            data = try fixture("snapshot.json")
            suite = try fixture("page-suite.json")
        }

        func reply(_ request: URLRequest, _ generation: UInt64) throws -> (URLResponse, Data, UInt64) {
            guard let url = request.url else { throw LinkError.origin }
            expect(request.httpMethod == "GET" && request.value(forHTTPHeaderField: "X-AGIW-Control") == nil,
                   "opening a surface only reads")
            gets.append(url.path)
            let status: Int
            let body: Data
            switch (url.path, generation) {
            case (Route.snapshot.rawValue, 1):
                status = 404
                body = Data("Not found".utf8)
            case (Route.snapshot.rawValue, 3):
                status = 200
                body = Data(#"{"schemaVersion":9}"#.utf8)
            case (Route.snapshot.rawValue, 5):
                status = 200
                body = data
            case (Route.suite.rawValue, 5):
                status = 200
                body = suite
            default: throw LinkError.invalidRequest
            }
            guard let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: "HTTP/1.0",
                    headerFields: ["Content-Type": status == 404 ? "text/plain" : "application/json"]) else {
                throw LinkError.malformed
            }
            return (response, body, generation)
        }
    }

    private static func until(_ condition: () -> Bool) async {
        for _ in 0..<10000 {
            if condition() { return }
            await Task.yield()
        }
        expect(false, "response not delivered")
    }

    private static let plan: @Sendable () throws -> LaunchPlan = {
        try LaunchPlan(choice: "python", resources: URL(fileURLWithPath: "/Resources"), ceiling: nil,
                       environment: [:], regular: { _ in true }, executableFile: { _ in true })
    }

    private static func inputFailure() async {
        let stopped = OSAllocatedUnfairLock(initialState: false)
        let model = MonitorModel(plan: plan, spawn: { _, _, _ in
            let handle = ObserverProcess.Handle(pid: 4123, capability: try Capability(), stop: {
                stopped.withLock { $0 = true }
            })
            throw ObserverProcess.InputFailure(child: handle)
        }, send: { _, _ in throw LinkError.invalidRequest }, wait: { _ in throw CancellationError() })
        model.start()
        await until { model.display.live.phase == .failed(LaunchError.pipe.rawValue) }
        model.quit()
        expect(stopped.withLock { $0 }, "quit drains a partially launched child")
    }

    private static func stalledObserver(quitDuringRestart: Bool) async {
        let child = Child()
        let clock = OSAllocatedUnfairLock(initialState: 0.0)
        let polls = OSAllocatedUnfairLock(initialState: 0)
        let stopping = OSAllocatedUnfairLock(initialState: false)
        let finish = DispatchSemaphore(value: 0)
        let model = MonitorModel(plan: plan, clock: { clock.withLock { $0 } }, spawn: { _, id, receive in
            child.receiver = receive
            child.generation = id
            return ObserverProcess.Handle(pid: 4123, capability: try Capability(), stop: {
                guard id == 1 else { return }
                stopping.withLock { $0 = true }
                expect(finish.wait(timeout: .now() + 5) == .success, "retirement blocked the main actor")
            })
        }, send: { request, id in
            let step = polls.withLock { value in
                value += 1
                return value
            }
            let status: Int
            let body: String
            var generation = id
            switch step {
            case 1: throw URLError(.timedOut)
            case 2: throw URLError(.cannotConnectToHost)
            case 3: (status, body, generation) = (404, "", id - 1)
            case 4: (status, body) = (200, "{}")
            case 5: (status, body) = (503, #"{"status":"starting"}"#)
            case 6: (status, body) = (200, "{")
            case 7: (status, body) = (500, "")
            default: throw LinkError.invalidRequest
            }
            guard let url = request.url, let response = HTTPURLResponse(url: url, statusCode: status,
                httpVersion: "HTTP/1.0", headerFields: ["Content-Type": "application/json"])
            else { throw LinkError.malformed }
            return (response, Data(body.utf8), generation)
        }, wait: { seconds in
            try Task.checkCancellation()
            clock.withLock { $0 += seconds }
            await Task.yield()
        })
        model.start()
        await until { model.display.live.phase == .binding }
        child.bind()
        await until { stopping.withLock { $0 } && model.display.live.phase == .launching }
        expect(child.generation == 1 && polls.withLock { $0 } == 7, "exactly five bad answers and no overlapping child")
        child.receiver?(1, .exited(1))
        finish.signal()
        if quitDuringRestart {
            model.quit()
            await Task.yield()
            expect(model.display.live.phase == .stopped && child.generation == 1, "quit cancels pending relaunch")
        } else {
            await until { model.display.live.phase == .binding }
            expect(child.generation == 3, "launch replacement after stop returns")
            model.quit()
        }
    }

    static func main() async throws {
        await inputFailure()
        await stalledObserver(quitDuringRestart: false)
        await stalledObserver(quitDuringRestart: true)
        let child = Child()
        let stops = OSAllocatedUnfairLock(initialState: 0)
        let script = try Script()
        let model = MonitorModel(plan: plan, now: { 1794484800 }, clock: { 1 }, spawn: { _, id, receive in
            child.receiver = receive
            child.generation = id
            return ObserverProcess.Handle(pid: 4123, capability: try Capability(), stop: { stops.withLock { $0 += 1 } })
        }, send: { try await script.reply($0, $1) }, wait: { _ in throw CancellationError() })
        for cause in ["Missing /api/snapshot", "Unsupported snapshot schema"] {
            model.start()
            await until { model.display.live.phase == .binding }
            child.bind()
            await until { model.display.live.badge.text == "failed" }
            expect(model.display.live.phase.detail.contains(cause), "specific permanent cause")
        }
        await until { stops.withLock { $0 } == 2 }
        model.start()
        await until { model.display.live.phase == .binding }
        child.receiver?(1, .exited(2))
        child.receiver?(3, .stdout(Data()))
        expect(model.display.live.phase == .binding, "stale pipe and termination callbacks dropped")
        child.bind()
        await until { model.display.live.phase == .observing }
        expect(model.display.live.badge.text == "3/4" && !model.ownerActionsOpen, "live badge and closed owner gate")
        model.show(.suite)
        await until {
            if case .value = model.pages.suite { return true }
            return false
        }
        model.togglePause()
        model.review(.nisiCheck)
        expect(model.controls.review == nil && model.controlNotice != nil, "no review while paused")
        model.show(nil)
        let helper = Helper()
        model.configurationHelper = helper
        model.quit()
        expect(helper.stops == 1 && model.configurationHelper == nil, "quit releases the owned helper")
        child.receiver?(child.generation, .exited(1))
        expect(model.display.live.phase == .stopped && stops.withLock { $0 } == 3, "owned process stopped exactly once")
        expect(await script.gets == Array(repeating: "/api/snapshot", count: 3) + ["/api/suite"], "one poll and only visible pages")
    }
}
