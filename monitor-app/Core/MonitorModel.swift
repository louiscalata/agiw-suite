import Foundation
import Combine

struct Capture {
    let phase: Phase
    let evidence: Evidence?
    let now: TimeInterval

    var badge: Badge {
        switch phase {
        case .failed: return .failed
        case .launching, .binding, .starting, .retrying: return .starting
        case .degraded, .stopped: return .unknown
        case .observing: return evidence?.badge ?? .unknown
        }
    }
}

struct Display {
    private(set) var live = Capture(phase: .stopped, evidence: nil, now: 0)
    private(set) var paused: Capture?
    var shown: Capture { paused ?? live }

    mutating func update(_ phase: Phase, snapshot: Snapshot?, now: TimeInterval) {
        let evidence = phase == .observing ? snapshot.map { Evidence(snapshot: $0, now: now) } : nil
        live = Capture(phase: phase, evidence: evidence, now: now)
    }

    mutating func togglePause() {
        paused = paused == nil ? live : nil
    }
}

@MainActor
final class MonitorModel: ObservableObject {
    @Published private(set) var display = Display()
    @Published private(set) var controls = Controls()
    @Published private(set) var pages = Pages()
    @Published private(set) var disconnected = [String]()
    @Published private(set) var controlNotice: String?
    private var sessions = Set<String>()
    private let plan: @Sendable () throws -> LaunchPlan
    private var supervisor: Supervisor
    private let now: () -> TimeInterval
    private let spawn: ObserverProcess.Spawn
    private let send: ObserverClient.Transport
    private let wait: @Sendable (Double) async throws -> Void
    private var child: ObserverProcess.Handle?
    var configurationHelper: Process?
    private let retirement = DispatchGroup()
    private var preparation: DispatchWorkItem?
    private(set) var ownerActionsOpen = false
    private var client: ObserverClient?
    private var snapshot: Snapshot?
    private var heartbeat: Task<Void, Never>?
    private var poll: Task<Void, Never>?
    private var control: Task<Void, Never>?
    private var pageTasks: [Route: Task<Void, Never>] = [:]
    private var visible: SectionID?
    private var nextSuite: TimeInterval = 0
    private var tuningAttempts = 0
    var generation: UInt64 { supervisor.generation }
    var paused: Bool { display.paused != nil }

    init(plan: @escaping @Sendable () throws -> LaunchPlan,
         now: @escaping () -> TimeInterval = { Date().timeIntervalSince1970 },
         clock: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
         spawn: @escaping ObserverProcess.Spawn = { try ObserverProcess.start($0, generation: $1, receive: $2) },
         send: @escaping ObserverClient.Transport = { try await ObserverClient.transfer($0, generation: $1) },
         wait: @escaping @Sendable (Double) async throws -> Void = { try await Task.sleep(for: .seconds($0)) }) {
        self.spawn = spawn
        self.send = send
        self.wait = wait
        self.plan = plan
        self.now = now
        supervisor = Supervisor(clock: clock)
    }

    func start() { execute(supervisor.start()) }
    func quit() {
        if let helper = configurationHelper, helper.isRunning { helper.terminate() }
        configurationHelper = nil
        execute(supervisor.quit())
    }

    func togglePause() {
        cancelReview()
        display.togglePause()
        if paused {
            stopPages()
        } else {
            trackSessions()
            refresh()
        }
    }

    func dismissDisconnected(_ id: String) {
        disconnected.removeAll { $0 == id }
    }

    // web/monitor-tabs.mjs: function retainSession(previous)
    private func trackSessions() {
        guard !paused, let evidence = display.live.evidence, evidence.fullFresh else { return }
        let current = Set(evidence.workloads.map(\.id))
        disconnected.removeAll { current.contains($0) }
        disconnected.append(contentsOf: sessions.subtracting(current).sorted())
        sessions = current
    }

    private func execute(_ command: Supervisor.Command) {
        let id = generation
        switch command {
        case .launch:
            let work = DispatchWorkItem { @Sendable [weak self, plan] in
                let result = Result { try plan() }
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.generation == id else { return }
                    self.preparation = nil
                    self.launch(id, result)
                }
            }
            preparation = work
            retirement.notify(queue: .global(qos: .userInitiated), work: work)
        case .connect(let port):
            guard let child else { return }
            do {
                client = try ObserverClient(port: port, generation: id, capability: child.capability, send: send)
                schedule(id)
                refresh()
                execute(supervisor.tick(id))
            } catch { execute(supervisor.fail(id, LinkError.origin.rawValue)) }
        case .poll: requestSnapshot(id)
        case .retire:
            preparation?.cancel()
            preparation = nil
            heartbeat?.cancel()
            poll?.cancel()
            control?.cancel()
            controls.disconnect()
            stopPages()
            if !paused { pages = Pages() }
            ownerActionsOpen = false
            client = nil
            snapshot = nil
            if supervisor.phase == .stopped {
                retirement.wait()
                child?.stop()
            } else if let child {
                DispatchQueue.global(qos: .userInitiated).async(group: retirement, execute: child.stop)
            }
            child = nil
            if case .retrying = supervisor.phase { schedule(id) }
        case .none: break
        }
        display.update(supervisor.phase, snapshot: snapshot, now: now())
    }

    private func schedule(_ id: UInt64) {
        heartbeat?.cancel()
        heartbeat = Task { [weak self, wait] in
            while !Task.isCancelled {
                do { try await wait(1) } catch { return }
                guard let self, self.generation == id else { return }
                self.execute(self.supervisor.tick(id))
                guard self.generation == id else { return }
                if self.visible == .suite, !self.paused, self.now() >= self.nextSuite {
                    self.load(.suite)
                }
                if self.visible == .evaluation, !self.paused, self.tuningAttempts < 10,
                   case .value(let page) = self.pages.evaluation, page.dataset.pending {
                    self.load(.tuning)
                }
            }
        }
    }

    private func launch(_ id: UInt64, _ result: Result<LaunchPlan, Error>) {
        do {
            let plan = try result.get()
            ownerActionsOpen = plan.arguments.contains("--l2-open")
            let process = try spawn(plan, id) { [weak self] generation, event in
                self?.receive(generation, event)
            }
            child = process
            supervisor.launched(id, pid: process.pid)
            schedule(id)
            display.update(supervisor.phase, snapshot: snapshot, now: now())
        } catch let failure as ObserverProcess.InputFailure {
            child = failure.child
            execute(supervisor.fail(id, LaunchError.pipe.rawValue))
        } catch let failure as LaunchError {
            execute(supervisor.fail(id, failure.rawValue))
        } catch {
            execute(supervisor.fail(id, LaunchError.launch.rawValue))
        }
    }

    private func receive(_ id: UInt64, _ event: ObserverProcess.Event) {
        guard id == generation else { return }
        switch event {
        case .stdout(let data): execute(supervisor.stdout(id, data))
        case .exited(let status): execute(supervisor.lost(id, "Observer exited with status \(status)."))
        case .bindFailed:
            guard supervisor.phase == .binding else { return }
            execute(supervisor.lost(id, "The observer could not bind to loopback."))
        }
    }

    // web/monitor-store.mjs: function createMonitorStore(options = {})
    private func requestSnapshot(_ id: UInt64) {
        guard let client, client.generation == id else { return }
        poll = Task { [weak self] in
            guard self?.generation == id, !Task.isCancelled else { return }
            do {
                let reply = try await client.read(.snapshot)
                guard let self, id == self.generation, !Task.isCancelled else { return }
                guard reply.status == 200 else {
                    self.reject(id, reply, "Snapshot returned HTTP \(reply.status).")
                    return
                }
                let sample = try Snapshot.decode(reply.data)
                let time = self.now()
                self.snapshot = sample
                self.supervisor.accepted(id, current: Evidence(snapshot: sample, now: time).fullFresh)
                self.display.update(self.supervisor.phase, snapshot: sample, now: time)
                self.trackSessions()
            } catch {
                guard let self, id == self.generation, !Task.isCancelled else { return }
                if case LinkError.generation = error {
                    self.supervisor.discardPoll(id)
                } else if case SnapshotError.unsupportedSchema = error {
                    self.execute(self.supervisor.fail(id, "Unsupported snapshot schema. Reinstall a matching observer."))
                } else if case SnapshotError.invalidIdentity = error {
                    self.reject(id, nil, "Duplicate or invalid fleet identity.")
                } else {
                    self.reject(id, nil, (error as? LinkError)?.rawValue ?? "Invalid snapshot fields.")
                }
            }
        }
    }

    private func reject(_ id: UInt64, _ reply: Reply?, _ reason: String) {
        cancelReview()
        execute(supervisor.rejected(id, reply: reply, reason: reason))
    }

    func review(_ action: ControlAction) {
        guard !paused, supervisor.phase == .observing, let snapshot else {
            controlNotice = "Resume the display and wait for a current observation before reviewing."
            return
        }
        controlNotice = nil
        submit(controls.begin(action, snapshot: snapshot, generation: generation, now: now(), l2Open: ownerActionsOpen))
    }

    func cancelReview() {
        controls.cancel()
        if !controls.busy {
            control?.cancel()
            control = nil
        }
    }

    func confirm(_ review: ControlReview) {
        guard !paused, supervisor.phase == .observing, let snapshot else {
            cancelReview()
            return
        }
        submit(controls.confirm(review, snapshot: snapshot, generation: generation, now: now()))
    }

    private func submit(_ request: ControlRequest?) {
        guard let request, let client, request.generation == client.generation else { return }
        control = Task { [weak self, wait] in
            if request.delay > 0 {
                do { try await wait(request.delay) } catch { return }
            }
            guard !Task.isCancelled, self?.generation == request.generation else { return }
            if request.body != nil {
                guard let self, self.controls.canSend(request, snapshot: self.snapshot, now: self.now(),
                                                      live: !self.paused && self.supervisor.phase == .observing)
                else { return }
            }
            let reply = try? await client.read(request.route, body: request.body)
            guard let self, self.generation == request.generation, !Task.isCancelled else { return }
            let next = self.controls.receive(reply, for: request, snapshot: self.snapshot,
                                             generation: self.generation, now: self.now())
            if !self.controls.busy { self.refresh() }
            self.submit(next)
        }
    }

    func show(_ section: SectionID?) {
        guard section != visible else { return }
        cancelReview()
        visible = section
        refresh()
    }

    private func stopPages() {
        for task in pageTasks.values { task.cancel() }
        pageTasks.removeAll()
    }

    func refresh() {
        stopPages()
        guard let visible, !paused else { return }
        pages = Pages()
        tuningAttempts = 0
        for route in visible.routes { load(route) }
    }

    private func load(_ route: Route) {
        guard pageTasks[route] == nil, let client else { return }
        if route == .suite { nextSuite = now() + 3 }
        if route == .tuning { tuningAttempts += 1 }
        pageTasks[route] = Task { [weak self] in
            guard self?.generation == client.generation, !Task.isCancelled else { return }
            let result: Result<Reply, LinkError>
            do { result = .success(try await client.read(route)) }
            catch { result = .failure(error as? LinkError ?? .unavailable) }
            guard let self, !Task.isCancelled, client.generation == self.generation else { return }
            self.pageTasks[route] = nil
            self.pages.apply(result, to: route)
        }
    }
}
