mod fuzz_support;
#[path = "l15/invariants.rs"]
mod invariants;
mod l15;

use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::invariant_two_sided as t;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null},
};
use agiw_orchestrator_mcp::telemetry_records;
use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::time::UNIX_EPOCH;

#[test]
#[should_panic(expected = "TYPEERROR: dict() got multiple values for keyword argument 'now'")]
// invariant_two_sided.py: def emit(dimension, inputs, snapshot, expected, **extra)
fn duplicate_now() {
    t::emit(
        "test",
        Null,
        Value::object(vec![]),
        Null,
        vec![("now", num(1))],
    );
}

#[test]
#[should_panic(expected = "FILENOTFOUNDERROR: [Errno 2] No such file or directory")]
// invariant_two_sided.py: def manifest(root, metrics, age=1)
fn manifest_missing_root() {
    let root = l15::Temp::new();
    t::manifest(&root.0.join("missing"), &Value::object(vec![]), 1.);
}

#[test]
fn codemode_stages_newest_first() {
    for (finish, state, latest_success) in [("stop", "success", "g"), ("error", "error", "q")] {
        let root = l15::Temp::new();
        let metrics = [("draft", "q", "stop"), ("verify", "g", finish)]
            .into_iter()
            .map(|(stage, model, outcome)| {
                Value::object(vec![
                    ("stage", s(stage)),
                    ("kind", s("local")),
                    ("served", s(model)),
                    ("finish", s(outcome)),
                    ("tok", num(10)),
                    ("sec", num(1)),
                ])
            })
            .collect();
        let doc = Value::object(vec![("run_id", s("run")), ("metrics", Array(metrics))]);
        let (jobs, _) = t::manifest(&root.0, &doc, 1.);
        assert_eq!(
            jobs.get("lastSuccess").unwrap().get("model"),
            Some(&s(latest_success))
        );
        let Some(Array(recent)) = jobs.get("recent") else {
            panic!("missing recent rows");
        };
        let rows: Vec<_> = recent
            .iter()
            .map(|row| (row.get("id").unwrap(), row.get("state").unwrap()))
            .collect();
        assert_eq!(
            rows,
            [
                (&s("20261018-120000:run:verify:1"), &s(state)),
                (&s("20261018-120000:run:draft:0"), &s("success")),
            ]
        );
    }
}

#[test]
fn codemode_stage_limit_keeps_newest_indices() {
    let root = l15::Temp::new();
    let metrics = (0..9)
        .map(|index| {
            Value::object(vec![
                ("stage", s("verify")),
                ("kind", s("local")),
                ("served", s(format!("model-{index}"))),
                ("finish", s("stop")),
                ("tok", num(10)),
                ("sec", num(1)),
            ])
        })
        .collect();
    let doc = Value::object(vec![("run_id", s("run")), ("metrics", Array(metrics))]);
    let (jobs, _) = t::manifest(&root.0, &doc, 1.);

    let Some(Array(recent)) = jobs.get("recent") else {
        panic!("missing recent rows");
    };
    let ids: Vec<_> = recent.iter().map(|row| row.get("id").unwrap()).collect();
    let expected: Vec<_> = (1..=8)
        .rev()
        .map(|index| s(format!("20261018-120000:run:verify:{index}")))
        .collect();
    assert_eq!(ids, expected.iter().collect::<Vec<_>>());
    assert_eq!(
        jobs.get("lastSuccess").unwrap().get("model"),
        Some(&s("model-8"))
    );
    assert_eq!(jobs.get("truncated"), Some(&Bool(true)));
}

#[test]
#[should_panic(expected = "FILENOTFOUNDERROR: [Errno 2] No such file or directory")]
// invariant_two_sided.py: def archive(root, age=1)
fn archive_missing_root() {
    let root = l15::Temp::new();
    t::archive(&root.0.join("missing"), 10.);
}

// invariant_two_sided.py: def read_activity(root)
fn prepare(root: &Path) {
    for folder in ["archive", "receipts"] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join(folder))
            .unwrap();
    }
}

// invariant_two_sided.py: def archive(root, age=1)
fn files(root: &Path) -> Value {
    let mut dirs = vec![root.to_path_buf()];
    let mut files = vec![];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    Array(
        files
            .iter()
            .map(|file| {
                let info = file.metadata().unwrap();
                Array(vec![
                    s(file.strip_prefix(root).unwrap().to_str().unwrap()),
                    s(fs::read_to_string(file).unwrap()),
                    num((info.permissions().mode() & 0o777) as usize),
                    Float(
                        info.modified()
                            .unwrap()
                            .duration_since(UNIX_EPOCH)
                            .unwrap()
                            .as_secs_f64(),
                    ),
                ])
            })
            .collect(),
    )
}

// invariant_two_sided.py: def archive(root, age=1)
fn archive_case(root: &Path, age: f64, expected: &mut Vec<Value>) {
    t::archive(root, age);
    expected.push(files(root));
    let path = root.join("archive/done.json");
    let doc = telemetry_records::json_object(&fs::read(&path).unwrap(), 4096).unwrap();
    let mtime = path
        .metadata()
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    expected.push(Array(vec![doc, Float(mtime)]));
    expected.push(t::read_activity(root));
}

#[test]
// invariant_two_sided.py: def generate()
fn two_sided_matches_python() {
    let root = l15::Temp::new();
    let (seed, n) = l15::fuzz();
    let mut rng = XorShift64Star::new(seed);
    let mut inputs = vec![];
    let direct = l15::Temp::new();
    let (snapshot, values, now) = t::healthy(&direct.0, "baseline", &s("unused"));
    let mut expected = vec![Array(vec![snapshot, values, Float(now)])];
    prepare(&direct.0);
    archive_case(&direct.0, 10., &mut expected);
    archive_case(&direct.0, 301., &mut expected);
    fs::remove_file(direct.0.join("archive/done.json")).unwrap();
    expected.push(t::read_activity(&direct.0));
    expected.push(Array(vec![
        s("TYPEERROR"),
        s("dict() got multiple values for keyword argument 'now'"),
    ]));
    for name in ["20261018-120000", "archive/done.json"] {
        expected.push(Array(vec![
            s("FILENOTFOUNDERROR"),
            s(format!(
                "[Errno 2] No such file or directory: 'missing/{name}'"
            )),
        ]));
    }
    let generated = t::generate(&root.0);
    assert_eq!(generated.len(), 347);
    expected.extend(generated);
    for i in 0..=n {
        let dir = root.0.join(format!("extra-{i}"));
        let count = 1 + rng.below(4);
        let age = *rng.choice(&[0.0, 1.0, 3.125, 90.0, 299.999, 301.0, 1800.0, 86400.0]);
        let success = rng.below(2) == 1;
        let value = num(rng.below(1 << 16));
        let label = if i == n {
            let Value::String(label) =
                &mut json::loads_with_message(r#""\ud800verified""#).unwrap()
            else {
                panic!("stage fixture")
            };
            std::mem::take(label)
        } else {
            soup(&mut rng, 4).into()
        };
        let lane_age = Float(rng.below(3000) as f64 / 1000.0);
        let cache_age = rng.below(11000) as f64 / 1000.0;
        inputs.push(Array(vec![
            num(count),
            Float(age),
            Bool(success),
            value.clone(),
            s(&label),
            lane_age.clone(),
            Float(cache_age),
        ]));
        fs::create_dir(&dir).unwrap();
        prepare(&dir);
        archive_case(&dir, age, &mut expected);
        let (jobs, src) = t::journal(count, age, success);
        expected.push(Array(vec![jobs, src]));
        let metric = Value::object(vec![
            ("kind", s("local")),
            ("stage", s(json::PyStr::from("draft") + &label)),
            ("endpoint", s("http://127.0.0.1:1234")),
            ("model", s("fixture/model")),
            ("tok", value.clone()),
            ("sec", num(2)),
            ("finish", s("stop")),
        ]);
        let (jobs, src) = t::manifest(
            &dir,
            &Value::object(vec![("metrics", Array(vec![metric]))]),
            age,
        );
        expected.push(Array(vec![jobs, src]));
        expected.push(files(&dir));
        let (snap, expected_data, now) = t::healthy(&dir, "alias-queued", &value);
        expected.push(Array(vec![snap, expected_data, Float(now)]));
        expected.push(t::windows_healthy(
            &dir,
            1 + count % 2,
            success,
            &lane_age,
            cache_age,
        ));
        expected.push(t::emit(
            "test",
            s(&label),
            Value::object(vec![]),
            value,
            vec![("success", Bool(success))],
        ));
    }
    let result = l15::oracle(
        include_str!("invariant_two_sided.pyfragment"),
        &json::dumps(&Array(inputs), json::DUMPS_COMPACT),
    );
    invariants::compare(expected, &result);
}
