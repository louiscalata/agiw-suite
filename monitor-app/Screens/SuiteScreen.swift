import SwiftUI

struct SuiteScreen: View {
    let page: Page<SuitePage>
    let now: TimeInterval
    @Binding var selection: String?
    let refresh: () -> Void

    private enum Clock {
        case current, stale, unknown

        init(_ suite: SuitePage, now: TimeInterval) {
            if suite.isCurrent(at: now) { self = .current }
            else if Freshness.age(suite.generatedAt, at: now) == nil { self = .unknown }
            else { self = .stale }
        }

        var word: String {
            switch self {
            case .current: return "Current"
            case .stale: return "Stale"
            case .unknown: return "Unknown"
            }
        }
    }

    var body: some View {
        switch page {
        case .loading:
            Treatment.loading("Waiting for the suite page.")
        case .failed(let reason):
            Treatment.failed(reason, retry: refresh)
        case .value(let suite):
            loaded(suite, clock: Clock(suite, now: now))
        }
    }

    private func loaded(_ suite: SuitePage, clock: Clock) -> some View {
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            StatusLabel(title: routeTitle(suite, clock: clock), detail: routeDetail(suite, clock: clock))
            StatusLabel(title: limitTitle(suite, clock: clock), detail: limitDetail(suite, clock: clock))
            if clock == .stale {
                Treatment.stale(Date(timeIntervalSince1970: suite.generatedAt))
            } else if clock == .unknown {
                Treatment.unknown("The suite clock is missing or invalid.")
            }
            LedgerRow(label: "Generated", value: Date(timeIntervalSince1970: suite.generatedAt).formatted(date: .abbreviated, time: .standard))
            if let selected = selection, !suite.lanes.contains(where: { $0.id == selected }) {
                Treatment.unknown("The selected lane is absent from this suite page.")
            }
            List(selection: $selection) {
                tierBlock(suite, clock: clock)
                routeBlock(suite, clock: clock)
                if suite.lanes.isEmpty { emptyLanes(clock) }
                ForEach(suite.lanes) { lane in
                    laneRow(suite, lane, clock: clock)
                }
                errorBlock(suite, clock: clock)
            }
            .listStyle(.plain)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            if selection != nil {
                Button("Clear lane selection") { selection = nil }
            }
        }
    }

    private func laneRow(_ suite: SuitePage, _ lane: SuitePage.Lane, clock: Clock) -> some View {
        let errors = suite.errors.filter { $0.lane == lane.id }
        return LaneLedger(lane: lane, clock: clock, errors: errors)
            .tag(lane.id)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(spoken(lane, clock: clock, errors: errors))
            .accessibilityAddTraits(selection == lane.id ? .isSelected : [])
    }

    private func routeTitle(_ suite: SuitePage, clock: Clock) -> String {
        guard clock == .current else { return "Unknown" }
        return suite.pipeline.routes.isEmpty ? "Empty" : "Routed"
    }

    private func routeDetail(_ suite: SuitePage, clock: Clock) -> String {
        guard clock == .current else { return "Current route is not established." }
        guard let route = suite.pipeline.routes.last else { return "No route records in this suite page." }
        let extra = suite.pipeline.routes.count == 1 ? "" : " \(suite.pipeline.routes.count) records in this page."
        return "Latest record sent \(Copy.word(route.task)) to \(Copy.word(route.lane)) at tier \(route.tier). Outcome \(Copy.word(route.outcome)). At \(route.at).\(extra)"
    }

    private func limitTitle(_ suite: SuitePage, clock: Clock) -> String {
        guard clock == .current else { return "Unknown" }
        if suite.lanes.isEmpty { return "Empty" }
        if suite.lanes.contains(where: { $0.rateLimit?.limited == true }) { return "Limited" }
        if suite.lanes.allSatisfy({ $0.rateLimit?.limited == false }) { return "Unlimited" }
        return "Unknown"
    }

    private func limitDetail(_ suite: SuitePage, clock: Clock) -> String {
        guard clock == .current else { return "Current lane limits are not established." }
        guard !suite.lanes.isEmpty else { return "No lanes in this suite page." }
        let limited = suite.lanes.filter { $0.rateLimit?.limited == true }
        let unknown = suite.lanes.filter { $0.rateLimit?.limited == nil }
        var parts: [String] = []
        if limited.isEmpty && unknown.isEmpty { parts.append("No lane in this page is limited.") }
        if !limited.isEmpty { parts.append(limited.map(Copy.limitPhrase).joined(separator: "; ")) }
        if !unknown.isEmpty { parts.append("Unknown limits: \(unknown.map(\.label).joined(separator: ", ")).") }
        return parts.joined(separator: " ")
    }

    @ViewBuilder private func emptyLanes(_ clock: Clock) -> some View {
        if clock == .current {
            Treatment.empty("No lanes in this suite page", "Limits appear when the suite page lists lanes.")
        } else {
            Treatment.unknown("Lane limits are not established from this suite page.")
        }
    }

    private func tierBlock(_ suite: SuitePage, clock: Clock) -> some View {
        let order = suite.pipeline.order
        let labels = suite.pipeline.tierLabels
        return VStack(alignment: .leading, spacing: Jaryo.gap) {
            if order.isEmpty && labels.isEmpty {
                LedgerRow(label: "Tier order", value: clock == .current ? "None recorded" : "Unknown")
            } else if clock != .current {
                LedgerRow(label: "Tier order", value: clock.word)
            }
            ForEach(Array(order.enumerated()), id: \.offset) { index, ids in
                LedgerRow(label: tierLabel(suite, index, clock: clock), value: tierValue(suite, ids))
            }
            if labels.count > order.count {
                ForEach(order.count..<labels.count, id: \.self) { index in
                    LedgerRow(label: tierLabel(suite, index, clock: clock), value: "Unknown")
                }
            }
        }
    }

    private func tierLabel(_ suite: SuitePage, _ index: Int, clock: Clock) -> String {
        let name: String
        if suite.pipeline.tierLabels.indices.contains(index) {
            let label = suite.pipeline.tierLabels[index].trimmingCharacters(in: .whitespacesAndNewlines)
            name = label.isEmpty ? "Tier \(index + 1)" : label
        } else {
            name = "Tier \(index + 1)"
        }
        return clock == .current ? name : "Recorded \(name)"
    }

    private func tierValue(_ suite: SuitePage, _ ids: [String]) -> String {
        guard !ids.isEmpty else { return "Unknown" }
        let names = ids.map { id -> String in
            let name = suite.lanes.first { $0.id == id }?.label ?? id
            return name.isEmpty ? "Unknown" : name
        }.joined(separator: ", ")
        return "\(names). IDs \(ids.joined(separator: ", "))"
    }

    private func routeBlock(_ suite: SuitePage, clock: Clock) -> some View {
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            if suite.pipeline.routes.isEmpty {
                if clock == .current {
                    Treatment.empty("No route records in this suite page", "Route history appears after this page records a dispatch.")
                } else {
                    LedgerRow(label: "Route history", value: "Unknown")
                }
            } else if clock != .current {
                LedgerRow(label: "Route history", value: clock.word)
            }
            ForEach(Array(suite.pipeline.routes.enumerated()), id: \.offset) { index, route in
                LedgerRow(label: clock == .current ? "Route \(index + 1)" : "Recorded route \(index + 1)", value: routeValue(suite, route))
                LedgerRow(label: "Escalated from", value: Copy.word(route.escalatedFrom))
            }
        }
    }

    private func routeValue(_ suite: SuitePage, _ route: SuitePage.RouteRecord) -> String {
        let label = suite.lanes.first { $0.id == route.lane }?.label ?? "Unknown"
        return "\(Copy.word(route.task)) to \(route.lane) (\(label)), tier \(route.tier), \(Copy.word(route.outcome)), \(route.at)"
    }

    @ViewBuilder private func errorBlock(_ suite: SuitePage, clock: Clock) -> some View {
        let known = Set(suite.lanes.map(\.id))
        let other = suite.errors.filter { !known.contains($0.lane) }
        if suite.errors.isEmpty {
            if clock == .current {
                Treatment.empty("No collector errors in this suite page", "Errors appear when a suite collector reports a failure.")
            } else {
                LedgerRow(label: "Collector errors", value: "Unknown")
            }
        }
        ForEach(Array(other.enumerated()), id: \.offset) { _, error in
            LedgerRow(label: clock == .current ? "Collector error for \(error.lane)" : "Recorded collector error for \(error.lane)", value: Copy.word(error.error))
        }
    }

    private func spoken(_ lane: SuitePage.Lane, clock: Clock, errors: [SuitePage.CollectorError]) -> String {
        let picked = selection == lane.id ? "selected" : "not selected"
        let state = Copy.state(lane.state)
        let limit = Copy.limit(lane.rateLimit)
        let slots = Copy.slots(lane.metrics) ?? "Not measured"
        let queue = Copy.measure(lane.metrics?.queue, "requests") ?? "Not measured"
        let retry = Copy.retry(lane.rateLimit?.retryAfterSeconds) ?? "Not measured"
        let kind = clock == .current ? "current" : "recorded"
        let timing = clock == .current ? "current" : clock.word
        let errorText = errors.isEmpty
            ? (clock == .current ? "current collector errors none recorded" : "current collector errors unknown")
            : "\(kind) collector error " + errors.map { Copy.word($0.error) }.joined(separator: ", ")
        return "\(Copy.word(lane.label)), \(picked), \(timing), \(kind) tier \(lane.tier), \(kind) state \(state), \(kind) limit \(limit), \(kind) slots \(slots), \(kind) queue \(queue), \(kind) retry interval \(retry), \(errorText)"
    }

    private struct LaneLedger: View {
        let lane: SuitePage.Lane
        let clock: Clock
        let errors: [SuitePage.CollectorError]

        var body: some View {
            VStack(alignment: .leading, spacing: Jaryo.gap) {
                LedgerRow(label: "Lane ID", value: lane.id)
                LedgerRow(label: "Lane", value: Copy.word(lane.label))
                LedgerRow(label: clock == .current ? "State" : "Recorded state", value: Copy.state(lane.state))
                if clock != .current { LedgerRow(label: "State", value: clock.word) }
                LedgerRow(label: "Reason", value: Copy.word(lane.reason))
                LedgerRow(label: "Model", value: Copy.word(lane.model))
                LedgerRow(label: clock == .current ? "Tier" : "Recorded tier", value: "\(lane.tier)")
                LedgerRow(label: "Observed", value: lane.observedAt ?? "Unknown")
                LedgerRow(label: "Reported age", value: lane.ageSeconds.map { "\($0.formatted()) s" })
                metrics
                LedgerRow(label: "Rate limit", value: clock == .current ? Copy.limit(lane.rateLimit) : clock.word)
                if clock != .current { LedgerRow(label: "Recorded rate limit", value: Copy.limit(lane.rateLimit)) }
                LedgerRow(label: clock == .current ? "Retry interval" : "Recorded retry interval", value: Copy.retry(lane.rateLimit?.retryAfterSeconds))
                LedgerRow(label: "Limit observed", value: lane.rateLimit?.observedAt ?? "Unknown")
                LedgerRow(label: "Resets", value: lane.rateLimit?.resetsAt ?? "Unknown")
                LedgerRow(label: clock == .current ? "Limit used" : "Recorded limit used", value: Copy.percent(lane.rateLimit?.usedPercent))
                usage
                calls
                ForEach(Array(errors.enumerated()), id: \.offset) { _, error in
                    LedgerRow(label: clock == .current ? "Collector error" : "Recorded collector error", value: Copy.word(error.error))
                }
            }
        }

        @ViewBuilder private var metrics: some View {
            if let metrics = lane.metrics {
                let prefix = clock == .current ? "" : "Recorded "
                LedgerRow(label: "\(prefix)Slots", value: Copy.slots(metrics))
                LedgerRow(label: "\(prefix)Rate", value: Copy.measure(metrics.tokensPerSecond, "tokens/s"))
                LedgerRow(label: "\(prefix)Queue", value: Copy.measure(metrics.queue, "requests"))
                LedgerRow(label: "\(prefix)Requests", value: Copy.measure(metrics.requests, "requests"))
                LedgerRow(label: "\(prefix)Errors", value: Copy.measure(metrics.errors, "errors"))
                LedgerRow(label: "\(prefix)P95 latency", value: Copy.measure(metrics.p95LatencySeconds, "s"))
            } else {
                LedgerRow(label: "Metrics", value: nil)
            }
        }

        @ViewBuilder private var usage: some View {
            if let usage = lane.usage {
                let prefix = clock == .current ? "" : "Recorded "
                LedgerRow(label: "\(prefix)Runs started in 24 h", value: usage.runsStarted24h.map { "\($0) runs" })
                LedgerRow(label: "\(prefix)Calls in 24 h", value: usage.calls24h.map { "\($0) calls" })
                LedgerRow(label: "\(prefix)Usage", value: Copy.percent(usage.usedPercent))
            } else {
                LedgerRow(label: "Usage", value: nil)
            }
        }

        @ViewBuilder private var calls: some View {
            if lane.recent.isEmpty {
                LedgerRow(label: "Recent calls", value: clock == .current ? "None recorded" : "Unknown")
            } else {
                ForEach(Array(lane.recent.enumerated()), id: \.offset) { index, call in
                    LedgerRow(label: clock == .current ? "Recent call \(index + 1)" : "Recorded call \(index + 1)", value: Copy.call(call))
                }
            }
        }
    }

    private enum Copy {
        static func word(_ text: String?) -> String {
            guard let text else { return "Unknown" }
            let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? "Unknown" : trimmed
        }

        static func state(_ state: String) -> String {
            let trimmed = state.replacingOccurrences(of: "_", with: " ").trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? "Unknown" : trimmed.capitalized
        }

        static func measure(_ value: Double?, _ unit: String) -> String? {
            guard let value, value.isFinite, value >= 0 else { return nil }
            return "\(value.formatted()) \(unit)"
        }

        static func percent(_ value: Double?) -> String? {
            measure(value, "%")
        }

        static func retry(_ value: TimeInterval?) -> String? {
            measure(value, "s")
        }

        static func slots(_ metrics: SuitePage.Metrics?) -> String? {
            guard let busy = metrics?.slotsBusy, let total = metrics?.slotsTotal,
                  busy.isFinite, total.isFinite, busy >= 0, total >= 0, busy <= total else { return nil }
            return "\(busy.formatted()) of \(total.formatted()) slots"
        }

        static func limit(_ rate: SuitePage.RateLimit?) -> String {
            guard let limited = rate?.limited else { return "Unknown" }
            return limited ? "Limited" : "Unlimited"
        }

        static func limitPhrase(_ lane: SuitePage.Lane) -> String {
            let slots = slots(lane.metrics) ?? "Not measured"
            let queue = measure(lane.metrics?.queue, "requests") ?? "Not measured"
            let retry = retry(lane.rateLimit?.retryAfterSeconds) ?? "Not measured"
            return "\(lane.label): slots \(slots); queue \(queue); retry \(retry)"
        }

        static func call(_ call: SuitePage.Call) -> String {
            let duration = call.durationSeconds.flatMap { measure($0, "s") } ?? "Not measured"
            return "\(word(call.task)), \(word(call.outcome)), \(duration), \(word(call.at))"
        }
    }
}
