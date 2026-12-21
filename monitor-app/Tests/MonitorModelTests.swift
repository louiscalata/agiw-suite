import Foundation

@main
@MainActor
struct MonitorModelTests {
    @MainActor private final class Child {
        var receiver: ObserverProcess.Receiver?
        var generation: UInt64 = 0
        var stops = 0

        func bind() {
            receiver?(generation, .stdout(Data("{\"port\":54321,".utf8)))
            receiver?(generation, .stdout(Data("\"pid\":4123}\n".utf8)))
        }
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

    static func main() async throws {
        let child = Child()
        let script = try Script()
        let model = MonitorModel(plan: {
            try LaunchPlan(choice: "python", resources: URL(fileURLWithPath: "/Resources"), ceiling: nil,
                           environment: [:], regular: { _ in true }, executableFile: { _ in true })
        }, now: { 1794484800 }, clock: { 1 }, spawn: { _, id, receive in
            child.receiver = receive
            child.generation = id
            return ObserverProcess.Handle(pid: 4123, capability: try Capability(), stop: { child.stops += 1 })
        }, send: { try await script.reply($0, $1) }, wait: { _ in throw CancellationError() })
        for cause in ["Missing /api/snapshot", "Unsupported snapshot schema"] {
            model.start()
            expect(model.display.live.phase == .binding, "binding")
            child.bind()
            await until { model.display.live.badge.text == "failed" }
            expect(model.display.live.phase.detail.contains(cause), "specific permanent cause")
        }
        expect(child.stops == 2, "retired both incompatible children")
        model.start()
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
        model.quit()
        child.receiver?(child.generation, .exited(1))
        expect(model.display.live.phase == .stopped && child.stops == 3, "owned process stopped exactly once")
        expect(await script.gets == Array(repeating: "/api/snapshot", count: 3) + ["/api/suite"], "one poll and only visible pages")
    }
}
