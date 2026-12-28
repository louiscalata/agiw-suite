import Foundation

struct ControlRequest: Sendable, Equatable {
    fileprivate let id = UUID()
    let generation: UInt64
    let route: Route
    let body: Data?
    let delay: Double
}

struct ControlReview: Identifiable, Equatable, Sendable {
    let id = UUID()
    let title: String
    let target: String
    let effects: String
    let duration: String
}

enum RepairScope: String, CaseIterable, Sendable {
    case local, route, nisi
}

enum ControlAction: Sendable, Equatable {
    case load(String), unload(String), autoUnload(Bool)
    case repair(RepairScope), headless(Bool)
    case nisiCheck, jevCheck

    // model_control.py: def _target(snapshot: dict | None, action: str, model_id: str)
    private static func validID(_ id: String) -> Bool {
        id.range(of: #"\A[A-Za-z0-9][A-Za-z0-9._:/+\-]{0,159}\z"#, options: .regularExpression) != nil
    }

    // web/model-control-view.mjs: function modelControlView(model, { host, feedFresh, supported, reason, status, models = [] } = {})
    static func modelAction(for id: String, snapshot: Snapshot, now: Double) -> Self? {
        let evidence = Evidence(snapshot: snapshot, now: now)
        let matches = snapshot.models.filter { $0.host == "mac" && $0.id == id }
        guard snapshot.host == "mac", snapshot.modelControl?.supported == true, validID(id),
              evidence.fullFresh, evidence.sourceCurrent("lmstudio-api"),
              snapshot.sources.first(where: { $0.id == "lmstudio-api" })?.modelsComplete == true,
              matches.count == 1, let row = matches.first, evidence.isCurrent(row),
              let key = row.modelKey, validID(key) else { return nil }
        if row.source == "lmstudio-api", row.state == "unloaded", row.loaded == false, key == id {
            return .load(id)
        }
        let lists = snapshot.models.filter { $0.host == "mac" && $0.modelKey == key && $0.loadedInstanceIds != nil }
        guard row.source == "lms-ps", row.state == "idle", row.queued == 0, row.loaded == true,
              row.instanceId == id, lists.count == 1, let inventory = lists.first,
              inventory.loadedInstanceIds?.contains(id) == true else { return nil }
        if inventory.representedByInstances == true {
            guard inventory.source == "lmstudio-api", inventory.loaded == true,
                  let age = inventory.ageSeconds, age >= 0, age + (now - snapshot.sampledAt) <= 3 else { return nil }
        } else if !evidence.isCurrent(inventory) {
            return nil
        }
        return .unload(id)
    }

    // web/map-layout.mjs: function windowsLaneView(worker, jobs, { feedFresh, snapshotAge = 0 } = {})
    static func headlessAction(snapshot: Snapshot, now: Double) -> Self? {
        guard snapshot.host == "mac", let on = Evidence(snapshot: snapshot, now: now).headlessOn else { return nil }
        return .headless(!on)
    }

    fileprivate func target(in snapshot: Snapshot, now: Double) -> String? {
        guard snapshot.host == "mac", Evidence(snapshot: snapshot, now: now).fullFresh else { return nil }
        switch self {
        case .load(let id), .unload(let id):
            guard Self.modelAction(for: id, snapshot: snapshot, now: now) == self,
                  let key = snapshot.models.first(where: { $0.host == "mac" && $0.id == id })?.modelKey
            else { return nil }
            return key == id ? "This Mac · \(id)" : "This Mac · \(key) · instance \(id)"
        case .autoUnload(let enabled):
            guard snapshot.autoUnload?.confirmedEnabled() == !enabled else { return nil }
            return "This Mac · LM Studio automatic unloading"
        case .repair(.local): return "This Mac · LM Studio loopback API"
        case .repair(.route): return "Shared router records and Windows model worker"
        case .repair(.nisi): return "This Mac · Nisi Inference pending call"
        case .headless:
            guard Self.headlessAction(snapshot: snapshot, now: now) == self else { return nil }
            return "Windows PC · headless lease"
        case .nisiCheck: return "This Mac · bundled Nisi"
        case .jevCheck: return "Hosted TypeSafe Jev connection"
        }
    }

    // server.py: def do_POST(self)
    fileprivate func post() -> (route: Route, fields: [String: Any]) {
        switch self {
        case .load(let id): return (.model, ["action": "load", "modelId": id])
        case .unload(let id): return (.model, ["action": "unload", "modelId": id])
        case .autoUnload(let enabled): return (.autoUnload, ["enabled": enabled])
        case .repair(let scope): return (.repair, ["scope": scope.rawValue, "reviewed": true])
        case .headless(let on): return (.headless, ["action": on ? "on" : "off", "reviewed": true])
        case .nisiCheck: return (.nisiCheck, ["action": "self-check"])
        case .jevCheck: return (.jevCheck, ["action": "connection-check"])
        }
    }

    // server.py: def do_GET(self)
    fileprivate func statusRoute() -> Route {
        switch self {
        case .nisiCheck: return .components
        case .jevCheck: return .jev
        default: return post().route
        }
    }

    // web/app.js: function reviewOnlineCodeAction(action)
    fileprivate func description() -> (title: String, effects: String) {
        switch self {
        case .load:
            return ("Load model", "Loads this model into local memory if capacity and ownership checks pass.")
        case .unload:
            return ("Unload model", "Removes this exact instance from local memory if it is still idle and ownership checks pass.")
        case .autoUnload(let enabled):
            return enabled
                ? ("Turn automatic unload on", "Allows automatic unloading of safely idle Mac models. The protected Nisi pair stays excluded.")
                : ("Turn automatic unload off", "Stops automatic unloading of idle Mac models.")
        case .repair(.local):
            return ("Repair local API", "May start the stopped API. Preserves loaded models and requests no generation.")
        case .repair(.route):
            return ("Repair routing", "May reconcile pending records, archive an eligible preflight refusal and write a readiness receipt. Sends one short Windows model request after owner and idle checks. Shared folder recovery stays manual.")
        case .repair(.nisi):
            return ("Repair Nisi Inference", "May recover a stale call after an idle check and append the repair journal. Inspects pair and Jev evidence without requesting inference.")
        case .headless(true):
            return ("Turn headless mode on", "Requests a four-hour lease and one short Windows model probe after owner checks.")
        case .headless(false):
            return ("Turn headless mode off", "Releases the lease through the Windows owner. Pending requests may need reconciliation.")
        case .nisiCheck:
            return ("Run Nisi self-check", "Runs the bundled package with Node.js and records the result. Makes no model calls and starts no coding task.")
        case .jevCheck:
            return ("Check Jev connection", "Sends the saved API key and one fixed synthetic test to TypeSafe over HTTPS. TypeSafe receives your IP address and request metadata. Usage charges may apply. Sends no files, prompts or model inventory. Routing stays unchanged.")
        }
    }
}

private struct ModelStatus: Decodable {
    let status: String
    let settlement: String
    let operationId: String?
    let action: String?
    let modelId: String?
    let workerActive, cleanupConfirmed: Bool?

    func matches(_ requested: ControlAction) -> Bool {
        guard let modelId else { return false }
        return (action == "load" && requested == .load(modelId)) ||
            (action == "unload" && requested == .unload(modelId))
    }
}

private struct OwnerStatus: Decodable {
    let status: String
    let operationId: Int
    let action: String?
    let reasonCode: String?
    let readOnly: Bool?
    let message: String

    func matches(_ requested: ControlAction) -> Bool {
        guard reasonCode != "l2_closed", readOnly != true else { return false }
        switch requested {
        case .repair(let scope): return action == "fix-" + scope.rawValue
        case .headless(let on): return action == (on ? "headless-on" : "headless-off")
        default: return false
        }
    }
}

private enum Identity: Equatable, Sendable {
    case model(String?), owner(Int), automatic, nisi(String, String), jev
}

private struct Plan: Sendable {
    let generation: UInt64
    let action: ControlAction
    let target: String
    let body: Data

    func current(_ snapshot: Snapshot?, now: Double) -> Bool {
        guard let snapshot else { return false }
        return action.target(in: snapshot, now: now) == target
    }

    func review(_ identity: Identity) -> ControlReview {
        let detail = action.description()
        var display = target
        if case .nisi(let version, let entry) = identity {
            display += " \(version)\n\(entry)"
        }
        let duration = identity == .automatic ? "This setting persists until changed."
            : "Completion time is not measured. Closing this view does not cancel the operation."
        return ControlReview(title: detail.title, target: display, effects: detail.effects, duration: duration)
    }
}

struct Controls: Sendable {
    private enum Step: Sendable {
        case check(Plan, Identity?)
        case review(Plan, Identity, ControlReview)
        case post(Plan, Identity)
        case poll(Plan, Identity, recovering: Bool)
    }

    private var step: Step?
    private var pending: ControlRequest?
    private var modelPolls = 0
    private(set) var message: String?
    private static let unknown = "Outcome unknown. The request may have taken effect. No retry was sent."
    private static let changed = "The target changed or is no longer current. Review fresh evidence before trying again."
    private static let locked = "Owner actions are locked. L2 must be open on this observer."
    var busy: Bool { step != nil }
    var review: ControlReview? {
        if case .review(_, _, let review) = step { return review }
        return nil
    }

    mutating func cancel() {
        switch step {
        case .check, .review: finish("Review cancelled. No change was sent.")
        case .post, .poll, nil: break
        }
    }

    mutating func disconnect() {
        cancel()
        if busy { finish(Self.unknown) }
    }

    private mutating func finish(_ result: String) {
        step = nil
        pending = nil
        modelPolls = 0
        message = result
    }

    private mutating func request(_ plan: Plan, step: Step, delay: Double = 0) -> ControlRequest {
        self.step = step
        let posting: Bool
        if case .post = step { posting = true } else { posting = false }
        let request = ControlRequest(generation: plan.generation,
                                     route: posting ? plan.action.post().route : plan.action.statusRoute(),
                                     body: posting ? plan.body : nil, delay: delay)
        pending = request
        return request
    }

    // server.py: def owner_action(self, action, request)
    mutating func begin(_ action: ControlAction, snapshot: Snapshot, generation: UInt64, now: Double,
                        l2Open: Bool = false) -> ControlRequest? {
        guard !busy else { return nil }
        var post = action.post()
        if !l2Open && (post.route == .repair || post.route == .headless) {
            finish(Self.locked)
            return nil
        }
        if case .unload(let id) = action {
            post.fields["modelKey"] = snapshot.models.first { $0.host == "mac" && $0.id == id }?.modelKey
        }
        guard let target = action.target(in: snapshot, now: now),
              let body = try? JSONSerialization.data(withJSONObject: post.fields), (2...1024).contains(body.count) else {
            finish(Self.changed)
            return nil
        }
        message = "Checking availability…"
        let plan = Plan(generation: generation, action: action, target: target, body: body)
        return request(plan, step: .check(plan, nil))
    }

    mutating func confirm(_ review: ControlReview, snapshot: Snapshot, generation: UInt64, now: Double) -> ControlRequest? {
        guard case .review(let plan, let identity, let active) = step, active == review else { return nil }
        guard plan.generation == generation, plan.current(snapshot, now: now) else {
            finish(Self.changed)
            return nil
        }
        message = "Rechecking the reviewed target…"
        return request(plan, step: .check(plan, identity))
    }

    mutating func canSend(_ request: ControlRequest, snapshot: Snapshot?, now: Double, live: Bool) -> Bool {
        guard request == pending, case .post(let plan, _) = step else { return false }
        guard live, plan.current(snapshot, now: now) else {
            finish(Self.changed)
            return false
        }
        return true
    }

    mutating func receive(_ reply: Reply?, for request: ControlRequest, snapshot: Snapshot?,
                          generation: UInt64, now: Double) -> ControlRequest? {
        guard request.generation == generation, request == pending else { return nil }
        pending = nil
        switch step {
        case .check(let plan, let previous):
            guard plan.current(snapshot, now: now) else {
                finish(Self.changed)
                return nil
            }
            return check(reply, plan: plan, previous: previous)
        case .post(let plan, let previous):
            return acknowledged(reply, plan: plan, previous: previous)
        case .poll(let plan, let operation, let recovering):
            if recovering { return recover(reply, plan: plan, previous: operation) }
            return settle(reply, plan: plan, operation: operation)
        case .review, nil: return nil
        }
    }

    private mutating func check(_ reply: Reply?, plan: Plan, previous: Identity?) -> ControlRequest? {
        guard let reply, reply.status == 200 else {
            finish(reply.flatMap { Self.refusal($0.status) } ?? "Could not verify control availability. No change was sent.")
            return nil
        }
        let identity: Identity
        do {
            identity = try plan.validate(reply.data)
        } catch let block as Block {
            finish(block.reason)
            return nil
        } catch {
            finish("The observer returned unreadable control status. No change was sent.")
            return nil
        }
        guard let previous else {
            step = .review(plan, identity, plan.review(identity))
            message = nil
            return nil
        }
        guard previous == identity else {
            finish(Self.changed)
            return nil
        }
        message = "Submitting the reviewed request…"
        return request(plan, step: .post(plan, identity))
    }

    private static func refusal(_ status: Int) -> String? {
        switch status {
        case 403: return "Control authorization failed. Restart the observer before reviewing another request."
        case 409: return "The current state prevents this operation. Wait for fresh status and review the target again."
        case 423: return Self.locked
        case 501: return "This observer does not support that action. Check the installed Mac observer."
        case 400...499: return "The observer refused the request (HTTP \(status)). Review the target again."
        default: return nil
        }
    }

    // server.py: def do_POST(self)
    private mutating func acknowledged(_ reply: Reply?, plan: Plan, previous: Identity) -> ControlRequest? {
        if let reply, let refusal = Self.refusal(reply.status) {
            finish(refusal)
            return nil
        }
        if let reply, reply.status == 200, case .autoUnload(let enabled) = plan.action,
           let setting = try? JSONDecoder().decode(Snapshot.AutoUnload.self, from: reply.data),
           setting.confirmedEnabled() == enabled {
            finish(enabled ? "Automatic unload is on." : "Automatic unload is off.")
            return nil
        }
        if let reply, reply.status == 202,
           let operation = try? plan.newOperation(reply.data, previous: previous, recovering: false) {
            message = "Request accepted. Waiting for the result…"
            return request(plan, step: .poll(plan, operation, recovering: false), delay: 1)
        }
        message = Self.unknown
        return request(plan, step: .poll(plan, previous, recovering: true), delay: 1)
    }

    private mutating func recover(_ reply: Reply?, plan: Plan, previous: Identity) -> ControlRequest? {
        guard let reply, reply.status == 200 else {
            finish(Self.unknown)
            return nil
        }
        switch previous {
        case .model, .owner:
            if let operation = try? plan.newOperation(reply.data, previous: previous, recovering: true) {
                return settle(reply, plan: plan, operation: operation)
            }
        case .automatic, .nisi, .jev:
            switch try? plan.progress(reply.data, operation: previous) {
            case .waiting(let reading), .done(let reading):
                finish(Self.unknown + " Latest observer reading — " + reading)
                return nil
            case .lost, nil: break
            }
        }
        finish(Self.unknown)
        return nil
    }

    private mutating func settle(_ reply: Reply?, plan: Plan, operation: Identity) -> ControlRequest? {
        let progress: Progress
        let readable: Bool
        if let reply, reply.status == 200, let result = try? plan.progress(reply.data, operation: operation) {
            progress = result
            readable = true
        } else {
            progress = .waiting("Outcome unknown. Waiting for readable status. No retry was sent.")
            readable = false
        }
        switch progress {
        case .waiting(let status):
            if case .model = operation {
                modelPolls += 1
                // Allow the load and inventory verification windows.
                if modelPolls >= 150 {
                    finish(Self.unknown)
                    return nil
                }
            } else {
                // Repairs can outlast 150 s; bound only consecutive unreadable polls.
                modelPolls = readable ? 0 : modelPolls + 1
                if modelPolls >= 150 {
                    finish(Self.unknown)
                    return nil
                }
            }
            message = status
            return request(plan, step: .poll(plan, operation, recovering: false), delay: 1)
        case .done(let result):
            finish(result)
        case .lost:
            finish(Self.unknown)
        }
        return nil
    }
}

private struct Block: Error {
    let reason: String
}

private enum Progress {
    case waiting(String), done(String), lost
}

private extension Plan {
    // server.py: def do_GET(self)
    func validate(_ data: Data) throws -> Identity {
        let decoder = JSONDecoder()
        switch action {
        case .load, .unload:
            let model = try decoder.decode(ModelStatus.self, from: data)
            guard model.status != "running", model.workerActive != true else {
                throw Block(reason: "Another model operation is running.")
            }
            guard model.settlement != "unconfirmed" else {
                throw Block(reason: "Waiting for fresh inventory to confirm the previous operation.")
            }
            switch (model.status, model.settlement) {
            case ("idle", "not-started") where model.operationId == nil: return .model(nil)
            case ("succeeded", "confirmed"), ("failed", "confirmed"), ("failed", "not-started"):
                if let id = model.operationId, !id.isEmpty { return .model(id) }
            default: break
            }
            throw Block(reason: "Previous model operation status is unknown.")
        case .autoUnload(let enabled):
            let setting = try decoder.decode(Snapshot.AutoUnload.self, from: data)
            guard setting.confirmedEnabled() == !enabled else {
                throw Block(reason: "The automatic unload setting changed or cannot be verified.")
            }
            return .automatic
        case .headless, .repair:
            let owner = try decoder.decode(OwnerStatus.self, from: data)
            guard owner.reasonCode != "l2_closed", owner.readOnly != true else {
                throw Block(reason: "L2 is closed. Only cached observations are available.")
            }
            guard owner.operationId >= 0, ["idle", "ready", "needs-action", "error"].contains(owner.status) else {
                throw Block(reason: "The owner is busy or its status is unknown.")
            }
            return .owner(owner.operationId)
        case .nisiCheck:
            let page = try decoder.decode(ComponentsPage.self, from: data)
            guard page.nisi.integrity == "verified", page.check.state != "running" else {
                throw Block(reason: "Nisi is unverified or a self-check is running.")
            }
            return .nisi(page.nisi.version, page.nisi.entry)
        case .jevCheck:
            let page = try decoder.decode(JevPage.self, from: data)
            guard page.configured, page.state != "checking" else {
                throw Block(reason: "Jev is unavailable, unconfigured or already checking.")
            }
            return .jev
        }
    }

    // server.py: def do_POST(self)
    func newOperation(_ data: Data, previous: Identity, recovering: Bool) throws -> Identity? {
        let decoder = JSONDecoder()
        switch previous {
        case .model(let old):
            let model = try decoder.decode(ModelStatus.self, from: data)
            guard let id = model.operationId, !id.isEmpty, id != old, model.matches(action),
                  recovering || (model.status == "running" && model.settlement == "pending") else { return nil }
            return .model(id)
        case .owner(let old):
            let owner = try decoder.decode(OwnerStatus.self, from: data)
            guard owner.operationId > old, owner.matches(action), recovering || owner.status == "running" else { return nil }
            return .owner(owner.operationId)
        case .nisi:
            return try decoder.decode(NisiCheck.self, from: data).state == "running" ? previous : nil
        case .jev:
            let page = try decoder.decode(JevPage.self, from: data)
            return page.configured && page.state == "checking" ? previous : nil
        case .automatic: return nil
        }
    }

    // server.py: def do_GET(self)
    func progress(_ data: Data, operation: Identity) throws -> Progress {
        let decoder = JSONDecoder()
        switch operation {
        case .model(let id):
            let model = try decoder.decode(ModelStatus.self, from: data)
            guard model.operationId == id, model.matches(action) else { return .lost }
            switch (model.status, model.settlement) {
            case ("running", "pending"): return .waiting("Model operation in progress…")
            case ("failed", "unconfirmed") where model.workerActive == false && model.cleanupConfirmed == false:
                return .lost
            case ("failed", "unconfirmed"): return .waiting("Outcome unknown. Waiting for fresh inventory.")
            case ("succeeded", "confirmed"), ("failed", "confirmed"):
                return .done("Fresh inventory confirms the requested model state.")
            case ("failed", "not-started"): return .done("The model command did not start.")
            default: return .lost
            }
        case .owner(let id):
            let owner = try decoder.decode(OwnerStatus.self, from: data)
            guard owner.operationId == id, owner.matches(action) else { return .lost }
            switch owner.status {
            case "running": return .waiting(owner.message)
            case "ready", "needs-action", "error": return .done(owner.message)
            default: return .lost
            }
        case .nisi(let version, let entry):
            let page = try decoder.decode(ComponentsPage.self, from: data)
            guard page.nisi.integrity == "verified", page.nisi.version == version,
                  page.nisi.entry == entry, page.check.state != "not-run" else { return .lost }
            return page.check.state == "running" ? .waiting(page.check.message) : .done(page.check.message)
        case .jev:
            let page = try decoder.decode(JevPage.self, from: data)
            guard page.configured, page.state != "idle" else { return .lost }
            return page.state == "checking" ? .waiting(page.message) : .done(page.message)
        case .automatic:
            let state = try decoder.decode(Snapshot.AutoUnload.self, from: data)
            guard let enabled = state.confirmedEnabled() else { return .lost }
            return .done(enabled ? "Automatic unload is on." : "Automatic unload is off.")
        }
    }
}
