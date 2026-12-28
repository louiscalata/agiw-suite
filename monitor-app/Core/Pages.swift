import Foundation

struct NisiCheck: Decodable, Sendable {
    let state: String
    let message: String
    let nodeVersion: String?
    let modelCalls: Int?

    private enum CodingKeys: CodingKey {
        case state, message, nodeVersion, modelCalls
    }

    // bundled_components.py: def _run_check(self)
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        state = try fields.decode(String.self, forKey: .state)
        message = try fields.decode(String.self, forKey: .message)
        nodeVersion = try fields.decodeIfPresent(String.self, forKey: .nodeVersion)
        modelCalls = try fields.decodeIfPresent(Int.self, forKey: .modelCalls)
        guard ["not-run", "running", "needs-node", "failed", "passed"].contains(state),
              state != "passed" || (modelCalls == 0 && nodeVersion?.isEmpty == false) else {
            throw DecodingError.dataCorruptedError(forKey: .state, in: fields,
                                                   debugDescription: "Invalid Nisi check result.")
        }
    }
}

struct ComponentsPage: Decodable, Sendable {
    struct Nisi: Decodable, Sendable {
        let version: String
        let integrity: String
        let entry: String
    }

    struct Node: Decodable, Sendable {
        let found: Bool
        let path: String?
        let requirement: String
    }

    let nisi: Nisi
    let node: Node
    let check: NisiCheck
    var nodeReady: Bool { node.found && check.state != "needs-node" }

    private enum CodingKeys: CodingKey {
        case nisi, node, check
    }

    // bundled_components.py: def status(self)
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        nisi = try fields.decode(Nisi.self, forKey: .nisi)
        node = try fields.decode(Node.self, forKey: .node)
        check = try fields.decode(NisiCheck.self, forKey: .check)
        let version = #"\A[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\z"#
        guard nisi.version.range(of: version, options: .regularExpression) != nil,
              !nisi.entry.isEmpty, ["verified", "unavailable"].contains(nisi.integrity) else {
            throw DecodingError.dataCorruptedError(forKey: .nisi, in: fields,
                                                   debugDescription: "Invalid bundled package identity.")
        }
    }
}

struct JevPage: Decodable, Sendable {
    let configured: Bool
    let state: String
    let message: String

    private enum CodingKeys: CodingKey {
        case configured, state, message
    }

    // jev_connection.py: def _snapshot_locked(self)
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        configured = try fields.decode(Bool.self, forKey: .configured)
        state = try fields.decode(String.self, forKey: .state)
        message = try fields.decode(String.self, forKey: .message)
        let probeStates = ["idle", "checking", "connected", "auth-failed", "rate-limited",
                           "network-error", "invalid-response", "error"]
        guard state == "not-configured" || state == "unavailable" || (configured && probeStates.contains(state)) else {
            throw DecodingError.dataCorruptedError(forKey: .state, in: fields,
                                                   debugDescription: "Invalid Jev connection state.")
        }
    }

    var configurationLabel: String {
        if state == "unavailable" { return "Unknown" }
        return configured ? "Configured" : "Unconfigured"
    }
}

struct ReadinessPage: Decodable, Sendable {
    struct Machine: Decodable, Sendable {
        let id: String?
        let host: String?
        let platform: String?
        let state: String?
        let reasonCode: String?
        let lastState: String?
        let lastReasonCode: String?
    }

    let status: String
    let reasonCode: String
    let sampledAt: TimeInterval?
    let ageSeconds: TimeInterval?
    let setupState: String
    let inferenceReadiness: String
    let machines: [Machine]
    let message: String

    private enum CodingKeys: CodingKey {
        case action, readOnly, status, reasonCode, sampledAt, ageSeconds, setupState, inferenceReadiness, machines, message
    }

    // server.py: def cached_readiness(snapshot, now)
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        status = try fields.decode(String.self, forKey: .status)
        reasonCode = try fields.decode(String.self, forKey: .reasonCode)
        sampledAt = try fields.decodeIfPresent(TimeInterval.self, forKey: .sampledAt)
        ageSeconds = try fields.decodeIfPresent(TimeInterval.self, forKey: .ageSeconds)
        setupState = try fields.decode(String.self, forKey: .setupState)
        inferenceReadiness = try fields.decode(String.self, forKey: .inferenceReadiness)
        machines = try fields.decode([Machine].self, forKey: .machines)
        message = try fields.decode(String.self, forKey: .message)
        guard try fields.decode(String.self, forKey: .action) == "readiness-status",
              try fields.decode(Bool.self, forKey: .readOnly), inferenceReadiness == "unknown",
              consistentObservation() else {
            throw DecodingError.dataCorruptedError(forKey: .status, in: fields,
                                                   debugDescription: "Inconsistent cached readiness.")
        }
    }

    // server.py: def cached_readiness(snapshot, now)
    private func consistentObservation() -> Bool {
        if status == "observed" {
            guard let sampledAt, sampledAt >= 0, let ageSeconds else { return false }
            return reasonCode == "cached_observations" && (0...3).contains(ageSeconds)
                && ["fresh", "expired", "absent", "invalid", "unknown"].contains(setupState)
        }
        guard status == "unknown", setupState == "unknown",
              machines.allSatisfy({ $0.state == "unknown" }) else { return false }
        guard let ageSeconds else { return sampledAt == nil && reasonCode == "not_observed" }
        return sampledAt != nil && ((ageSeconds < 0 && reasonCode == "clock_skew")
            || (ageSeconds > 3 && reasonCode == "stale"))
    }

    // server.py: def cached_readiness(snapshot, now)
    func isCurrent(at now: TimeInterval) -> Bool {
        guard status == "observed", let age = Freshness.age(sampledAt, at: now) else { return false }
        return age <= 3
    }
}
