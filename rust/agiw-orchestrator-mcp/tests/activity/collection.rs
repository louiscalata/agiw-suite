use super::{count, fixtures, listing_value, noise, path_value, readers, Oracle, Rng};
use agiw_orchestrator_mcp::activity::{self, Listing};
use agiw_orchestrator_mcp::eci_fast_check::values::get;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null},
};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

const NOW: f64 = 1_700_000_000.125;

// activity.py: def _flagged(row)
fn history_row(i: usize, flag: usize, age: Value) -> Value {
    let mut row = Value::object(vec![
        ("runId", Value::string(format!("row-{i}"))),
        (
            "source",
            Value::string(if i % 9 == 8 {
                "monitor-receipt"
            } else {
                "router-archive"
            }),
        ),
        ("ageSeconds", age),
    ]);
    match flag {
        0 => row.set("hostAcceptance", Value::string("REJECTED")),
        1 => row.set("reviewSummaryContradiction", Bool(true)),
        2 | 3 => {
            let status = if flag == 2 {
                "SUMMARY_REPORTS_DEFECT"
            } else {
                "SUMMARY_MAY_REPORT_DEFECT"
            };
            row.set(
                "reviewConsistency",
                Value::object(vec![("status", Value::string(status))]),
            );
        }
        4 => row.set("reviewSummaryContradiction", Value::integer(1)),
        5 => row.set("reviewConsistency", Bool(true)),
        _ => {}
    }
    row
}

#[test]
// activity.py: def _bounded_history(runs, room)
fn history_priority_coverage_and_cutoffs() {
    let mut oracle = Oracle::new();
    let mut rng = Rng::new();
    for i in 0..16 + count() {
        let fixed = i < 16;
        let n = if fixed {
            [0, 1, 3, 5, 6, 24, 17, 24, 18, 12, 13, 24, 24, 24, 24, 24][i]
        } else {
            rng.pick(28)
        };
        let room = if fixed {
            i as isize - 1
        } else {
            rng.pick(20) as isize - 4
        };
        let flag = if fixed { i % 8 } else { rng.pick(9) };
        let sample = history_row(i, flag, Null);
        let flagged = activity::flagged(&sample);
        oracle.check("_flagged", vec![sample], flagged.map(Bool));
        let mut rows: Vec<_> = (0..n)
            .map(|k| {
                let flag = if fixed {
                    if k < 10 {
                        7
                    } else {
                        k % 4
                    }
                } else {
                    rng.pick(8)
                };
                let age = if fixed {
                    match i {
                        1 => Null,
                        2 => Value::integer(301 + k as i128),
                        4 => Value::integer(k as i128),
                        5 => Float(k as f64 + 0.0625),
                        _ => Float(k as f64 + 0.1875),
                    }
                } else if rng.pick(3) == 0 {
                    noise(&mut rng)
                } else {
                    Float(k as f64 / 16.0)
                };
                history_row(k, flag, age)
            })
            .collect();
        if i == 15 {
            rows[1].set("source", Array(Vec::new()));
        }
        let bounded = activity::bounded_history(rows.clone(), room)
            .map(|(kept, dropped)| Array(vec![Array(kept), Array(dropped)]));
        oracle.check(
            "_bounded_history",
            vec![Array(rows.clone()), Value::integer(room as i128)],
            bounded,
        );
        let bits = if fixed { i } else { rng.pick(32) };
        let paths = Listing {
            scan_cut: bits & 8 != 0,
            read_failed: bits & 16 != 0,
            cut_mtime: (bits & 4 != 0).then_some(NOW - (i as f64 / 16.0)),
            ..Listing::default()
        };
        let supplied = (bits & 1 == 0).then_some(&paths);
        let source = activity::history_source("history", "Records", supplied, &rows);
        oracle.check(
            "_history_source",
            vec![
                Value::string("history"),
                Value::string("Records"),
                supplied.map_or(Null, listing_value),
                Array(rows.clone()),
            ],
            Ok(source),
        );
        let other = Listing {
            cut_mtime: (i % 5 == 1).then_some(NOW + 1.0),
            ..Listing::default()
        };
        let incomplete = bits & 2 != 0;
        let bound = activity::history_bound(&[&paths, &other], &rows, NOW, incomplete);
        oracle.check(
            "_history_bound",
            vec![
                Array(vec![listing_value(&paths), listing_value(&other)]),
                Array(rows),
                Float(NOW),
                Bool(incomplete),
            ],
            Ok(bound),
        );
    }
}

// activity.py: def _active_rows(sampled)
fn private_directory(path: &Path) {
    fs::create_dir_all(path).expect("fixture directory");
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).expect("private directory");
}

// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn save(path: &Path, data: &Value, seconds: usize) {
    let mut file = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .expect("fixture file");
    file.write_all(json::dumps(data, json::DUMPS_COMPACT).as_bytes())
        .expect("write fixture");
    file.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000 - seconds as u64))
        .expect("mtime");
}

// activity.py: def _active_rows(sampled)
fn checkpoint(id: &str, digest: &str, per_run: bool, age: f64) -> Value {
    let mut row = readers::active(id, digest, per_run);
    row.set("sequence", Value::integer(1));
    row.set("stage", Value::string("backend"));
    row.set(
        "checkpoint",
        Value::object(vec![
            ("schemaVersion", Value::integer(1)),
            ("sequence", Value::integer(1)),
            ("stage", Value::string("backend")),
            ("runId", Value::string(id)),
            ("inputSha256", Value::string(digest)),
            ("recordedUnix", Float(NOW - age)),
            (
                "evidence",
                Value::object(vec![("text", Value::string("private"))]),
            ),
        ]),
    );
    row
}

// activity.py: def _live_rows(now)
fn observed(id: &str, digest: &str, layout: &str, state: &str, age: f64) -> Value {
    Value::object(vec![
        ("runId", Value::string(id)),
        ("layout", Value::string(layout)),
        ("inputSha256", Value::string(digest)),
        ("stage", Value::string("admitting")),
        ("recordedUnix", Float(NOW - age)),
        ("startedUnix", Float(NOW - 10.0)),
        ("client", Value::string("codex")),
        ("host", Value::string("mac")),
        ("live", Bool(state != "changing")),
        ("state", Value::string(state)),
        ("note", Value::object(vec![("sinceUnix", Float(NOW - age))])),
    ])
}

// activity.py: def _active_rows(sampled)
fn active_fixture(root: &Path, i: usize, rng: &mut Rng) -> Value {
    let digest = "a".repeat(64);
    let other = "b".repeat(64);
    let active = root.join("active");
    let size = if i < 16 {
        [0, 0, 0, 1, 1, 1, 1, 1, 1, 7, 1, 2, 1, 1, 2, 0][i]
    } else {
        rng.pick(8)
    };
    let mut observations = Vec::new();
    for j in 0..size {
        let id = format!("r{j}");
        let mut row = if i == 3 || j % 3 == 1 {
            readers::active(&id, &digest, true)
        } else {
            checkpoint(
                &id,
                &digest,
                true,
                [3.0, 300.0, 300.001, -2.001, 420.0][(i + j) % 5],
            )
        };
        if i == 6 || (i >= 16 && rng.pick(8) == 0) {
            row.set("unexpected", Bool(true));
        }
        save(&active.join(format!("{id}.json")), &row, j);
        let status = ["running", "admitting", "changing", "waiting", "paused"][(i + j) % 5];
        let hash = if i == 4 || (i >= 16 && rng.pick(5) == 0) {
            &other
        } else {
            &digest
        };
        let mut sample = observed(&id, hash, "per-run", status, j as f64);
        if i == 9 && j >= 4 {
            sample.set("recordedUnix", Null);
            sample.set("stage", Value::string("??"));
            sample.set("client", Value::string("other"));
        }
        if i >= 16 && rng.pick(3) == 0 {
            let field = [
                "live",
                "layout",
                "host",
                "stage",
                "client",
                "state",
                "runId",
                "inputSha256",
            ][rng.pick(8)];
            sample.set(field, noise(rng));
        }
        observations.push(sample);
    }
    if matches!(i, 7 | 8 | 11 | 14) || (i >= 16 && rng.pick(3) == 0) {
        let hash = if i == 7 { &digest } else { &other };
        let record = if i == 11 {
            Null
        } else {
            checkpoint("r0", hash, false, 1.0)
        };
        save(&root.join("active.json"), &record, 0);
        observations.push(observed("r0", hash, "legacy", "running", 1.0));
    }
    if i == 9 {
        for id in [Bool(true), Value::integer(1)] {
            observations.push(Value::object(vec![
                ("runId", id),
                ("layout", Value::string("note")),
            ]));
        }
        observations.push(observed("gone", &digest, "per-run", "running", 2.0));
        observations.push(observed("bad name", &digest, "note", "waiting", 0.0));
        observations.push(observed("r2", &other, "per-run", "running", 3.0));
    }
    if i == 10 || (i >= 16 && rng.pick(4) == 0) {
        let n = if i == 10 { 15 } else { rng.pick(16) };
        for j in 0..n {
            let mut note = observed(&format!("n{j}"), &digest, "note", "waiting", j as f64);
            if j == 2 {
                note.set("note", Null);
            }
            observations.push(note);
        }
    }
    if i == 12 {
        observations.push(Null);
    }
    if i == 13 {
        observations.push(Value::object(vec![("runId", Array(vec![Bool(true)]))]));
    }
    if i == 14 {
        fs::set_permissions(&active, fs::Permissions::from_mode(0o755)).expect("unsafe directory");
    }
    if i == 15 {
        for j in 0..4097 {
            fs::File::create(active.join(format!("skip{j}"))).expect("scan cap");
        }
    }
    let elapsed = if i < 16 {
        0.25
    } else {
        [-1.001, -1.0, 0.25, 3.0, 3.001][rng.pick(5)]
    };
    let mut observation = Value::object(vec![
        ("root", path_value(root)),
        ("observedAt", Float(NOW - elapsed)),
        ("rows", Array(observations)),
    ]);
    if i == 5 {
        observation.set("root", path_value(&root.join("other")));
    }
    if i >= 16 && rng.pick(7) == 0 {
        observation.set("rows", noise(rng));
    }
    observation
}

// activity.py: def _receipt_runs(now, paths=None)
fn history_fixture(root: &Path, receipts: &Path, i: usize, rng: &mut Rng) {
    let archive = root.join("archive");
    let digest = "a".repeat(64);
    let other = "b".repeat(64);
    let size = if i < 16 {
        [0, 0, 1, 1, 1, 0, 13, 2, 2, 7, 2, 1, 1, 1, 12, 0][i]
    } else {
        rng.pick(6)
    };
    for j in 0..size {
        let id = format!("r{j}");
        let when = NOW - j as f64;
        let mut row = fixtures::archive(&id, when, &digest);
        if i == 11 {
            row = Null;
        }
        if i >= 16 && rng.pick(5) == 0 {
            row.set("finishedUnix", noise(rng));
        }
        save(&archive.join(format!("{id}.json")), &row, j);
        let hash = if i == 4 || j % 3 == 1 {
            &other
        } else {
            &digest
        };
        let mut receipt = fixtures::receipt(&id, when, hash);
        if i == 12 || (i >= 16 && rng.pick(7) == 0) {
            receipt.set("kind", Null);
        }
        if i == 8 || (i >= 16 && rng.pick(6) == 0) {
            receipt.set(
                "route",
                Value::object(vec![("status", Value::string("FAILED"))]),
            );
        }
        if i == 14 {
            receipt.set("finishedAt", Null);
        }
        save(&receipts.join(format!("receipt{j}.json")), &receipt, j);
    }
    if i == 6 {
        let receipt = fixtures::receipt("r0", NOW - 100.0, &digest);
        save(&receipts.join("duplicate.json"), &receipt, 1);
    }
    if i == 13 {
        save(&archive.join("invalid.json"), &Value::object(vec![]), 1);
    }
}

// activity.py: def _live_rows(now)
fn check_active(oracle: &mut Oracle, root: &Path, observation: &Value) {
    let live = activity::live_rows(root, observation, NOW).map(|rows| {
        Array(
            rows.into_iter()
                .map(|entry| Array(vec![entry.run_id, entry.layout, entry.row]))
                .collect(),
        )
    });
    let args = vec![Float(NOW), observation.clone()];
    oracle.check("_live_rows", args.clone(), live);
    let active = activity::active_rows(root, observation, NOW).map(|(rows, problem, status)| {
        Array(vec![Array(rows), Bool(problem), Value::string(status)])
    });
    oracle.check("_active_rows", args, active);
}

// activity.py: def _receipt_runs(now, paths=None)
fn check_receipts(oracle: &mut Oracle, receipts: &Path, explicit: bool) {
    if explicit {
        let mut paths = activity::receipt_files(receipts);
        let args = vec![Float(NOW), listing_value(&paths)];
        let runs = activity::receipt_runs(receipts, NOW, Some(&mut paths));
        oracle.check(
            "_receipt_runs",
            args,
            Ok(Array(vec![Array(runs), listing_value(&paths)])),
        );
    } else {
        let runs = activity::receipt_runs(receipts, NOW, None);
        oracle.check("_receipt_runs", vec![Float(NOW)], Ok(Array(runs)));
    }
}

#[test]
// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn collector_against_real_journal_and_receipts() {
    let mut oracle = Oracle::new();
    let mut rng = Rng::new();
    let state = oracle.home().join(".local/state");
    let root = state.join("codemode-router");
    let receipts = state.join("inference-monitor/receipts");
    for i in 0..16 + count() {
        let observation = if i == 0 {
            Null
        } else {
            for path in [&root.join("active"), &root.join("archive"), &receipts] {
                private_directory(path);
            }
            history_fixture(&root, &receipts, i, &mut rng);
            active_fixture(&root, i, &mut rng)
        };
        check_receipts(&mut oracle, &receipts, i % 3 != 0);
        check_active(&mut oracle, &root, &observation);
        let running = if i < 3 {
            0
        } else if i < 16 {
            1
        } else {
            rng.pick(5)
        };
        let queued = if i < 16 { 0 } else { rng.pick(3) };
        let evidence = Value::object(vec![
            ("observedAt", Float(NOW)),
            ("complete", Bool(true)),
            (
                "counts",
                Value::object(vec![
                    ("running", Value::integer(running as i128)),
                    ("queued", Value::integer(queued as i128)),
                    ("unresolved", Value::integer(0)),
                ]),
            ),
        ]);
        let now = (i != 0).then_some(NOW);
        let result = activity::collect_activity(oracle.home(), now, &evidence, &observation);
        let args = vec![
            now.map_or(Null, Float),
            evidence,
            get(&result, "sampledAt").clone(),
            observation,
        ];
        oracle.check("collect_activity", args, Ok(result));
        if i != 0 {
            fs::remove_dir_all(&state).expect("remove fixtures");
        }
    }
}

#[test]
// activity.py: def _active_rows(sampled)
fn legacy_observation_cannot_follow_replaced_record() {
    let mut oracle = Oracle::new();
    let root = oracle.home().join(".local/state/codemode-router");
    fs::create_dir_all(&root).unwrap();
    let digest = "a".repeat(64);
    save(
        &root.join("active.json"),
        &checkpoint("new", &digest, false, 1.0),
        0,
    );
    let sample = Value::object(vec![
        ("root", path_value(&root)),
        ("observedAt", Float(NOW)),
        (
            "rows",
            Array(vec![observed("old", &digest, "legacy", "running", 1.0)]),
        ),
    ]);
    check_active(&mut oracle, &root, &sample);
    for name in ["_live_rows", "_active_rows"] {
        assert_eq!(oracle.counts.remove(name), Some(1));
    }
    let (rows, _, _) = activity::active_rows(&root, &sample, NOW).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("runId"), Some(&Value::string("new")));
}
