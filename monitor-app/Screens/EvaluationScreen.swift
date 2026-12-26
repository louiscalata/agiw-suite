import SwiftUI

struct EvaluationScreen: View {
    let evaluation: Page<EvaluationPage>
    let jobs: Page<JobsPage>
    @Binding var selection: String?
    let refresh: () -> Void

    var body: some View {
        EvaluationLayout(evaluation: evaluation, jobs: jobs, selection: $selection, refresh: refresh)
    }
}

private struct EvaluationLayout: View {
    let evaluation: Page<EvaluationPage>
    let jobs: Page<JobsPage>
    @Binding var selection: String?
    let refresh: () -> Void
    @Environment(\.textScale) private var scale

    private struct Choice: Identifiable {
        let id, label, value, spoken: String
        var note: String? = nil
        var interval: String? = nil
    }

    private struct RankGroup: Identifiable {
        let id, title: String
        let scores: [EvaluationPage.Score]
        let notes: [String]
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Jaryo.section) {
                Text(lead)
                    .font(Jaryo.font(.body, scale: scale))
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityLabel(lead)
                evaluationBody
                jobsBody
                if let id = selection { selected(id) }
            }
        }
    }

    private var lead: String {
        switch evaluation {
        case .loading:
            return "What was measured, saved and activated is not yet known."
        case .failed:
            return "What was measured, saved and activated could not be read."
        case .value(let page):
            guard let records = page.records else { return "Measured, saved and activated results are unknown." }
            return [measured(records), ranked(records), saved(records), activated(records)].joined(separator: " ")
        }
    }

    @ViewBuilder private var evaluationBody: some View {
        switch evaluation {
        case .loading:
            Treatment.loading("Waiting for the evaluation page.")
        case .failed(let reason):
            Treatment.failed(reason, retry: refresh)
        case .value(let page):
            if let records = page.records {
                datasetBlock(page.dataset)
                screeningBlock(records)
                rankingBlock(records)
                policyBlock(records)
                activationBlock(records)
            } else {
                unknownEvaluation(page.dataset.reason)
            }
        }
    }

    @ViewBuilder private func unknownEvaluation(_ reason: String?) -> some View {
        let detail = reason ?? "The evaluation dataset is unknown."
        StatusLabel(title: "Unknown", detail: "Dataset. \(detail)")
        StatusLabel(title: "Unknown", detail: "Screening was not measured.")
        StatusLabel(title: "Unknown", detail: "Comparable rankings were not measured.")
        StatusLabel(title: "Unknown", detail: "Saved policy was not measured.")
        StatusLabel(title: "Unknown", detail: "Activation was not measured.")
    }

    private func datasetBlock(_ dataset: EvaluationPage.Dataset) -> some View {
        let pending = dataset.pending ? "Dataset ingestion is pending." : "Dataset ingestion is not pending."
        return VStack(alignment: .leading, spacing: Jaryo.gap) {
            StatusLabel(title: word(dataset.status), detail: ["Dataset.", pending, dataset.reason].compactMap { $0 }.joined(separator: " "))
            LedgerRow(label: "As of", value: dataset.asOf)
            LedgerRow(label: "Ingested", value: dataset.ingestedAt)
        }
    }

    @ViewBuilder private func screeningBlock(_ records: EvaluationPage.Records) -> some View {
        let views = records.rankings.fastCheck.hardwareViews
        if views.isEmpty {
            Treatment.empty("No screening", "No hardware screening views are recorded. \(pendingSentence(records))")
        } else {
            let hardware = Dictionary(grouping: views, by: \.screenID)
            let ids = hardware.keys.sorted { $0.lexicographicallyPrecedes($1) }
            StatusLabel(title: screeningTitle(views), detail: screeningDetail(records))
            ForEach(ids, id: \.self) { id in
                if let matches = hardware[id], let view = matches.first {
                    if matches.count > 1 {
                        StatusLabel(title: "Ambiguous", detail: "\(matches.count) hardware views share the same plan, observation and record IDs.")
                    }
                    LedgerRow(label: "Hardware", value: matches.map { $0.hardware.machineLabel ?? "Unknown" }.joined(separator: "\n"))
                    LedgerRow(label: "Plan", value: view.planID)
                    LedgerRow(label: "Screened", value: view.asOf)
                }
            }
            choices(recordChoices(records))
        }
    }

    @ViewBuilder private func rankingBlock(_ records: EvaluationPage.Records) -> some View {
        let rankedGroups = groups(records)
        let notes = rankedGroups.flatMap(\.notes).joined(separator: " ")
        if rankedGroups.allSatisfy({ $0.scores.isEmpty }) && records.pending.isEmpty {
            Treatment.empty("No comparable rankings", [records.crossClassNote, notes].filter { !$0.isEmpty }.joined(separator: " "))
        } else {
            let title = records.pending.isEmpty ? "Computed" : (rankedGroups.allSatisfy { $0.scores.isEmpty } ? "Pending" : "Partial")
            StatusLabel(title: title, detail: ["Comparable rankings.", records.crossClassNote, notes, pendingRunNote(records)].filter { !$0.isEmpty }.joined(separator: " "))
            ForEach(rankedGroups) { group in
                LedgerRow(label: group.title, value: groupValue(group))
            }
            choices(scoreChoices(records))
        }
    }

    private func policyBlock(_ records: EvaluationPage.Records) -> some View {
        let seen = Set(groups(records).flatMap(\.scores).map(\.runID))
        return VStack(alignment: .leading, spacing: Jaryo.gap) {
            StatusLabel(title: policyTitle(records), detail: policyDetail(records))
            ForEach(records.recommendation.routes.keys.sorted(), id: \.self) { key in
                LedgerRow(label: "Recommendation \(key)", value: records.recommendation.routes[key].map { statusText($0.status) })
            }
            ForEach(records.policy.routes.keys.sorted(), id: \.self) { key in
                LedgerRow(label: "Policy \(key)", value: records.policy.routes[key]?.model ?? "Unknown")
                LedgerRow(label: "Policy \(key) status", value: records.policy.routes[key].map { statusText($0.status) })
                LedgerRow(label: "Policy \(key) confidence", value: records.policy.routes[key]?.confidence.map(word) ?? "Unknown")
            }
            choices(policyChoices(records, seen: seen))
        }
    }

    private func activationBlock(_ records: EvaluationPage.Records) -> some View {
        let activation = records.runtimeActivation
        let sourceID = isUnknown(activation.status) ? nil : activation.sourceRunID
        let source = sourceID.map { "Source run \($0)." } ?? "Source run was not measured."
        return VStack(alignment: .leading, spacing: Jaryo.gap) {
            StatusLabel(title: word(activation.status), detail: "Activation. Recorded status \(activation.status). \(source)")
            LedgerRow(label: "Source run", value: sourceID)
        }
    }

    @ViewBuilder private var jobsBody: some View {
        switch jobs {
        case .loading:
            Treatment.loading("Waiting for check jobs.")
        case .failed(let reason):
            Treatment.failed(reason, retry: refresh)
        case .value(let page):
            if page.status != "ok" {
                Treatment.unknown(page.reason ?? "Check jobs are unknown.")
            } else if page.jobs.isEmpty {
                Treatment.empty("No check jobs", "Verified empty job list. Gate \(word(page.gate)). Jobs are read only.")
            } else {
                StatusLabel(title: word(page.gate), detail: "Gate \(word(page.gate)). Read-only jobs.")
                LedgerRow(label: "Owner", value: page.owner ? "Yes" : "No")
                LedgerRow(label: "Running job", value: page.active ?? "None")
                choices(page.jobs.filter { !$0.jobID.isEmpty }.map(jobChoice))
            }
        }
    }

    @ViewBuilder private func choices(_ rows: [Choice]) -> some View {
        ForEach(rows) { choice in
            select(choice)
        }
    }

    @ViewBuilder private func select(_ choice: Choice) -> some View {
        let chosen = selection == choice.id
        VStack(alignment: .leading, spacing: 4) {
            Button(action: { selection = chosen ? nil : choice.id }) {
                let id = Text(verbatim: choice.id).font(Jaryo.font(.body, scale: scale, figures: true))
                Text("\(chosen ? "Selected" : "Select") \(id) \(choice.label)")
                    .multilineTextAlignment(.leading)
                    .lineLimit(nil)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .buttonStyle(.bordered)
            .accessibilityLabel((chosen ? "Selected. " : "Select. ") + choice.spoken)
            LedgerRow(label: choice.label, value: choice.value)
            if let interval = choice.interval { LedgerRow(label: "Interval", value: interval) }
            if let note = choice.note {
                Text(note).font(Jaryo.font(.ui, scale: scale)).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    @ViewBuilder private func selected(_ id: String) -> some View {
        if let detail = currentChoices().first(where: { $0.id == id })?.spoken {
            StatusLabel(title: "Selected", detail: detail)
        } else {
            Treatment.unknown("This run, record or job is absent from the current pages.")
        }
        Button("Clear selection") { selection = nil }
    }

    private func measured(_ records: EvaluationPage.Records) -> String {
        let views = records.rankings.fastCheck.hardwareViews
        let rows = views.flatMap(\.rows)
        if views.isEmpty { return "Screening is empty." }
        if rows.isEmpty { return "Screening recorded no scores." }
        let listed = rows.map { row in
            "\(row.normalizedScore.formatted()) score for \(row.model), \(row.finalist ? "finalist" : "not a finalist"), \(word(row.verdict)), full run \(word(row.fullRun))"
        }.joined(separator: "; ")
        return "Screening measured \(listed)."
    }

    private func ranked(_ records: EvaluationPage.Records) -> String {
        let scores = groups(records).flatMap(\.scores).filter { $0.status == "COMPUTED" }
        if scores.isEmpty { return "Recorded rankings have no computed scores." }
        return "Recorded rankings include \(scores.map { "\($0.mean.formatted()) ECI for \($0.model)" }.joined(separator: "; ")), within separate classes."
    }

    private func saved(_ records: EvaluationPage.Records) -> String {
        if let failure = records.policy.readFailure { return failure }
        guard let origin = records.policy.origin else {
            return records.policy.routes.isEmpty ? "Saved policy is unconfigured." : "Saved policy origin is unknown."
        }
        if records.policy.routes.isEmpty { return "Saved policy from \(word(origin)) is empty." }
        let names = records.policy.routes.values.compactMap(\.model).sorted()
        let named = names.isEmpty ? "No model is named." : "Saved policy names \(names.joined(separator: ", "))."
        let provisional = records.policy.routes.values.contains { $0.status == "PROVISIONAL" } ? " and provisional" : ""
        return "Policy origin is \(word(origin))\(provisional). \(named)"
    }

    private func activated(_ records: EvaluationPage.Records) -> String {
        records.runtimeActivation.status == "NOT_APPLIED" ? "Activation is not applied." : "Activation is \(word(records.runtimeActivation.status))."
    }

    private func screeningTitle(_ views: [EvaluationPage.Screening]) -> String {
        let rows = views.flatMap(\.rows)
        if rows.isEmpty { return views.allSatisfy { $0.pending.isEmpty } ? "Empty" : "Pending" }
        let verdicts = Set(rows.map(\.verdict))
        if verdicts.count == 1, let verdict = verdicts.first { return word(verdict) }
        return "Recorded"
    }

    private func screeningDetail(_ records: EvaluationPage.Records) -> String {
        let notes = records.rankings.fastCheck.hardwareViews.map(\.note)
        return (["Screening."] + notes + [records.rejectedFastChecksNote, pendingSentence(records)]).compactMap { $0 }.joined(separator: " ")
    }

    private func pendingSentence(_ records: EvaluationPage.Records) -> String {
        let pending = shownPending(records)
        let shown = pending.checks.count + pending.runs.count
        if pending.hidden > 0 { return "Pending validation shows 10 records. \(pending.hidden) were not listed." }
        if shown == 0 { return "No pending validation." }
        return shown == 1 ? "Pending validation shows 1 record, at most 10." : "Pending validation shows \(shown) records, at most 10."
    }

    private func shownPending(_ records: EvaluationPage.Records) -> (checks: [EvaluationPage.PendingCheck], runs: [EvaluationPage.PendingRun], hidden: Int) {
        let checks = records.rankings.fastCheck.hardwareViews.flatMap(\.pending)
        let shownChecks = Array(checks.prefix(10))
        let shownRuns = Array(records.pending.prefix(max(0, 10 - shownChecks.count)))
        return (shownChecks, shownRuns, checks.count + records.pending.count - shownChecks.count - shownRuns.count)
    }

    private func pendingRunNote(_ records: EvaluationPage.Records) -> String {
        guard !records.pending.isEmpty else { return "" }
        let shown = shownPending(records).runs
        let groups = Dictionary(grouping: shown) { [$0.model, $0.status, $0.reason] }
        var lines = groups.values.compactMap { runs -> String? in
            guard let run = runs.first else { return nil }
            let count = runs.count > 1 ? " (\(runs.count) runs)" : ""
            return ["\(run.model)\(count), \(statusText(run.status)).", run.reason].compactMap { $0 }.joined(separator: " ")
        }.sorted()
        let omitted = records.pending.count - shown.count
        if omitted > 0 { lines.append("\(omitted) pending \(omitted == 1 ? "run" : "runs") omitted.") }
        return (["Pending validation."] + lines).joined(separator: " ")
    }

    private func policyTitle(_ records: EvaluationPage.Records) -> String {
        if records.policy.readFailure != nil { return "Unreadable" }
        guard let origin = records.policy.origin else {
            return records.policy.routes.isEmpty ? "Unconfigured" : "Unknown"
        }
        return records.policy.routes.isEmpty ? "Empty" : word(origin)
    }

    private func policyDetail(_ records: EvaluationPage.Records) -> String {
        if let failure = records.policy.readFailure { return failure }
        let recommendation = records.recommendation.routes.isEmpty
            ? "Recommendation routes are empty."
            : records.recommendation.routes.keys.sorted().map { key in
                "Recommendation \(key) is \(word(records.recommendation.routes[key]?.status ?? "unknown"))."
            }.joined(separator: " ")
        let basis = records.policy.routes.keys.sorted().compactMap { key in
            records.policy.routes[key]?.basis.map { "\(key) basis: \($0)." }
        }.joined(separator: " ")
        let origin = records.policy.origin.map { "Origin \($0)." } ?? "Origin unknown."
        return ["Saved policy.", origin, recommendation, basis].filter { !$0.isEmpty }.joined(separator: " ")
    }

    private func groups(_ records: EvaluationPage.Records) -> [RankGroup] {
        [
            RankGroup(id: "baseline", title: "Baseline protocol", scores: records.rankings.baselineProtocol.eci, notes: records.rankings.baselineProtocol.notes),
            RankGroup(id: "pipeline", title: "Pipeline configured", scores: records.rankings.pipelineConfigured.eci, notes: records.rankings.pipelineConfigured.notes),
            RankGroup(id: "published", title: "Published reference", scores: records.rankings.publishedReference.eci, notes: records.rankings.publishedReference.notes),
            RankGroup(id: "unclassified", title: "Unclassified", scores: records.rankings.unclassified.eci, notes: records.rankings.unclassified.notes)
        ]
    }

    private func groupValue(_ group: RankGroup) -> String {
        guard group.scores.count == 1, let score = group.scores.first else {
            return group.scores.isEmpty ? "Empty" : "\(group.scores.count) scores"
        }
        return "\(score.mean.formatted()) ECI"
    }

    private func recordChoices(_ records: EvaluationPage.Records) -> [Choice] {
        var rows: [Choice] = []
        var seen = Set<String>()
        for view in records.rankings.fastCheck.hardwareViews {
            for row in view.rows where !row.recordID.isEmpty && seen.insert(row.recordID).inserted {
                let kind = row.finalist ? "finalist" : "not a finalist"
                rows.append(Choice(
                    id: "record:\(row.recordID)", label: row.model, value: "\(row.normalizedScore.formatted()) score",
                    spoken: "Record \(row.recordID), \(row.model), \(row.normalizedScore.formatted()) score, \(kind), \(word(row.verdict)), full run \(word(row.fullRun)), interval \(intervalText(row.interval))",
                    note: "\(word(row.verdict)), \(kind), full run \(word(row.fullRun)). \(row.intervalBasis)",
                    interval: intervalText(row.interval)))
            }
        }
        for check in shownPending(records).checks where !check.recordID.isEmpty && seen.insert(check.recordID).inserted {
            rows.append(Choice(
                id: "record:\(check.recordID)", label: check.model, value: statusText(check.post),
                spoken: "Record \(check.recordID), \(check.model), pending validation, pre \(word(check.pre)), post \(word(check.post)), \(check.reason)",
                note: "Pending validation. Pre \(word(check.pre)). \(check.reason)"))
        }
        return rows
    }

    private func scoreChoices(_ records: EvaluationPage.Records) -> [Choice] {
        var rows: [Choice] = []
        var seen = Set<String>()
        for group in groups(records) {
            for score in group.scores where !score.runID.isEmpty && seen.insert(score.runID).inserted {
                let saved = records.policy.routes.keys.sorted().filter { records.policy.routes[$0]?.runID == score.runID }
                let savedNote = saved.isEmpty ? "" : " Saved route \(saved.joined(separator: ", "))."
                rows.append(Choice(
                    id: "run:\(score.runID)", label: score.model, value: "\(score.mean.formatted()) ECI",
                    spoken: "Run \(score.runID), \(score.model), \(group.title), \(statusText(score.status)), \(score.mean.formatted()) ECI, interval \(score.p05.formatted()) to \(score.p95.formatted()) ECI, latency \(quantity(score.latencySeconds, "s")), cost \(quantity(score.costUSD, "USD"))\(savedNote)",
                    note: "\(group.title). \(statusText(score.status)). Machine \(score.machine ?? "Unknown"). Latency \(quantity(score.latencySeconds, "s")). Cost \(quantity(score.costUSD, "USD")).\(savedNote)",
                    interval: "\(score.p05.formatted()) to \(score.p95.formatted()) ECI"))
            }
        }
        return rows
    }

    private func policyChoices(_ records: EvaluationPage.Records, seen: Set<String>) -> [Choice] {
        var rows: [Choice] = []
        var seen = seen
        func add(_ runID: String?, _ model: String?, _ status: String, _ kind: String) {
            guard let runID, !runID.isEmpty, seen.insert(runID).inserted else { return }
            let name = model ?? "Unknown"
            rows.append(Choice(id: "run:\(runID)", label: name, value: statusText(status), spoken: "\(kind) run \(runID), \(name), \(statusText(status))"))
        }
        for key in records.policy.routes.keys.sorted() {
            add(records.policy.routes[key]?.runID, records.policy.routes[key]?.model, records.policy.routes[key]?.status ?? "unknown", "Saved \(key)")
        }
        for key in records.recommendation.routes.keys.sorted() {
            add(records.recommendation.routes[key]?.runID, records.recommendation.routes[key]?.model, records.recommendation.routes[key]?.status ?? "unknown", "Recommendation \(key)")
        }
        add(records.runtimeActivation.sourceRunID, nil, records.runtimeActivation.status, "Activation")
        return rows
    }

    private func jobChoice(_ job: JobsPage.Job) -> Choice {
        let state = word(job.state)
        let result = job.result.map { "Result \($0.recordID)." } ?? "No result record."
        let reason = job.reason.map { " \($0)" } ?? ""
        return Choice(
            id: "job:\(job.jobID)", label: job.request.modelID,
            value: "\(state), attempt \(job.attempt). \(result)\(reason)",
            spoken: "Job \(job.jobID), \(state), attempt \(job.attempt), model \(job.request.modelID), target \(job.request.target), sample set \(job.request.sampleSet). \(result)\(reason)",
            note: "Target \(job.request.target). Sample set \(job.request.sampleSet).")
    }

    private func currentChoices() -> [Choice] {
        var rows: [Choice] = []
        if case .value(let page) = evaluation, let records = page.records {
            let scores = scoreChoices(records)
            rows += recordChoices(records) + scores
            rows += policyChoices(records, seen: Set(scores.map { String($0.id.dropFirst(4)) }))
        }
        if case .value(let page) = jobs, page.status == "ok" {
            rows += page.jobs.filter { !$0.jobID.isEmpty }.map(jobChoice)
        }
        return rows
    }

    private func intervalText(_ values: [Double]) -> String {
        guard values.count == 2 else { return "Unknown" }
        return "\(values[0].formatted()) to \(values[1].formatted()) score"
    }

    private func quantity(_ value: Double?, _ unit: String) -> String {
        value.map { "\($0.formatted()) \(unit)" } ?? "Not measured"
    }

    private func isUnknown(_ raw: String) -> Bool {
        raw.compare("unknown", options: .caseInsensitive) == .orderedSame
    }

    private func statusText(_ raw: String) -> String {
        let spoken = word(raw)
        return raw.contains("_") || raw.contains("-") ? "\(spoken) (\(raw))" : spoken
    }

    private func word(_ raw: String) -> String {
        let spaced = raw.replacingOccurrences(of: "_", with: " ").replacingOccurrences(of: "-", with: " ")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard let first = spaced.first else { return "Unknown" }
        return String(first).uppercased() + spaced.dropFirst().lowercased()
    }
}

private extension EvaluationPage.Screening {
    var screenID: [String] {
        let ids = rows.map(\.recordID) + pending.map(\.recordID)
        return [planID, asOf] + ids.filter { !$0.isEmpty }.sorted()
    }
}
