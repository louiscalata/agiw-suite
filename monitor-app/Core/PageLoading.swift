import Foundation

enum SectionID: String, CaseIterable, Identifiable {
    case overview = "Overview"
    case machines = "Machines"
    case models = "Models"
    case activity = "Activity"
    case suite = "Suite"
    case evaluation = "Evaluation"
    case diagnostics = "Diagnostics"
    case components = "Components"
    case setup = "Setup"

    var id: Self { self }

    var routes: [Route] {
        switch self {
        case .overview, .machines, .models, .activity: return []
        case .suite: return [.suite]
        case .evaluation: return [.tuning, .jobs]
        case .diagnostics: return [.readiness]
        case .components, .setup: return [.components, .jev]
        }
    }
}

enum Page<Value: Decodable & Sendable>: Sendable {
    case loading
    case value(Value)
    case failed(String)

    // server.py: def do_GET(self)
    static func decode(_ result: Result<Reply, LinkError>, route: Route) -> Self {
        switch result {
        case .failure(let error):
            return .failed("\(route.rawValue) · \(error.rawValue)")
        case .success(let reply):
            guard reply.status == 200 else { return .failed("\(route.rawValue) · HTTP \(reply.status)") }
            do { return .value(try JSONDecoder().decode(Value.self, from: reply.data)) }
            catch { return .failed("Invalid or unsupported \(route.rawValue) response.") }
        }
    }
}

struct Pages {
    private(set) var suite = Page<SuitePage>.loading
    private(set) var evaluation = Page<EvaluationPage>.loading
    private(set) var jobs = Page<JobsPage>.loading
    private(set) var components = Page<ComponentsPage>.loading
    private(set) var jev = Page<JevPage>.loading
    private(set) var readiness = Page<ReadinessPage>.loading

    mutating func apply(_ result: Result<Reply, LinkError>, to route: Route) {
        switch route {
        case .suite: suite = .decode(result, route: route)
        case .tuning: evaluation = .decode(result, route: route)
        case .jobs: jobs = .decode(result, route: route)
        case .components: components = .decode(result, route: route)
        case .jev: jev = .decode(result, route: route)
        case .readiness: readiness = .decode(result, route: route)
        case .snapshot, .model, .autoUnload, .repair, .headless, .nisiCheck, .jevCheck: break
        }
    }
}
