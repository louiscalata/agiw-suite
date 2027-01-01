use super::{noise, Rng};
use agiw_orchestrator_mcp::civil_time::from_unix_seconds;
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Float, Null};

const RUN: &str = "case-01";
const VALIDATED: &str = "RESPONSE_VALIDATED";
const FINISHED: f64 = 1_700_000_000.125;
const NOW: Value = Float(FINISHED + 0.0625);
type Case = (&'static str, Vec<Value>);

// activity.py: def _verified_stage_call(backend, role, parent_run_id, common_candidate)
pub(super) fn backend(run_id: &str) -> Value {
    let candidate = Value::string("c".repeat(64));
    let mut stages = Value::object(vec![]);
    let mut retained = Value::object(vec![]);
    let mut prepare = Value::object(vec![]);
    let mut selection = Value::object(vec![]);
    for (role, stage, key, fingerprint) in [
        ("author", "draft", "taskFingerprint", "a"),
        ("reviewer", "review", "reviewTaskFingerprint", "b"),
    ] {
        let model = Value::string(format!("local/{role}:v1.0+q4"));
        let task = Value::string(fingerprint.repeat(64));
        let name = format!("{run_id}.{stage}");
        let binding = Value::object(vec![
            ("runId", Value::string(format!("opencode.advisory:{name}"))),
            ("taskFingerprint", task.clone()),
            ("candidateFingerprint", candidate.clone()),
        ]);
        prepare.set(key, task);
        selection.set(format!("{role}Model"), model.clone());
        let mut receipt = binding.clone();
        receipt.set("operation", Value::string(stage));
        receipt.set("status", Value::string(VALIDATED));
        receipt.set("requestedModel", model.clone());
        receipt.set("reportedModel", model);
        receipt.set("requestSha256", Value::string("1".repeat(64)));
        receipt.set("responseSha256", Value::string("2".repeat(64)));
        receipt.set("contentSha256", Value::string("3".repeat(64)));
        receipt.set("resultCandidateFingerprint", candidate.clone());
        receipt.set("elapsedMs", Value::integer(17));
        receipt.set("lifecycle", Value::object(vec![("settled", Bool(true))]));
        receipt.set(
            "usage",
            Value::object(vec![
                ("promptTokens", Value::integer(22)),
                ("completionTokens", Value::integer(5)),
                ("totalTokens", Value::integer(27)),
            ]),
        );
        retained.set(role, receipt.clone());
        let result = Value::object(vec![
            ("status", Value::string(VALIDATED)),
            ("runId", Value::string(name)),
            ("mode", Value::string(stage)),
            ("accepted", Bool(false)),
            ("advisoryOnly", Bool(true)),
            ("outputMode", Value::string("json_schema")),
            ("checks", Value::string("NOT_RUN")),
            ("tests", Value::string("NOT_RUN")),
            ("certification", Value::string("NOT_RUN")),
            ("candidateFingerprint", candidate.clone()),
            ("binding", binding),
            ("receipts", Array(vec![receipt])),
        ]);
        stages.set(
            stage,
            Value::object(vec![
                ("status", Value::string("RETURNED")),
                ("operation", Value::string("work")),
                ("recoveryRequired", Bool(false)),
                ("result", result),
            ]),
        );
    }
    stages.set("prepare", prepare);
    Value::object(vec![
        ("candidateFingerprint", candidate),
        ("selection", selection),
        ("stages", stages),
        ("roleEvidence", retained),
        (
            "reviewConsistency",
            Value::object(vec![
                ("status", Value::string("SUMMARY_MAY_REPORT_DEFECT")),
                ("rule", Value::string("review.v1")),
                ("evidence", Value::string("  first\n\tsecond\u{7f}  ")),
            ]),
        ),
    ])
}

// activity.py: def _completion_evidence(value)
fn completion(total: i128, verified: i128, code: &str, progress: &str) -> Value {
    let verdict = if verified == 0 {
        "UNVERIFIED"
    } else if total == verified {
        "VERIFIED"
    } else {
        "PARTIAL"
    };
    Value::object(vec![
        ("kind", Value::string("agiw.completion-evidence.v1")),
        ("verdict", Value::string(verdict)),
        ("code", Value::string(code)),
        ("criteriaTotal", Value::integer(total)),
        ("criteriaVerified", Value::integer(verified)),
        ("criteriaUnassessed", Value::integer(total - verified)),
        (
            "verifiedCriterionIndices",
            Array((0..verified).map(Value::integer).collect()),
        ),
        (
            "evidenceFingerprint",
            if code == "COVERAGE_ASSESSED" {
                Value::string("e".repeat(64))
            } else {
                Null
            },
        ),
        ("progressStatus", Value::string(progress)),
        (
            "stopReason",
            if progress == "NO_PROGRESS" {
                Value::string(progress)
            } else {
                Null
            },
        ),
        ("dispatchAuthorized", Bool(false)),
        ("workflowAcceptance", Value::string("NOT_ESTABLISHED")),
        ("releaseAcceptance", Value::string("NOT_ESTABLISHED")),
    ])
}

// activity.py: def _project_archive(record, now)
pub fn archive(run_id: &str, finished: f64, digest: &str) -> Value {
    let intake = Value::object(vec![
        ("model", Value::string("jev-1")),
        ("status", Value::string("JUDGED")),
        ("elapsed_ms", Value::integer(10)),
        (
            "usage",
            Value::object(vec![
                ("input_tokens", Value::integer(2)),
                ("output_tokens", Value::integer(4)),
            ]),
        ),
        (
            "route",
            Value::object(vec![
                ("choice", Value::string("local")),
                ("route_state", Value::string("initial")),
                ("confidence", Float(0.875)),
            ]),
        ),
        (
            "decision",
            Value::object(vec![
                ("route", Value::string("local")),
                ("route_state", Value::string("resolved")),
            ]),
        ),
    ]);
    let result = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("kind", Value::string("codemode.router.v1")),
        ("runId", Value::string(run_id)),
        ("status", Value::string(VALIDATED)),
        ("requestSha256", Value::string(digest)),
        ("advisoryOnly", Bool(true)),
        ("accepted", Bool(false)),
        ("authorizing", Bool(false)),
        ("filesApplied", Bool(false)),
        ("recoveryRequired", Bool(false)),
        ("tests", Value::string("NOT_RUN")),
        ("certification", Value::string("NOT_RUN")),
        ("client", Value::string("claude")),
        ("selectedHost", Value::string("mac")),
        ("stages", Value::object(vec![("backend", backend(run_id))])),
        ("intake", intake),
        (
            "completionEvidence",
            completion(3, 2, "COVERAGE_ASSESSED", "NO_PROGRESS"),
        ),
    ]);
    Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("runId", Value::string(run_id)),
        ("inputSha256", Value::string(digest)),
        ("result", result),
        ("exitCode", Value::integer(0)),
        ("stage", Value::string("completed")),
        ("checkpoint", Value::object(vec![])),
        ("finishedUnix", Float(finished)),
    ])
}

// activity.py: def _project_monitor_receipt(receipt, now)
pub fn receipt(run_id: &str, finished: f64, digest: &str) -> Value {
    let micros = (finished * 1_000_000.0).round() as i64;
    let date = from_unix_seconds(micros.div_euclid(1_000_000)).iso();
    let stamp = date.replace('Z', &format!(".{:06}Z", micros.rem_euclid(1_000_000)));
    let mut calls = Vec::new();
    for (role, id) in [
        ("author", format!("opencode.advisory:{run_id}.draft")),
        ("reviewer", format!("opencode.advisory:{run_id}.review")),
        ("intake", format!("jev.intake:{run_id}")),
    ] {
        calls.push(Value::object(vec![
            ("role", Value::string(role)),
            ("status", Value::string(VALIDATED)),
            ("reportedModel", Value::string("local/served")),
            ("requestedModel", Value::string("local/requested")),
            ("elapsedMs", Value::integer(11)),
            (
                "bindings",
                Value::object(vec![("runId", Value::string(id))]),
            ),
            (
                "usage",
                Value::object(vec![
                    ("complete", Bool(true)),
                    ("inputTokens", Value::integer(3)),
                    ("outputTokens", Value::integer(7)),
                    ("totalTokens", Value::integer(10)),
                ]),
            ),
        ]));
    }
    Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("kind", Value::string("codemode.monitor.run-receipt.v1")),
        ("runId", Value::string(run_id)),
        ("finishedAt", Value::string(stamp)),
        (
            "bindings",
            Value::object(vec![("routerRequestSha256", Value::string(digest))]),
        ),
        (
            "route",
            Value::object(vec![
                ("status", Value::string(VALIDATED)),
                ("client", Value::string("codex")),
            ]),
        ),
        (
            "ownerDecision",
            Value::object(vec![("status", Value::string("REJECTED"))]),
        ),
        (
            "intakeDecision",
            Value::object(vec![
                ("route", Value::string("local")),
                ("routeState", Value::string("resolved")),
                ("confidence", Float(0.75)),
            ]),
        ),
        (
            "review",
            Value::object(vec![
                ("structuredFindingCount", Value::integer(2)),
                ("summaryContradictsEmptyFindings", Bool(true)),
            ]),
        ),
        ("calls", Array(calls)),
    ])
}

// activity.py: def _project_archive(record, now)
pub(super) fn child<'a>(value: &'a mut Value, path: &str) -> &'a mut Value {
    path.split('.').fold(value, |node, key| match node {
        Value::Object(fields) => {
            &mut fields
                .iter_mut()
                .find(|(k, _)| k == key)
                .expect("fixture field")
                .1
        }
        Array(rows) => &mut rows[key.parse::<usize>().expect("fixture index")],
        _ => panic!("invalid fixture path {path}"),
    })
}

// activity.py: def _project_archive(record, now)
fn variants<const N: usize>(
    rng: &mut Rng,
    count: usize,
    source: &Value,
    changes: [(&str, Value); N],
) -> Vec<Value> {
    let mut rows = vec![source.clone()];
    let fuzz = (0..count).map(|_| (changes[rng.pick(N)].0, noise(rng)));
    for (path, value) in changes.iter().cloned().chain(fuzz) {
        let mut row = source.clone();
        if let Some((prefix, key)) = path.rsplit_once('.') {
            child(&mut row, prefix).set(key, value);
        } else {
            row.set(path, value);
        }
        rows.push(row);
    }
    rows
}

// activity.py: def _role_identity_only(backend, role, parent_run_id)
fn role_cases(rng: &mut Rng, count: usize, cases: &mut Vec<Case>) {
    let mut base = backend(RUN);
    let retained = child(&mut base, "roleEvidence.author").clone();
    let candidate = child(&mut base, "candidateFingerprint").clone();
    let mut reordered = child(&mut base, "roleEvidence.author.usage").clone();
    let Value::Object(fields) = &mut reordered else {
        unreachable!()
    };
    fields.reverse();
    let variants = variants(
        rng,
        count,
        &base,
        [
            (
                "roleEvidence.author.runId",
                Value::string("opencode.advisory:other.draft"),
            ),
            ("roleEvidence.author.operation", Value::string("review")),
            (
                "roleEvidence.author.requestedModel",
                Value::string("a".repeat(160)),
            ),
            (
                "roleEvidence.author.reportedModel",
                Value::string("a".repeat(161)),
            ),
            ("roleEvidence.author.status", Value::string("unknown")),
            (
                "roleEvidence.author.requestSha256",
                Value::string("F".repeat(64)),
            ),
            ("roleEvidence.author.resultCandidateFingerprint", Null),
            ("roleEvidence.author.usage", reordered),
            ("roleEvidence.author.elapsedMs", Float(17.0)),
            ("roleEvidence.author.lifecycle.settled", Value::integer(1)),
            ("roleEvidence.author", Null),
            ("selection.authorModel", Value::string(" local/model")),
            (
                "stages.prepare.taskFingerprint",
                Value::string("b".repeat(64)),
            ),
            ("stages.draft.operation", Value::string("read")),
            ("stages.draft.recoveryRequired", Value::integer(0)),
            ("stages.draft.result.binding.runId", Null),
            ("stages.draft.result.tests", Value::string("PASSED")),
            ("stages.draft.result.advisoryOnly", Value::integer(1)),
            (
                "stages.draft.result.receipts",
                Array(vec![retained.clone(), retained]),
            ),
            (
                "stages.draft.result.receipts.0.usage.totalTokens",
                Value::integer(28),
            ),
            (
                "stages.draft.result.receipts.0.lifecycle",
                Value::object(vec![]),
            ),
        ],
    );
    let authors = variants.into_iter().map(|value| (value, "author", RUN));
    for (value, role, parent) in
        authors.chain([(base.clone(), "reviewer", RUN), (base, "author", "other")])
    {
        let mut args = vec![value, Value::string(role), Value::string(parent)];
        cases.push(("_role_identity_only", args.clone()));
        args.push(candidate.clone());
        cases.push(("_verified_stage_call", args));
    }
}

// activity.py: def _completion_evidence(value)
fn completion_cases(rng: &mut Rng, count: usize, cases: &mut Vec<Case>) {
    let assessed = "COVERAGE_ASSESSED";
    let base = completion(3, 2, assessed, "NO_PROGRESS");
    let mut rows = variants(
        rng,
        count,
        &base,
        [
            ("kind", Null),
            ("verdict", Value::string("VERIFIED")),
            ("code", Value::string("INPUT_INVALID")),
            ("criteriaTotal", Value::integer(4)),
            ("criteriaVerified", Float(2.0)),
            ("criteriaUnassessed", Bool(true)),
            (
                "verifiedCriterionIndices",
                Array(vec![Value::integer(1), Value::integer(0)]),
            ),
            (
                "verifiedCriterionIndices",
                Array(vec![Value::integer(1), Value::integer(1)]),
            ),
            (
                "verifiedCriterionIndices",
                Array(vec![Value::integer(0), Value::integer(3)]),
            ),
            ("evidenceFingerprint", Value::string("f".repeat(63))),
            ("progressStatus", Value::string("HISTORY_UNKNOWN")),
            ("stopReason", Null),
            ("dispatchAuthorized", Value::integer(0)),
            ("workflowAcceptance", Bool(false)),
            ("releaseAcceptance", Null),
            ("unknown", Null),
        ],
    );
    rows.extend([
        completion(0, 0, assessed, "HISTORY_UNKNOWN"),
        completion(1, 0, assessed, "HISTORY_UNTRUSTED"),
        completion(64, 64, assessed, "SAME_RUN_REPLAY"),
        completion(65, 0, assessed, "NO_PRIOR_MATCH"),
        completion(0, 0, "INPUT_INVALID", "HISTORY_UNKNOWN"),
        completion(1, 0, "EVIDENCE_GATE_UNAVAILABLE", "HISTORY_UNKNOWN"),
        completion(1, 1, "TEST_EVIDENCE_INVALID", "HISTORY_UNKNOWN"),
    ]);
    for value in rows {
        cases.push(("_completion_evidence", vec![value]));
    }
}

// activity.py: def _completion_owner_bound(record, result, run_id, status)
fn owner_cases(rng: &mut Rng, count: usize, cases: &mut Vec<Case>, mut base: Value) {
    let result = child(&mut base, "result");
    result.set("stages", Null);
    result.set("intake", Null);
    result.set("completionEvidence", Null);
    let rows = variants(
        rng,
        count,
        &base,
        [
            ("schemaVersion", Bool(true)),
            ("exitCode", Bool(false)),
            ("runId", Value::string("other")),
            ("inputSha256", Value::string("z".repeat(64))),
            ("finishedUnix", Bool(true)),
            ("stage", Value::string("s".repeat(64))),
            ("stage", Value::string("s".repeat(65))),
            ("stage", Value::string("2bad")),
            ("checkpoint", Null),
            ("extra", Null),
            ("result.requestSha256", Value::string("a".repeat(64))),
            ("result.runId", Value::string("other")),
            ("result.schemaVersion", Float(1.0)),
            ("result.advisoryOnly", Value::integer(1)),
            ("result.accepted", Bool(true)),
            ("result.authorizing", Null),
            ("result.filesApplied", Value::integer(0)),
            ("result.recoveryRequired", Bool(true)),
            ("result.tests", Null),
            ("result.certification", Value::string("FAILED")),
            ("finishedUnix", Value::integer(1 << 53)),
            ("stage", Value::string("done\n")),
        ],
    );
    for (i, record) in std::iter::once(base).chain(rows).enumerate() {
        let result = record.get("result").expect("owner result").clone();
        let status = if i == 0 { "PARTIAL" } else { VALIDATED };
        cases.push((
            "_completion_owner_bound",
            vec![record, result, Value::string(RUN), Value::string(status)],
        ));
    }
}

#[test]
fn contradictory_attempt_withdraws_completion() {
    let mut record = archive(RUN, FINISHED, &"d".repeat(64));
    let result = child(&mut record, "result");
    result.set(
        "completionEvidence",
        completion(3, 3, "COVERAGE_ASSESSED", "NO_PROGRESS"),
    );
    result.set(
        "attemptId",
        Value::string(format!("other:{}", "c".repeat(64))),
    );
    let row = super::activity::project_archive(&record, FINISHED)
        .unwrap()
        .unwrap();
    for field in [
        "attemptId",
        "completionEvidence",
        "completionEvidenceSource",
        "testsStatus",
    ] {
        assert_eq!(row.get(field), Some(&Null));
    }
}

// activity.py: def _project_archive(record, now)
fn archive_cases(rng: &mut Rng, count: usize, cases: &mut Vec<Case>, base: &Value) {
    let mut rows = variants(
        rng,
        count,
        base,
        [
            ("result.requestSha256", Value::string("b".repeat(64))),
            ("result.attemptId", Value::string("other")),
            ("result.kind", Null),
            ("result.runId", Value::string("bad id")),
            ("result.status", Value::string("rejected")),
            ("result.intake.route.choice", Value::string(" invalid")),
            ("result.intake.decision.route", Value::string("other")),
            ("result.intake.route.confidence", Bool(false)),
            (
                "result.intake.binding",
                Value::object(vec![("parentRunId", Value::string("other"))]),
            ),
            ("result.intake.status", Value::string("NOT_RUN")),
            ("result.intake.model", Value::string("bad model")),
            (
                "result.stages.backend.roleEvidence.author.parentRunId",
                Value::string("other"),
            ),
            (
                "result.stages.backend.stages.review.result.binding.attemptId",
                Null,
            ),
            (
                "result.stages.backend.stages.draft.result.receipts.0.routerRequestSha256",
                Null,
            ),
            ("result.stages.backend.stages.review.result.mode", Null),
            ("result.stages.backend.reviewConsistency", Null),
            ("result.stages.backend", Null),
            (
                "result.completionEvidence.criteriaVerified",
                Value::integer(1),
            ),
            ("result.client", Value::string("unknown")),
            ("result.selectedHost", Value::string("pc")),
            ("finishedUnix", Float(FINISHED + 5.0)),
        ],
    );
    for path in ["result.stages.backend.stages", "result.stages"] {
        let mut row = base.clone();
        let intake = std::mem::replace(child(&mut row, "result.intake"), Null);
        child(&mut row, path).set("intake", intake);
        rows.push(row);
    }
    for row in rows {
        cases.push(("_project_archive", vec![row, NOW]));
    }
}

// activity.py: def _project_monitor_receipt(receipt, now)
fn receipt_cases(rng: &mut Rng, count: usize, cases: &mut Vec<Case>, mut base: Value) {
    let intake = child(&mut base, "calls.2").clone();
    let rows = variants(
        rng,
        count,
        &base,
        [
            ("finishedAt", Value::string("2024-02-29 13:03:05-08:30")),
            ("finishedAt", Value::string("20231201T130405,1234567+03")),
            (
                "finishedAt",
                Value::string("2026-W45-5T03:54:32+02:45:11.5"),
            ),
            ("finishedAt", Value::string("1969-12-31T23:59:59.999999Z")),
            ("finishedAt", Value::string("2026-12-16T01:23:45")),
            ("finishedAt", Value::string("2025-02-29T12:00:00Z")),
            ("finishedAt", Value::string("2026-12-16T01:23:45+24:00")),
            ("schemaVersion", Bool(true)),
            ("bindings.routerRequestSha256", Null),
            ("bindings.attemptId", Value::string("other")),
            ("route.status", Value::string("unknown")),
            ("ownerDecision.status", Value::string("ACCEPTED")),
            ("review.summaryContradictsEmptyFindings", Value::integer(1)),
            ("intakeDecision.confidence", Float(1.01)),
            ("calls", Array(vec![intake; 9])),
            (
                "calls.0.bindings.runId",
                Value::string("opencode.advisory:case-01.review"),
            ),
            ("calls.1.reportedModel", Value::string("invalid model")),
            ("calls.1.usage.complete", Value::integer(1)),
            ("calls.2.bindings.runId", Value::string("other")),
            ("calls.2.usage.totalTokens", Value::integer(11)),
            ("calls.0.status", Value::string("ERROR")),
            ("calls.1.bindings.parentRunId", Null),
            ("calls.2.role", Value::string("a".repeat(33))),
        ],
    );
    for row in rows {
        cases.push(("_project_monitor_receipt", vec![row, NOW]));
    }
}

// activity.py: def _project_archive(record, now)
pub fn projection_cases(rng: &mut Rng, count: usize) -> Vec<Case> {
    let mut cases = Vec::new();
    let digest = "d".repeat(64);
    let base = archive(RUN, FINISHED, &digest);
    role_cases(rng, count, &mut cases);
    completion_cases(rng, count, &mut cases);
    owner_cases(rng, count, &mut cases, base.clone());
    archive_cases(rng, count, &mut cases, &base);
    receipt_cases(rng, count, &mut cases, receipt(RUN, FINISHED, &digest));
    cases
}
