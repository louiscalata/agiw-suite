import Foundation

enum SnapshotError: Error, Equatable {
    case unsupportedSchema
    case invalidIdentity
}

struct Snapshot: Decodable, Sendable {
    let schemaVersion: Int
    let sampledAt: TimeInterval
    let fullSampledAt: TimeInterval?
    let sequence: Int?
    let host: String?
    let models: [Model]
    let sources: [Source]
    let observedAt: String?
    let components: [Component]?
    let onlineCodeMode: OnlineCodeMode?
    let events: [Event]?
    let activityKnown: Bool?
    let modelControl: ModelControl?
    let autoUnload: AutoUnload?
    let fleetState: Fleet?
    let machines: [Machine]?
    let inference: Inference?
    let memory: Memory?
    let macGpu: GPU?
    let windowsWorker: Worker?
    let clients: [Client]?
    let activity: Activity?
    let pipeline: Pipeline?
    let windowsJobs: Jobs?
    let collectorDiagnostics: [Diagnostic]?

    private struct Header: Decodable {
        struct Version: Decodable {
            let schemaVersion: Int?
        }

        struct Map: Decodable {
            let schema: String?
        }

        let schemaVersion: Int
        let fleetState, activity: Version?
        let inference: Map?
    }

    // server.py: def _read_locked(self)
    static func decode(_ data: Data) throws -> Snapshot {
        let decoder = JSONDecoder()
        let header = try decoder.decode(Header.self, from: data)
        let versions = [header.schemaVersion, header.fleetState?.schemaVersion, header.activity?.schemaVersion]
        guard versions.compactMap({ $0 }).allSatisfy({ $0 == 1 }),
              header.inference?.schema.map({ $0 == "agiw.inference-map.v1" }) != false else {
            throw SnapshotError.unsupportedSchema
        }
        let snapshot = try decoder.decode(Self.self, from: data)
        if let fleet = snapshot.fleetState {
            var seen = Set<String>()
            for fact in fleet.facts {
                guard fact.scope == "lane" || fact.scope == "machine",
                      !fact.id.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                      seen.insert(fact.id).inserted else { throw SnapshotError.invalidIdentity }
            }
        }
        return snapshot
    }

    struct Event: Decodable, Sendable {
        let at: Double
        let model, host, before, state, kind, label: String
    }

    struct Component: Decodable, Sendable, Identifiable {
        let id: String
        let state, detail, authorModel, reviewerModel: String?
    }

    struct OnlineCodeMode: Decodable, Sendable {
        let state, client, routeId, taskState, setupState, observedAt: String?
        let active, runCountsComplete: Bool?
        let setupAgeSeconds: Double?
    }

    struct Model: Decodable, Sendable, Equatable {
        let id: String
        let host, platform, label, name, source, state, instanceId, modelKey: String?
        let loaded, inventoryComplete, representedByInstances: Bool?
        let loadedInstanceIds: [String]?
        let ageSeconds: Double?
        let queued, context: Int?
        let sizeBytes: Double?
    }

    struct Source: Decodable, Sendable, Identifiable {
        let id: String
        let label, state, detail, route, endpoint: String?
        let verifiedListener: Listener?

        struct Listener: Decodable, Sendable {
            let kind: String
        }
        let ageSeconds, observationAgeSeconds: Double?
        let complete, modelsComplete, truncated: Bool?
    }

    struct ModelControl: Decodable, Sendable {
        let supported: Bool?
        let reason: String?
    }

    struct AutoUnload: Decodable, Sendable {
        let enabled: Bool?
        let configError, blocked: String?
        let idleMinutes, tightIdleMinutes: Int?

        // auto_unload.py: def state(self)
        func confirmedEnabled() -> Bool? {
            guard configError == nil, blocked?.hasPrefix("state unavailable (") != true else { return nil }
            return enabled
        }
    }

    struct Fleet: Decodable, Sendable {
        let schemaVersion: Int
        let facts: [Fact]
        let registry: Registry?
    }

    struct Registry: Decodable, Sendable {
        let completeness, reason, observedAt, expiresAt: String?
    }

    struct Fact: Decodable, Sendable, Identifiable {
        let id, scope: String
        let parentId, label, source, state, reason, completeness: String?
        let observedAt, expiresAt: String?
        let evidence: FactDetails?
    }

    struct FactDetails: Decodable, Sendable {
        let state, trust, host, platform, observationSource, inventoryScope: String?
        let modelsComplete, endpointAnswered: Bool?
        let loadedCount, busyCount: Int?
        let health, modelId, lastProbeAt, lastSuccessAt, lastSuccessModelId: String?
        let endpoint, configuredEndpoint, probeState, thinking: String?
        let generationTokensPerSecond, promptTokensPerSecond, probeTimeoutSeconds: Double?
        let queueDepth, contextUsed, contextLimit, contextTokens, slotsBusy, slotsTotal: Int?

        var measuredContext: String? {
            guard let used = contextUsed, let limit = contextLimit, limit > 0, used >= 0, used <= limit else { return nil }
            return "\(used) of \(limit) tokens"
        }
    }

    struct Machine: Decodable, Sendable, Identifiable {
        let id: String
        let label, state, host, platform, trust, observedAt, reasonCode: String?
        let modelsComplete: Bool?
        let loadedCount, busyCount: Int?
        let freshForSeconds, generationTokensPerSecond, promptTokensPerSecond: Double?
    }

    struct Inference: Decodable, Sendable {
        let schema, observedAt, error: String?
        let nodes: [Node]
        let edges: [Edge]?
        let tunnel: Tunnel?
    }

    struct Node: Decodable, Sendable, Identifiable {
        let id: String
        let machine, label, role, endpoint, modelId, health, reason, observedAt: String?
        let lastProbeAt, lastSuccessAt, lastSuccessModelId: String?
        let queueDepth: Int?
        let latencyMs, generationTokensPerSecond, promptTokensPerSecond: Double?
    }

    struct Edge: Decodable, Sendable {
        let from, to, kind: String
    }

    struct Tunnel: Decodable, Sendable {
        let state, reason, detail: String?
    }

    struct Memory: Decodable, Sendable {
        let level: String?
        let pressure: Int?
        let sampledAt, availablePercent, ramBytes: Double?
        let reasons: [String]?
    }

    struct GPU: Decodable, Sendable {
        let model: String?
        let ageSeconds, utilizationPercent, inUseBytes, unifiedMemoryCeilingBytes: Double?
    }

    struct Worker: Decodable, Sendable {
        let state: String?
        let ageSeconds: Double?
        let headless: Headless?
        let workerVersion, lanesError: String?
        let gpus: [WorkerGPU]?
        let lanes: [String: WorkerLane]?
    }

    struct WorkerGPU: Decodable, Sendable {
        let index: Int
        let name: String
        let utilizationPercent, memoryUsedMiB, memoryTotalMiB, temperatureC, powerW: Double
    }

    struct WorkerLane: Decodable, Sendable {
        let up: Bool
        let model, kind: String
        let slotsBusy, slotsTotal: Int?
    }

    struct Headless: Decodable, Sendable {
        let state: String?
        let expiresInSeconds: Int?
    }

    struct Client: Decodable, Sendable, Identifiable {
        let id: String
        let label, model, modelState, activity, source: String?
        let observedAt: Double?
        let models: [ClientModel]?

        // client_models.py: def _project(client: str, observations: list[tuple], now: float)
        func recordedAge(at now: TimeInterval) -> TimeInterval? {
            guard modelState == "observed" || modelState == "configured", model?.isEmpty == false else { return nil }
            return Freshness.age(observedAt, at: now)
        }
    }

    struct ClientModel: Decodable, Sendable, Identifiable {
        let id: String
        let modelState, source: String?
        let observedAt: Double?
    }

    struct Activity: Decodable, Sendable {
        let schemaVersion: Int?
        let sampledAt, maxAgeSeconds: Double?
        let runs: [Run]
        let currentKeys, historyKeys: [String]?
        let currentEvidence: CurrentRuns?
        let historyBound: HistoryBound?

        var completeHistoryKeys: [String]? {
            historyBound?.truncated == false ? historyKeys : nil
        }
    }

    struct HistoryBound: Decodable, Sendable {
        let truncated: Bool?
    }

    struct CurrentRuns: Decodable, Sendable {
        let observedAt, expiresAt: Double?
        let complete: Bool?
        let count, running, queued: Int?
    }

    struct Run: Decodable, Sendable {
        let runId: String
        let attemptId, traceKey, host, layout, source, status, stage, client, activity: String?
        let recordedAt, livenessObservedAt: Double?
        private let calls: [Call]?
        private let usageCoverage: UsageCoverage?

        var callsComplete: Bool {
            guard !runId.isEmpty, attemptId?.isEmpty == false, let calls, let coverage = usageCoverage,
                  coverage.complete == true, coverage.expectedCallCount == calls.count else { return false }
            return boundCalls.count == calls.count
        }

        var boundCalls: [Call] {
            guard let attemptId, !attemptId.isEmpty, !runId.isEmpty else { return [] }
            return calls?.filter { $0.parentRunId == runId && $0.attemptId == attemptId } ?? []
        }
    }

    private struct UsageCoverage: Decodable, Sendable {
        let complete: Bool?
        let expectedCallCount: Int?
    }

    struct Call: Decodable, Sendable {
        let parentRunId, attemptId, requestedModel, servedModel, model, state, status, role: String?
        private let usage: Usage?

        var totalTokens: Int? {
            guard let input = usage?.inputTokens, let output = usage?.outputTokens,
                  let total = usage?.totalTokens, input >= 0, output >= 0, total >= input,
                  total - input == output else { return nil }
            return total
        }
    }

    private struct Usage: Decodable, Sendable {
        let inputTokens, outputTokens, totalTokens: Int?
    }

    struct Pipeline: Decodable, Sendable {
        let pipelines: [Route]?
        let status, runId, stage, pendingMarkerOwner, pendingMarkerAttributedTo: String?
        let recoveryRequired, pendingMarkerObserved, pendingMarkerUnreadable: Bool?
        let pendingMarkerAgeSeconds: Double?
    }

    struct Route: Decodable, Sendable {
        let runId, attemptId, client, host, layout, status, model, requestedModel: String?
        let live, recoveryRequired: Bool?
    }

    struct Jobs: Decodable, Sendable {
        let inFlight: [Job]?
        let unsettled: Int?
        let sampledAt, observationAgeSeconds: Double?
        let liveAvailable, complete, truncated, projectionComplete, inFlightTruncated: Bool?
        let availability: Availability?
    }

    struct Availability: Decodable, Sendable {
        let state: String?
    }

    struct Job: Decodable, Sendable {
        let id: String
        let attemptId, model, client, lane: String?
        let ageSeconds, timeoutSeconds: Double?
    }

    struct Diagnostic: Decodable, Sendable {
        let stage, code: String
        let failedAt: Double
        let lastSuccessfulSampleAt: Double?
    }
}
