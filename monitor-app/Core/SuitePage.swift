import Foundation

struct SuitePage: Decodable, Sendable {
    struct Pipeline: Decodable, Sendable {
        let order: [[String]]
        let tierLabels: [String]
        let routes: [RouteRecord]
        var latestRoute: RouteRecord? { routes.first }

        private enum CodingKeys: String, CodingKey {
            case order, routes
            case tierLabels = "tier_labels"
        }
    }

    struct RouteRecord: Decodable, Sendable {
        let at: String
        let task: String
        let lane: String
        let tier: Int
        let outcome: String?
        let escalatedFrom: String?

        private enum CodingKeys: String, CodingKey {
            case at, task, lane, tier, outcome
            case escalatedFrom = "escalated_from"
        }
    }

    struct Lane: Decodable, Sendable, Identifiable {
        let id: String
        let tier: Int
        let label: String
        let state: String
        let reason: String?
        let model: String?
        let observedAt: String?
        let ageSeconds: TimeInterval?
        let metrics: Metrics?
        let rateLimit: RateLimit?
        let usage: Usage?
        let recent: [Call]

        private enum CodingKeys: String, CodingKey {
            case id, tier, label, state, reason, model, metrics, usage, recent
            case observedAt = "observed_at"
            case ageSeconds = "age_s"
            case rateLimit = "rate_limit"
        }
    }

    struct Metrics: Decodable, Sendable {
        let tokensPerSecond: Double?
        let slotsBusy: Double?
        let slotsTotal: Double?
        let queue: Double?
        let requests: Double?
        let errors: Double?
        let p95LatencySeconds: TimeInterval?

        private enum CodingKeys: String, CodingKey {
            case tokensPerSecond = "tok_s"
            case slotsBusy = "slots_busy"
            case slotsTotal = "slots_total"
            case queue, requests, errors
            case p95LatencySeconds = "p95_latency_s"
        }
    }

    struct RateLimit: Decodable, Sendable {
        let limited: Bool?
        let observedAt: String?
        let retryAfterSeconds: TimeInterval?
        let resetsAt: String?
        let usedPercent: Double?

        private enum CodingKeys: String, CodingKey {
            case limited
            case observedAt = "observed_at"
            case retryAfterSeconds = "retry_after_s"
            case resetsAt = "resets_at"
            case usedPercent = "used_percent"
        }
    }

    struct Usage: Decodable, Sendable {
        let runsStarted24h: Int?
        let calls24h: Int?
        let usedPercent: Double?

        private enum CodingKeys: String, CodingKey {
            case runsStarted24h = "runs_started_24h"
            case calls24h = "calls_24h"
            case usedPercent = "used_percent"
        }
    }

    struct Call: Decodable, Sendable {
        let at: String?
        let task: String?
        let outcome: String?
        let durationSeconds: TimeInterval?

        private enum CodingKeys: String, CodingKey {
            case at, task, outcome
            case durationSeconds = "duration_s"
        }
    }

    struct CollectorError: Decodable, Sendable {
        let lane: String
        let error: String
    }

    let generatedAt: TimeInterval
    let lanes: [Lane]
    let pipeline: Pipeline
    let errors: [CollectorError]

    private enum CodingKeys: String, CodingKey {
        case schema, lanes, pipeline, errors
        case generatedAt = "generated_at"
    }

    // suite_monitor.py: def collect_suite(now=None, config=None)
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        guard try fields.decode(String.self, forKey: .schema) == "agiw-suite-monitor/1" else {
            throw DecodingError.dataCorruptedError(forKey: .schema, in: fields,
                                                   debugDescription: "Unsupported Suite schema.")
        }
        let stamp = try fields.decode(String.self, forKey: .generatedAt)
        guard let generated = Freshness.timestamp(stamp) else {
            throw DecodingError.dataCorruptedError(forKey: .generatedAt, in: fields,
                                                   debugDescription: "Invalid Suite timestamp.")
        }
        generatedAt = generated
        lanes = try fields.decode([Lane].self, forKey: .lanes)
        guard lanes.allSatisfy({ !$0.id.isEmpty }), Set(lanes.map(\.id)).count == lanes.count else {
            throw DecodingError.dataCorruptedError(forKey: .lanes, in: fields,
                                                   debugDescription: "Invalid Suite lane identities.")
        }
        pipeline = try fields.decode(Pipeline.self, forKey: .pipeline)
        errors = try fields.decode([CollectorError].self, forKey: .errors)
    }

    // web/suite.mjs: function renderModel(json, now = Date.now(), staleAfter = 15, feedStale = false)
    func isCurrent(at now: TimeInterval) -> Bool {
        guard let age = Freshness.age(generatedAt, at: now) else { return false }
        return age <= 15
    }
}
