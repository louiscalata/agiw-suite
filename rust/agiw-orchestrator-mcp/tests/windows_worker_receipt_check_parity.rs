mod checkout;
mod checkout_bin;
#[path = "cli_support/isolated.rs"]
mod isolated;
pub mod l18;

use agiw_orchestrator_mcp::argparse::Parsed;
use agiw_orchestrator_mcp::json::{self, Value as J};
use agiw_orchestrator_mcp::{sha256, urandom, windows_worker_receipt_check as check};
use std::fs;
use std::os::unix::fs::symlink;

const SCRIPT: &str = include_str!("windows_worker_receipt_check.pyfragment");

// agiw/windows_worker_receipt_check.py: def main(argv=None)
fn compare_stdout(sink: &str) {
    let binary = checkout_bin::binary("worker-receipt-check");
    let cases = ["capture", sink].map(|mode| {
        J::Array(vec![
            J::string("stdout"),
            J::string(binary.path().to_str().unwrap()),
            J::string(mode),
        ])
    });
    for (pair, code) in l18::oracle(SCRIPT, &cases).iter().zip([0, 120]) {
        let J::Array(outputs) = pair else {
            panic!("{pair:?}")
        };
        let J::Array(expected) = &outputs[0] else {
            panic!("{pair:?}")
        };
        assert_eq!(expected[0], J::integer(code));
        assert_eq!(outputs[1], outputs[0]);
    }
}

#[test]
// agiw/windows_worker_receipt_check.py: def main(argv=None)
fn receipt_file_size_limit() {
    compare_stdout("file");
}

#[test]
// agiw/windows_worker_receipt_check.py: def main(argv=None)
fn receipt_closed_pipe() {
    compare_stdout("pipe");
}

// windows_worker_receipt_check.py: def validate_job_receipt(receipt, *, expected_worker, expected_model=None, job_id=None, now=None)
fn receipt() -> J {
    J::object(vec![
        ("kind", J::string(check::JOB_KIND)),
        ("schema_version", J::integer(2)),
        ("worker_id", J::string("unit")),
        ("workerCommit", J::string("a".repeat(40))),
        ("job_id", J::string("j")),
        ("model", J::string("m")),
        ("outcome", J::string("COMPLETED")),
        (
            "route",
            J::object(vec![
                ("worker", J::string("unit")),
                ("preanalysis", J::string("local")),
                ("reason", J::string("strict-local")),
            ]),
        ),
        ("reportStored", J::Bool(true)),
        ("runId", J::string("-".repeat(36))),
        ("reportSha256", J::string("a".repeat(64))),
        ("reportPath", J::string("r.json")),
        ("started_unix", J::integer(800)),
        ("finished_unix", J::integer(999)),
    ])
}

// windows_worker_receipt_check.py: def evaluate(receipt, *, expected_model, now, actual_digest=None, expected_digest=None)
fn heartbeat() -> J {
    J::object(vec![
        ("schema_version", J::integer(1)),
        ("status", J::string("running")),
        ("models", J::Array(vec![J::string("m")])),
        ("worker_version", J::string("1+2.3")),
        ("updated_unix", J::integer(970)),
    ])
}

// windows_worker_receipt_check.py: def _job_evidence_problem(receipt, now)
fn claims(args: &[J]) -> J {
    let [r, h, now, actual, expected] = args else {
        panic!("claims")
    };
    let reason = |problem: Option<&str>| problem.map_or(J::Null, J::string);
    J::Array(vec![
        J::Bool(check::valid_route(
            checkout::root(),
            r.get("route").unwrap_or(&J::Null),
            "unit",
            r.get("program"),
        )),
        J::Bool(check::valid_commit(
            r.get("workerCommit").unwrap_or(&J::Null),
        )),
        J::Bool(check::number(now)),
        check::evaluate(h, &J::string("m"), now, Some(actual), Some(expected)),
        reason(check::job_identity_problem(r, "unit", Some("m"), Some("j"))),
        reason(check::job_provenance_problem(checkout::root(), r, "unit")),
        reason(check::job_evidence_problem(r, Some(now))),
        check::validate_job_receipt(checkout::root(), r, "unit", Some("m"), Some("j"), Some(now)),
    ])
}

// windows_worker_receipt_check.py: def main(argv=None)
fn compare(cases: &[J]) {
    for (case, expected) in cases.iter().zip(l18::oracle(SCRIPT, cases)) {
        let J::Array(arr) = case else { panic!("case") };
        let string = |idx: usize| match &arr[idx] {
            J::String(s) => s.as_str().unwrap(),
            _ => panic!("string"),
        };
        let result = match string(0) {
            "claims" => Ok(claims(&arr[1..])),
            "parse" => check::parse_receipt(string(1).as_bytes()),
            "read" => check::read_regular(string(1), string(2).parse().expect("size"))
                .map(|raw| J::string(raw.iter().map(|b| format!("{b:02x}")).collect::<String>())),
            "identity" => Ok(J::Array(
                check::identity(
                    &fs::symlink_metadata(string(1)).expect("fixture"),
                    arr[2] == J::Bool(true),
                )
                .into_iter()
                .map(J::integer)
                .collect(),
            )),
            "cli" | "clock" => {
                let args: Vec<_> = (1..arr.len()).map(|i| string(i).to_owned()).collect();
                let now = std::cell::Cell::new(1000.0);
                let Parsed::Exit {
                    code,
                    stdout,
                    stderr,
                } = check::main_with(
                    checkout::root(),
                    &args,
                    "worker-check",
                    Some("80"),
                    |path, limit| {
                        let bytes = check::read_regular(path, limit)?;
                        if string(0) == "clock" && limit == check::SOURCE_LIMIT {
                            now.set(1031.0);
                        }
                        Ok(bytes)
                    },
                    || now.get(),
                )
                else {
                    panic!("exit")
                };
                Ok(J::Array(vec![
                    J::integer(code.into()),
                    J::string(stdout),
                    J::string(stderr),
                ]))
            }
            _ => panic!("unknown case"),
        }
        .unwrap_or_else(|e| {
            J::object(vec![
                ("code", J::string(e.code)),
                ("message", J::string(e.message)),
            ])
        });
        assert_eq!(result, expected, "{case:?}");
    }
}

#[test]
// agiw/windows_worker_receipt_check.py: def main(argv=None)
fn heartbeat_clock_after_source_read() {
    let temp = l18::Temp(urandom::mkdtemp("receipt-clock-").unwrap());
    let dir = temp.0.canonicalize().unwrap();
    let receipt = dir.join("heartbeat");
    let source = dir.join("source");
    let mut data = heartbeat();
    data.set("updated_unix", J::integer(1000));
    fs::write(&receipt, json::dumps(&data, json::DUMPS_COMPACT)).unwrap();
    fs::write(&source, b"x").unwrap();
    compare(&["cli", "clock"].map(|op| {
        J::Array(
            [
                op,
                "--receipt",
                receipt.to_str().unwrap(),
                "--expected-model",
                "m",
                "--worker-source",
                source.to_str().unwrap(),
            ]
            .map(J::string)
            .into(),
        )
    }));
}

#[test]
// windows_worker_receipt_check.py: def read_regular(path, limit)
fn deleted_cwd_read_regular() {
    if let Some(expected) = isolated::input() {
        let gone = std::env::current_dir().unwrap().join("gone");
        fs::create_dir(&gone).unwrap();
        std::env::set_current_dir(&gone).unwrap();
        fs::remove_dir(gone).unwrap();
        let error = check::read_regular("relative", 32).unwrap_err();
        assert_eq!(
            J::object(vec![
                ("code", J::string(error.code)),
                ("message", J::string(error.message)),
            ]),
            expected
        );
        return;
    }
    let case = J::Array(["deleted_cwd", "relative", "32"].map(J::string).into());
    let expected = l18::oracle(SCRIPT, &[case]);
    let home = l18::Temp(urandom::mkdtemp("agiw-receipt-").expect("mkdtemp"));
    isolated::run(&home.0, home.0.to_str().unwrap(), &expected[0], None);
}

#[test]
// windows_worker_receipt_check.py: def validate_job_receipt(receipt, *, expected_worker, expected_model=None, job_id=None, now=None)
fn evidence() {
    let (mut seed, count) = l18::fuzz();
    let digest = J::string("a".repeat(64));
    let mutations = [
        J::Null,
        J::Bool(false),
        J::Bool(true),
        J::integer(0),
        J::integer(1),
        J::Float(1.0),
        J::Float(2.0),
        J::string(""),
        J::string("m"),
        J::string("λ".repeat(201)),
        J::object(vec![]),
        J::Array(vec![J::string("m"), J::Null]),
        J::Array(vec![J::string("m"); 65]),
        J::integer(1_001),
        J::integer(999),
    ];
    let mut cases = vec![];
    let fields = [
        "kind",
        "schema_version",
        "worker_id",
        "job_id",
        "model",
        "outcome",
        "route",
        "workerCommit",
        "reportStored",
        "runId",
        "reportSha256",
        "reportPath",
        "started_unix",
        "finished_unix",
    ];
    let hb = [
        "scope",
        "workerVersion",
        "schema_version",
        "status",
        "models",
        "worker_version",
        "updated_unix",
    ];
    for i in 0..count + 25 {
        let mut r = receipt();
        let mut h = heartbeat();
        let mut now = J::integer(1000);
        let mut expected = digest.clone();
        let mut actual = digest.clone();
        match i {
            0..=13 => {
                if let J::Object(v) = &mut r {
                    v.retain(|(k, _)| k != fields[i]);
                }
            }
            14 => h.set("scope", J::string("local-observer")),
            15 => h = J::Null,
            16 => now = J::Float(1000.001),
            17 => now = J::integer(1299),
            18 => now = J::integer(1300),
            19 => now = J::integer(997),
            20 => now = J::Integer("9".repeat(500)),
            21 => {
                now = J::integer(1 << 100);
                h.set("updated_unix", J::integer((1 << 100) - 31));
            }
            22 => {
                let mut route = r.get("route").unwrap().clone();
                route.set("reason", J::string("jev-not-applicable"));
                r.set("route", route);
                r.set("program", J::string("repo-patch"));
            }
            23 => {}
            24 => {
                let raw = format!(r#""{}\ud800""#, "x".repeat(199));
                let model = check::parse_receipt(raw.as_bytes()).expect("model");
                r.set("model", model.clone());
                let path = format!(r#""{}\udfff""#, "x".repeat(4095));
                r.set(
                    "reportPath",
                    check::parse_receipt(path.as_bytes()).expect("path"),
                );
                h.set("models", J::Array(vec![J::string("m"), model]));
            }
            _ => {
                let mut index = |n: usize| l18::next(&mut seed) as usize % n;
                let mut pick = |n: usize| (index(n), mutations[index(mutations.len())].clone());
                let (f, v) = pick(fields.len());
                r.set(fields[f], v);
                let (f, v) = pick(hb.len());
                h.set(hb[f], v);
                let (f, v) = pick(5);
                match f {
                    0 => actual = v,
                    1 => expected = v,
                    2 => now = v,
                    3 => expected = J::Null,
                    _ => actual = J::Null,
                }
            }
        }
        cases.push(J::Array(vec![
            J::string("claims"),
            r,
            h,
            now,
            actual,
            expected,
        ]));
    }
    compare(&cases);
}

#[test]
// windows_worker_receipt_check.py: def parse_receipt(raw)
fn strict_decoder() {
    let (mut seed, count) = l18::fuzz();
    let corpus = [
        r#"{"k":0,"k":true}"#,
        r#"{"o":{"a":3,"\u0061":2}}"#,
        "Infinity",
        "-Infinity",
        "NaN",
        "",
        "[1,]",
        r#"{"k":3,}"#,
        "null",
        "[]",
        r#"{"é":"😀"}"#,
        "[1e999]",
        "true false",
        "[\n",
    ];
    let mut cases: Vec<_> = corpus
        .iter()
        .map(|raw| J::Array(vec![J::string("parse"), J::string(raw)]))
        .collect();
    for _ in 0..count {
        let key = l18::next(&mut seed) % 5;
        let value = corpus[l18::next(&mut seed) as usize % corpus.len()];
        let raw = format!(r#"{{"1":2,"{key}":{value}}}"#);
        cases.push(J::Array(vec![J::string("parse"), J::string(raw)]));
    }
    for raw in [
        r#"{"\ud800":"\udfff"}"#,
        r#"{"\ud800":1,"\ud800":2}"#,
        r#"["\udfff",NaN]"#,
        r#"["\udfff",]"#,
    ] {
        assert_eq!(check::parse_text(raw), check::parse_receipt(raw.as_bytes()));
        cases.push(J::Array(vec![J::string("parse"), J::string(raw)]));
    }
    compare(&cases);
}

#[test]
// windows_worker_receipt_check.py: def read_regular(path, limit)
fn bounded_reads_and_cli() {
    let temp = l18::Temp(urandom::mkdtemp("worker-check-").expect("mkdtemp"));
    let dir = temp.0.canonicalize().expect("temp");
    let path = |s: &str| dir.join(s).to_str().unwrap().to_owned();
    let json = |v: &J| json::dumps(v, json::DUMPS_COMPACT);
    fs::write(path("job"), json(&receipt())).unwrap();
    fs::write(path("heartbeat"), json(&heartbeat())).unwrap();
    fs::write(path("source"), "hello").unwrap();
    symlink(path("source"), path("link")).unwrap();
    symlink(&dir, path("sub")).unwrap();
    let mut cases = vec![];
    for (s, n) in [
        ("source", 5),
        ("source", 4),
        ("link", 8),
        ("sub/source", 8),
        ("", 99),
        ("missing", 99),
    ] {
        cases.push(J::Array(vec![
            J::string("read"),
            J::string(path(s)),
            J::string(n.to_string()),
        ]));
    }
    for windows in [true, false] {
        cases.push(J::Array(vec![
            J::string("identity"),
            J::string(path("source")),
            J::Bool(windows),
        ]));
    }
    let job = path("job");
    let deep = path("deep");
    fs::write(&deep, "[".repeat(12000) + "0" + &"]".repeat(12000)).unwrap();
    let hb = path("heartbeat");
    let source = path("source");
    let digest = sha256::hexdigest(b"hello");
    for args in [
        vec![],
        vec!["--help"],
        vec!["--mode", "bad"],
        vec![
            "--receipt",
            &deep,
            "--expected-model",
            "m",
            "--worker-source",
            &source,
        ],
        vec![
            "--mode",
            "job",
            "--receipt",
            &deep,
            "--expected-model",
            "m",
            "--expected-worker",
            "unit",
        ],
        vec!["--mode", "job", "--receipt", &job, "--expected-model", "m"],
        vec![
            "--mode",
            "job",
            "--receipt",
            &job,
            "--expected-model",
            "m",
            "--expected-worker",
            "unit",
        ],
        vec![
            "--mode",
            "job",
            "--receipt",
            &job,
            "--expected-model",
            "z",
            "--expected-worker",
            "unit",
        ],
        vec![
            "--mode",
            "job",
            "--receipt",
            &source,
            "--expected-model",
            "m",
            "--expected-worker",
            "unit",
        ],
        vec![
            "--receipt",
            &hb,
            "--expected-model",
            "m",
            "--worker-source",
            &source,
            "--expected-sha256",
            &digest,
        ],
        vec!["--receipt", &source, "--expected-model", "m"],
        vec!["--receipt", &hb, "--expected-model", "m"],
    ] {
        cases.push(J::Array(
            std::iter::once("cli").chain(args).map(J::string).collect(),
        ));
    }
    compare(&cases);
}

#[test]
fn job_receipt_limit_regression() {
    let temp = l18::Temp(urandom::mkdtemp("worker-check-").unwrap());
    let path = temp.0.canonicalize().unwrap().join("receipt");
    let limit = 262_144 * 12 + 256 * 1024;
    for (mode, size, expected) in [
        ("heartbeat", 65_537, 2),
        ("job", limit + 1, 2),
        ("job", limit, 0),
    ] {
        let row = if mode == "job" {
            receipt()
        } else {
            heartbeat()
        };
        let mut bytes = json::dumps(&row, json::DUMPS_COMPACT).into_bytes();
        bytes.resize(size, b' ');
        fs::write(&path, bytes).unwrap();
        let args = [
            "--mode",
            mode,
            "--receipt",
            path.to_str().unwrap(),
            "--expected-worker",
            "unit",
            "--expected-model",
            "m",
        ];
        let Parsed::Exit { code, stdout, .. } =
            check::main(checkout::root(), &args, "worker-check", Some("80"))
        else {
            panic!("exit")
        };
        assert_eq!(code, expected, "{mode} {size} {stdout}");
    }
}
