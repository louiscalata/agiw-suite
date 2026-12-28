import Foundation

private func reply(_ json: String, status: Int = 200) -> Reply {
    Reply(status: status, data: Data(json.utf8))
}

private enum Missing: Error {
    case step(String)
}

private func require<T>(_ value: T?, _ step: String) throws -> T {
    guard let value else { throw Missing.step(step) }
    return value
}

private struct Scenario {
    let snapshot: Snapshot
    var controls = Controls()

    mutating func receive(_ request: ControlRequest, _ reply: Reply?, now: Double = 100) -> ControlRequest? {
        controls.receive(reply, for: request, snapshot: snapshot, generation: 1, now: now)
    }

    mutating func review(_ action: ControlAction, status: Reply) throws -> ControlReview {
        let start = controls.begin(action, snapshot: snapshot, generation: 1, now: 100, l2Open: true)
        let check = try require(start, "initial status")
        expect(check.body == nil && check.generation == 1, "preflight only reads")
        expect(receive(check, status) == nil, "review does not submit")
        return try require(controls.review, "review")
    }

    mutating func confirm(_ review: ControlReview) throws -> ControlRequest {
        let request = try require(controls.confirm(review, snapshot: snapshot, generation: 1, now: 100), "confirmation")
        expect(request.body == nil && controls.review == nil, "confirmation must recheck eligibility")
        return request
    }

    mutating func post(_ action: ControlAction, _ status: Reply, route: Route, json: String) throws -> ControlRequest {
        let dialog = try review(action, status: status)
        if action == .jevCheck {
            for word in ["TypeSafe", "HTTPS", "charges", "IP address", "synthetic", "API key"] {
                expect(dialog.effects.contains(word), "hosted disclosure missing \(word)")
            }
        }
        let second = try confirm(dialog)
        let request = try require(receive(second, status), "POST")
        let body = try require(request.body, "POST body")
        let fields = try JSONSerialization.jsonObject(with: body)
        let sorted = try JSONSerialization.data(withJSONObject: fields, options: [.sortedKeys, .withoutEscapingSlashes])
        expect(request.route == route && (2...1024).contains(body.count) && sorted == Data(json.utf8), "exact \(route) request")
        expect(receive(second, status) == nil, "duplicate callback cannot replay a POST")
        return request
    }
}

@main
struct ControlTests {
    private static let idle = reply(#"{"status":"idle","settlement":"not-started","operationId":null,"action":null,"modelId":null}"#)
    private static let load = ControlAction.load("publisher/model")
    private static let unload = ControlAction.unload("alias-1")
    private static let loadBody = #"{"action":"load","modelId":"publisher/model"}"#
    private static let owner = reply(#"{"status":"idle","operationId":0,"action":null,"message":"No action requested."}"#)
    private static let autoOff = reply(#"{"enabled":false,"configError":null}"#)
    private static let autoOn = reply(#"{"enabled":true,"configError":null}"#)

    static func main() throws {
        let input = String(decoding: try fixture("control-inventory.json"), as: UTF8.self)
        let snapshot = try Snapshot.decode(Data(input.utf8))
        let evidence = Evidence(snapshot: snapshot, now: 100)
        expect(evidence.runtimeModels(all: false).map(\.id) == ["alias-1"], "retain active non-core alias")
        expect(evidence.runtimeModels(all: true).count == 2, "exclude represented key")
        try inventory(input, snapshot)
        try cancellation(snapshot)
        try settlement(snapshot)
        try lostReplies(snapshot)
        try ownerActions(snapshot)
        try components(snapshot)
        try jevUnreadablePolls(snapshot)
        try longReadableOwnerPolls(snapshot)
        try automatic(snapshot)
        let short = input.replacingOccurrences(of: "7200", with: "2")
        let leased = try Snapshot.decode(Data(short.utf8))
        expect(ControlAction.headlessAction(snapshot: leased, now: 101.5) == .headless(false), "unexpired lease")
        expect(ControlAction.headlessAction(snapshot: leased, now: 102) == .headless(true), "expired lease")
        try unconfirmed(snapshot)
    }

    private static func inventory(_ input: String, _ snapshot: Snapshot) throws {
        expect(ControlAction.modelAction(for: "alias-1", snapshot: snapshot, now: 100) == unload, "exact alias")
        expect(ControlAction.modelAction(for: "alias-1", snapshot: snapshot, now: 104) == nil, "stale inventory")
        for (field, value) in [
            (#""queued": 0"#, #""queued": 1"#), (#""queued": 0"#, #""queued": null"#),
            (#""state": "idle""#, #""state": "busy""#), (#""instanceId": "alias-1""#, #""instanceId": "other""#),
            (#"["alias-1"]"#, "[]"), (#""supported": true"#, #""supported": false"#),
            (#""ageSeconds": 0"#, #""ageSeconds": 5"#), (#""state": "live""#, #""state": "error""#),
            (#""loaded": true"#, #""loaded": null"#), (#""host": "mac""#, #""host": "windows""#),
            (#""queued": 0"#, #""queued": 0, "loadedInstanceIds": ["alias-1"]"#)
        ] {
            let changed = try Snapshot.decode(Data(input.replacingOccurrences(of: field, with: value).utf8))
            expect(ControlAction.modelAction(for: "alias-1", snapshot: changed, now: 100) == nil, "blocked \(field)")
        }
        let newKey = input.replacingOccurrences(of: "vendor/model-q4", with: "other/model")
        let changed = try Snapshot.decode(Data(newKey.utf8))
        var scenario = Scenario(snapshot: snapshot)
        let dialog = try scenario.review(unload, status: idle)
        expect(dialog.target.contains("alias-1") && dialog.target.contains("vendor/model-q4"), "exact review target")
        expect(scenario.controls.confirm(dialog, snapshot: changed, generation: 1, now: 100) == nil, "alias rebound")
        let loadDialog = try scenario.review(load, status: idle)
        let second = try scenario.confirm(loadDialog)
        expect(scenario.receive(second, idle, now: 104) == nil, "stale at dispatch")
        for status in ["running", "failed"] {
            let first = try require(scenario.controls.begin(load, snapshot: snapshot, generation: 1, now: 100), "begin")
            let busy = reply(#"{"status":"\#(status)","settlement":"unconfirmed"}"#)
            expect(scenario.receive(first, busy) == nil && !scenario.controls.busy, "block \(status)")
        }
    }

    private static func cancellation(_ snapshot: Snapshot) throws {
        var scenario = Scenario(snapshot: snapshot)
        let first = try scenario.review(load, status: idle)
        scenario.controls.cancel()
        let next = try scenario.review(load, status: idle)
        expect(scenario.controls.confirm(first, snapshot: snapshot, generation: 1, now: 100) == nil, "expired intent")
        let recheck = try scenario.confirm(next)
        scenario.controls.cancel()
        expect(scenario.receive(recheck, idle) == nil && !scenario.controls.busy, "cancel second read")
        let stale = try scenario.post(load, idle, route: .model, json: loadBody)
        expect(!scenario.controls.canSend(stale, snapshot: snapshot, now: 104, live: true), "expired just before dispatch")
        let old = try scenario.review(load, status: idle)
        expect(scenario.controls.confirm(old, snapshot: snapshot, generation: 2, now: 100) == nil, "new observer")
        let post = try scenario.post(load, idle, route: .model, json: loadBody)
        scenario.controls.disconnect()
        expect(!scenario.controls.busy && scenario.controls.message?.contains("unknown") == true, "lost observer")
        expect(scenario.receive(post, idle) == nil, "old callbacks ignored")
    }

    private static func model(_ state: String, _ settlement: String, id: String = "op-1", status: Int = 200) -> Reply {
        reply(#"{"operationId":"\#(id)","status":"\#(state)","settlement":"\#(settlement)","action":"load","modelId":"publisher/model"}"#, status: status)
    }

    private static func settlement(_ snapshot: Snapshot) throws {
        var scenario = Scenario(snapshot: snapshot)
        let post = try scenario.post(load, idle, route: .model, json: loadBody)
        let accepted = model("running", "pending", status: 202)
        var poll = try require(scenario.receive(post, accepted), "accepted")
        expect(scenario.receive(post, accepted) == nil, "late duplicate acknowledgement")
        scenario.controls.cancel()
        for status in [nil, model("running", "pending"), model("failed", "unconfirmed")] {
            expect(poll.body == nil && poll.route == .model && poll.delay > 0, "status GET only")
            poll = try require(scenario.receive(poll, status), "pending settlement")
        }
        expect(scenario.receive(poll, model("failed", "confirmed")) == nil, "reconciled")
        expect(!scenario.controls.busy && scenario.controls.message?.contains("Fresh inventory") == true, "inventory evidence")
        let next = try scenario.post(load, idle, route: .model, json: loadBody)
        let read = try require(scenario.receive(next, accepted), "next operation")
        expect(scenario.receive(read, model("succeeded", "confirmed", id: "op-2")) == nil, "replaced operation")
        expect(scenario.controls.message?.contains("unknown") == true, "never claim another operation")
    }

    private static func unconfirmed(_ snapshot: Snapshot) throws {
        var scenario = Scenario(snapshot: snapshot)
        let post = try scenario.post(load, idle, route: .model, json: loadBody)
        var next = scenario.receive(post, model("running", "pending", status: 202))
        let failed = model("failed", "unconfirmed")
        for _ in 0..<150 {
            guard let poll = next else { break }
            next = scenario.receive(poll, failed)
        }
        expect(next == nil && !scenario.controls.busy && scenario.controls.message?.contains("unknown") == true,
               "stop polling without claiming settlement")
        let check = try require(scenario.controls.begin(load, snapshot: snapshot, generation: 1, now: 100), "recheck")
        expect(scenario.receive(check, failed) == nil && scenario.controls.review == nil, "model still locked")
        _ = try scenario.review(.autoUnload(true), status: autoOff)
        scenario.controls.cancel()
        let second = try scenario.post(load, idle, route: .model, json: loadBody)
        let poll = try require(scenario.receive(second, model("running", "pending", status: 202)), "accepted")
        let stuck = reply(#"{"operationId":"op-1","action":"load","modelId":"publisher/model","status":"failed","settlement":"unconfirmed","workerActive":false,"cleanupConfirmed":false}"#)
        expect(scenario.receive(poll, stuck) == nil && !scenario.controls.busy, "failed cleanup releases controls")
        expect(scenario.controls.message?.contains("unknown") == true, "failed cleanup has unknown outcome")
    }

    private static func lostReplies(_ snapshot: Snapshot) throws {
        var scenario = Scenario(snapshot: snapshot)
        for lost in [nil, reply("{", status: 202), reply("{}", status: 503)] {
            let post = try scenario.post(load, idle, route: .model, json: loadBody)
            let read = try require(scenario.receive(post, lost), "read after unknown")
            expect(read.body == nil && scenario.controls.message?.contains("unknown") == true, "unknown, no POST retry")
            expect(scenario.receive(read, idle) == nil && scenario.controls.message?.contains("unknown") == true, "still unknown")
        }
        let post = try scenario.post(load, idle, route: .model, json: loadBody)
        let read = try require(scenario.receive(post, nil), "lost acknowledgement")
        let poll = try require(scenario.receive(read, model("running", "pending")), "recovered identity")
        expect(poll.body == nil && scenario.receive(poll, model("succeeded", "confirmed")) == nil, "settled via GET")
        for code in [403, 409, 501] {
            let unloadBody = #"{"action":"unload","modelId":"alias-1","modelKey":"vendor/model-q4"}"#
            let request = try scenario.post(unload, idle, route: .model, json: unloadBody)
            expect(scenario.receive(request, reply("{}", status: code)) == nil && !scenario.controls.busy, "refused \(code)")
        }
    }

    private static func ownerActions(_ snapshot: Snapshot) throws {
        var scenario = Scenario(snapshot: snapshot)
        for action in [ControlAction.repair(.local), .headless(false)] {
            expect(scenario.controls.begin(action, snapshot: snapshot, generation: 1, now: 100) == nil, "L2 closed")
            expect(scenario.controls.message?.contains("L2") == true, "gate reason")
        }
        let check = try require(scenario.controls.begin(.repair(.route), snapshot: snapshot, generation: 1,
                                                        now: 100, l2Open: true), "owner status")
        let closed = reply(#"{"status":"needs-action","operationId":0,"action":"fix-route","reasonCode":"l2_closed","readOnly":true,"message":"Locked"}"#)
        expect(scenario.receive(check, closed) == nil && !scenario.controls.busy, "read-only status blocks review")
        for scope in RepairScope.allCases {
            let body = #"{"reviewed":true,"scope":"\#(scope.rawValue)"}"#
            let post = try scenario.post(.repair(scope), owner, route: .repair, json: body)
            let denied = reply(#"{"reasonCode":"l2_closed","readOnly":true}"#, status: 423)
            expect(scenario.receive(post, denied) == nil && !scenario.controls.busy, "observer refused")
        }
        let post = try scenario.post(.headless(false), owner, route: .headless, json: #"{"action":"off","reviewed":true}"#)
        let read = try require(scenario.receive(post, nil), "owner acknowledgement missing")
        let running = reply(#"{"status":"running","message":"Checking","action":"headless-off","operationId":1}"#)
        let poll = try require(scenario.receive(read, running), "recover owner action")
        let done = reply(#"{"status":"ready","message":"Released","action":"headless-off","operationId":1}"#)
        expect(poll.body == nil && poll.route == .headless && scenario.receive(poll, done) == nil, "owner GET")
        expect(scenario.controls.message == "Released", "owner outcome")
    }

    private static func components(_ snapshot: Snapshot) throws {
        var scenario = Scenario(snapshot: snapshot)
        let package = #"{"nisi":{"version":"0.3.3","integrity":"verified","entry":"/x/nisi.mjs"},"node":{"found":true,"requirement":"Node 22"},"check":{"state":"not-run","message":"Not run"}}"#
        let dialog = try scenario.review(.nisiCheck, status: reply(package))
        let second = try scenario.confirm(dialog)
        let changed = reply(package.replacingOccurrences(of: "/x/", with: "/y/"))
        expect(scenario.receive(second, changed) == nil && !scenario.controls.busy, "changed Nisi package")
        let post = try scenario.post(.nisiCheck, reply(package), route: .nisiCheck, json: #"{"action":"self-check"}"#)
        let running = reply(#"{"state":"running","message":"Checking"}"#, status: 202)
        let poll = try require(scenario.receive(post, running), "Nisi accepted")
        let done = reply(package.replacingOccurrences(of: "not-run", with: "needs-node")
            .replacingOccurrences(of: "Not run", with: "Needs Node"))
        expect(poll.body == nil && poll.route == .components && scenario.receive(poll, done) == nil, "Nisi settled")
        expect(scenario.controls.message == "Needs Node", "Nisi result")
        let configured = reply(#"{"configured":true,"state":"idle","message":"Ready"}"#)
        let connected = reply(#"{"configured":true,"state":"connected","message":"Connected"}"#)
        for known in [true, false] {
            let check = try scenario.post(.jevCheck, configured, route: .jevCheck, json: #"{"action":"connection-check"}"#)
            let accepted = reply(#"{"configured":true,"state":"checking","message":"Checking"}"#, status: 202)
            let read = try require(scenario.receive(check, known ? accepted : nil), "Jev read")
            expect(read.route == .jev && read.body == nil && scenario.receive(read, connected) == nil, "Jev settled")
            expect(scenario.controls.message?.contains(known ? "Connected" : "unknown") == true, "Jev attribution")
        }
    }

    private static func jevUnreadablePolls(_ snapshot: Snapshot) throws {
        var scenario = Scenario(snapshot: snapshot)
        let configured = reply(#"{"configured":true,"state":"idle","message":"Ready"}"#)
        let check = try scenario.post(.jevCheck, configured, route: .jevCheck, json: #"{"action":"connection-check"}"#)
        var next = scenario.receive(check, reply(#"{"configured":true,"state":"checking","message":"Checking"}"#, status: 202))
        for _ in 0..<300 {
            guard let poll = next else { break }
            expect(poll.body == nil && poll.route == .jev, "status GET only")
            next = scenario.receive(poll, nil)
        }
        expect(next == nil && !scenario.controls.busy && scenario.controls.message?.contains("unknown") == true,
               "unreadable Jev polls stop without replaying the check")
        let again = try require(scenario.controls.begin(.jevCheck, snapshot: snapshot, generation: 1, now: 100), "later control")
        expect(again.body == nil && scenario.controls.busy, "controls accept a later review")
        scenario.controls.cancel()
    }

    private static func longReadableOwnerPolls(_ snapshot: Snapshot) throws {
        var scenario = Scenario(snapshot: snapshot)
        let repair = try scenario.post(.repair(.local), owner, route: .repair, json: #"{"reviewed":true,"scope":"local"}"#)
        let repairing = #"{"status":"running","message":"Repairing","action":"fix-local","operationId":1}"#
        var next = scenario.receive(repair, reply(repairing, status: 202))
        for _ in 0..<300 {
            let poll = try require(next, "repair still waiting")
            expect(poll.body == nil && poll.route == .repair, "repair status GET only")
            next = scenario.receive(poll, reply(repairing))
        }
        expect(next != nil && scenario.controls.busy, "300 readable repair replies keep waiting")
        for _ in 0..<150 {
            let poll = try require(next, "unreadable repair poll")
            expect(poll.body == nil && poll.route == .repair, "no repair action resent")
            next = scenario.receive(poll, nil)
        }
        expect(next == nil && !scenario.controls.busy && scenario.controls.message?.contains("unknown") == true,
               "150 unreadable repair polls finish as unknown")

        let configured = reply(#"{"configured":true,"state":"idle","message":"Ready"}"#)
        let check = try scenario.post(.jevCheck, configured, route: .jevCheck, json: #"{"action":"connection-check"}"#)
        let checking = #"{"configured":true,"state":"checking","message":"Checking"}"#
        next = scenario.receive(check, reply(checking, status: 202))
        for _ in 0..<300 {
            let poll = try require(next, "Jev still waiting")
            expect(poll.body == nil && poll.route == .jev, "Jev status GET only")
            next = scenario.receive(poll, reply(checking))
        }
        expect(next != nil && scenario.controls.busy, "300 readable Jev replies keep waiting")
        for _ in 0..<150 {
            let poll = try require(next, "unreadable Jev poll")
            expect(poll.body == nil && poll.route == .jev, "no Jev action resent")
            next = scenario.receive(poll, nil)
        }
        expect(next == nil && !scenario.controls.busy && scenario.controls.message?.contains("unknown") == true,
               "150 unreadable Jev polls finish as unknown")
        let again = try require(scenario.controls.begin(.jevCheck, snapshot: snapshot, generation: 1, now: 100), "later control")
        expect(again.body == nil && scenario.controls.busy, "controls accept a later review")
        scenario.controls.cancel()
    }

    private static func automatic(_ snapshot: Snapshot) throws {
        var scenario = Scenario(snapshot: snapshot)
        let unreadable = reply(#"{"enabled":false,"blocked":"state unavailable (ValueError)","configError":null}"#)
        let readStatus = try require(scenario.controls.begin(.autoUnload(true), snapshot: snapshot, generation: 1, now: 100), "check setting")
        expect(scenario.receive(readStatus, unreadable) == nil && scenario.controls.review == nil, "unreadable setting is unknown")
        let dialog = try scenario.review(.autoUnload(true), status: autoOff)
        let second = try scenario.confirm(dialog)
        expect(scenario.receive(second, autoOn) == nil && !scenario.controls.busy, "setting changed elsewhere")
        let post = try scenario.post(.autoUnload(true), autoOff, route: .autoUnload, json: #"{"enabled":true}"#)
        expect(scenario.receive(post, autoOn) == nil && !scenario.controls.busy, "auto-unload acknowledged synchronously")
        let lost = try scenario.post(.autoUnload(true), autoOff, route: .autoUnload, json: #"{"enabled":true}"#)
        let read = try require(scenario.receive(lost, nil), "read setting after lost acknowledgement")
        expect(read.body == nil && scenario.receive(read, autoOn) == nil, "read current setting only")
        expect(scenario.controls.message?.contains("unknown") == true &&
               scenario.controls.message?.contains("is on") == true, "separate outcome and observed setting")
    }
}
