import Foundation

struct EvaluationPage: Decodable, Sendable {
    struct Dataset: Decodable, Sendable {
        let status: String
        let pending: Bool
        let reason, asOf, ingestedAt: String?

        private enum CodingKeys: String, CodingKey {
            case status, pending, reason
            case asOf = "as_of"
            case ingestedAt = "ingested_at"
        }
    }

    struct Records: Decodable, Sendable {
        let rankings: Rankings
        let pending: [PendingRun]
        let recommendation, policy: Routing
        let runtimeActivation: Activation
        let crossClassNote: String
        let rejectedFastChecksNote: String?

        private enum CodingKeys: String, CodingKey {
            case rankings, pending, recommendation, policy
            case runtimeActivation = "runtime_activation"
            case crossClassNote = "cross_class_note"
            case rejectedFastChecksNote = "rejected_fast_checks_note"
        }
    }

    struct Rankings: Decodable, Sendable {
        let baselineProtocol, pipelineConfigured, publishedReference, unclassified: Group
        let fastCheck: FastCheck

        private enum CodingKeys: String, CodingKey {
            case baselineProtocol = "baseline_protocol"
            case pipelineConfigured = "pipeline_configured"
            case publishedReference = "published_reference"
            case unclassified
            case fastCheck = "fast_check"
        }
    }

    struct Group: Decodable, Sendable {
        let eci: [Score]
        let notes: [String]
    }

    struct Score: Decodable, Sendable {
        let runID, model, status: String
        let machine, reason: String?
        let mean, p05, p95: Double
        let latencySeconds, costUSD: Double?

        private enum CodingKeys: String, CodingKey {
            case runID = "run_id"
            case model, machine, reason, status
            case mean = "eci_posterior_mean"
            case p05 = "eci_p05"
            case p95 = "eci_p95"
            case latencySeconds = "latency_s"
            case costUSD = "cost_usd"
        }
    }

    struct PendingRun: Decodable, Sendable {
        let model, status: String
        let reason: String?
    }

    struct FastCheck: Decodable, Sendable {
        let hardwareViews: [Screening]

        private enum CodingKeys: String, CodingKey {
            case hardwareViews = "hardware_views"
        }
    }

    struct Screening: Decodable, Sendable {
        let hardware: Hardware
        let asOf, planID, note: String
        let rows: [ScreeningRow]
        let pending: [PendingCheck]

        private enum CodingKeys: String, CodingKey {
            case hardware, note, rows, pending
            case asOf = "as_of"
            case planID = "plan_id"
        }
    }

    struct Hardware: Decodable, Sendable {
        let machineLabel: String?

        private enum CodingKeys: String, CodingKey {
            case machineLabel = "machine_label"
        }
    }

    struct ScreeningRow: Decodable, Sendable {
        let recordID, model, createdAt: String
        let normalizedScore: Double
        let interval: [Double]
        let intervalBasis, verdict, fullRun: String
        let finalist: Bool

        private enum CodingKeys: String, CodingKey {
            case recordID = "record_id"
            case model, interval, verdict, finalist
            case createdAt = "created_at"
            case normalizedScore = "normalized_score"
            case intervalBasis = "interval_basis"
            case fullRun = "full_run"
        }
    }

    struct PendingCheck: Decodable, Sendable {
        let recordID, model, pre, post, reason: String

        private enum CodingKeys: String, CodingKey {
            case recordID = "record_id"
            case model, pre, post, reason
        }
    }

    struct Routing: Decodable, Sendable {
        let origin, reason: String?
        let routes: [String: Selection]

        var readFailure: String? {
            guard origin == "unreadable" else { return nil }
            return reason ?? "Saved policy could not be read or validated."
        }
    }

    struct Selection: Decodable, Sendable {
        let model, runID, machine, confidence, reason, basis: String?
        let status: String

        private enum CodingKeys: String, CodingKey {
            case model, machine, confidence, reason, basis, status
            case runID = "run_id"
        }

        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: CodingKeys.self)
            model = try fields.decodeIfPresent(String.self, forKey: .model)
            runID = try fields.decodeIfPresent(String.self, forKey: .runID)
            machine = try fields.decodeIfPresent(String.self, forKey: .machine)
            reason = try fields.decodeIfPresent(String.self, forKey: .reason)
            basis = try fields.decodeIfPresent(String.self, forKey: .basis)
            status = try fields.decode(String.self, forKey: .status)
            if let number = try? fields.decode(Double.self, forKey: .confidence) {
                confidence = String(number)
            } else {
                confidence = try fields.decodeIfPresent(String.self, forKey: .confidence)
            }
        }
    }

    struct Activation: Decodable, Sendable {
        let status: String
        let sourceRunID: String?

        private enum CodingKeys: String, CodingKey {
            case status
            case sourceRunID = "source_run_id"
        }
    }

    let dataset: Dataset
    let records: Records?

    private enum CodingKeys: String, CodingKey {
        case status, dataset
        case schemaVersion = "schema_version"
    }

    // eci_tuning.py: def status(data=None)
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        dataset = try fields.decode(Dataset.self, forKey: .dataset)
        if dataset.status == "unknown" {
            guard try fields.decode(String.self, forKey: .status) == "unknown", !fields.contains(.schemaVersion) else {
                throw DecodingError.dataCorruptedError(forKey: .dataset, in: fields,
                                                       debugDescription: "Invalid dataset status.")
            }
            records = nil
            return
        }
        guard try fields.decode(Int.self, forKey: .schemaVersion) == 1, !dataset.pending,
              ["bundled", "configured", "supplied"].contains(dataset.status) else {
            throw DecodingError.dataCorruptedError(forKey: .schemaVersion, in: fields,
                                                   debugDescription: "Unsupported evaluation dataset.")
        }
        let result = try Records(from: decoder)
        guard Self.validScores(result.rankings) else {
            throw DecodingError.dataCorruptedError(forKey: .dataset, in: fields,
                                                   debugDescription: "Inconsistent recorded score or interval.")
        }
        records = result
    }

    // eci_tuning.py: def rank(data)
    private static func validScores(_ rankings: Rankings) -> Bool {
        let groups = [rankings.baselineProtocol, rankings.pipelineConfigured,
                      rankings.publishedReference, rankings.unclassified]
        for group in groups {
            for score in group.eci {
                guard score.status == "COMPUTED", score.p05 <= score.mean, score.mean <= score.p95 else { return false }
            }
        }
        for group in rankings.fastCheck.hardwareViews {
            for row in group.rows {
                guard row.interval.count == 2, row.interval[0] <= row.interval[1] else { return false }
            }
        }
        return true
    }
}

struct JobsPage: Decodable, Sendable {
    struct Job: Decodable, Sendable {
        let jobID, state: String
        let attempt: Int
        let request: Request
        let result: Result?
        let reason: String?

        private enum CodingKeys: String, CodingKey {
            case jobID = "job_id"
            case state, attempt, request, result, reason
        }
    }

    struct Request: Decodable, Sendable {
        let target, modelID, sampleSet: String

        private enum CodingKeys: String, CodingKey {
            case target
            case modelID = "model_id"
            case sampleSet = "sample_set"
        }
    }

    struct Result: Decodable, Sendable {
        let recordID: String

        private enum CodingKeys: String, CodingKey {
            case recordID = "record_id"
        }
    }

    let status, gate: String
    let owner: Bool
    let active, reason: String?
    let jobs: [Job]

    private enum CodingKeys: CodingKey {
        case status, gate, owner, active, reason, jobs
    }

    // eci_jobs.py: def status(self)
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        status = try fields.decode(String.self, forKey: .status)
        gate = try fields.decode(String.self, forKey: .gate)
        owner = try fields.decode(Bool.self, forKey: .owner)
        active = try fields.decode(String?.self, forKey: .active)
        reason = try fields.decodeIfPresent(String.self, forKey: .reason)
        jobs = try fields.decode([Job].self, forKey: .jobs)
        guard ["ok", "unknown"].contains(status), ["open", "closed"].contains(gate),
              Set(jobs.map(\.jobID)).count == jobs.count,
              jobs.first(where: { $0.state == "running" })?.jobID == active else {
            throw DecodingError.dataCorruptedError(forKey: .jobs, in: fields,
                                                   debugDescription: "Inconsistent check job status.")
        }
    }
}
