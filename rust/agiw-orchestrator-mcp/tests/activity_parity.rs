#[path = "activity/collection.rs"]
mod collection;
#[path = "activity/evidence.rs"]
mod evidence;
#[path = "activity/fixtures.rs"]
mod fixtures;
mod fuzz_support;
#[path = "activity/readers.rs"]
mod readers;
#[path = "activity/review.rs"]
mod review;

use agiw_orchestrator_mcp::activity::{self, ActivityError, Listing};
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null},
};
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use fuzz_support::{soup, XorShift64Star};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};

const SCRIPT: &str = r#"
import contextlib, io, json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import activity as a
assert sys.implementation.name == "cpython" and sys.version_info[:3] == (3, 13, 18)

def listing(value):
    if value is None:
        return []
    result = a._Listing(map(Path, value["paths"]))
    for key in ("cut_mtime", "scan_cut", "read_failed"):
        setattr(result, key, value[key])
    return result

def project(value):
    if isinstance(value, a._Listing):
        return dict(paths=list(value), cut_mtime=value.cut_mtime, scan_cut=value.scan_cut, read_failed=value.read_failed)
    return value

def invoke(name, args):
    func = getattr(a, name)
    if name in ("_read_record", "_read_archive", "_read_retry"):
        return func(Path(args[0]))
    if name in ("_project_archive", "_project_monitor_receipt") and len(args) == 1:
        return func(a._read_archive(Path(args[0])), 0.0)
    if name == "_listing":
        args[0] = [(t, Path(p)) for t, p in args[0]]
    if name == "_history_source":
        args[2] = listing(args[2])
    if name == "_history_bound":
        return func(tuple(map(listing, args[0])), args[1], args[2], active_incomplete=args[3])
    if name == "_receipt_runs" and len(args) == 2:
        paths = listing(args[1])
        return [func(args[0], paths), project(paths)]
    if name in ("_live_rows", "_active_rows", "collect_activity"):
        observation = args.pop()
        a.telemetry.last_router_observation = lambda: observation
        if name == "_live_rows":
            if len(args) == 2:
                a._ACTIVE = Path(args.pop()) / "active.json"
            return [[run, layout, value] for (run, layout), value in func(*args).items()]
        if name == "collect_activity":
            if args[0] is None:
                a.time.time = lambda: args[2]
            return func(args[0], current_evidence=args[1])
    return project(func(*args))

for line in sys.stdin:
    name, args = json.loads(line)
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            result = ["ok", invoke(name, args)]
        except Exception as exc:
            result = [type(exc).__name__.upper(), str(exc)]
    print(json.dumps([result, out.getvalue(), err.getvalue()], default=str, separators=(",", ":")), flush=True)
"#;

struct Home(PathBuf);

impl Drop for Home {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Oracle {
    process: ChildGuard,
    output: BufReader<ChildStdout>,
    home: Home,
    counts: BTreeMap<String, usize>,
}

impl Oracle {
    // activity.py: def collect_activity(now=None, *, current_evidence=None)
    fn new() -> Self {
        let home = Home(mkdtemp("agiw-activity-"));
        let stderr = fs::File::create(home.0.join("stderr")).expect("oracle stderr");
        let mut process = ChildGuard(
            Command::new("python3")
                .args([
                    "-I",
                    "-B",
                    "-c",
                    SCRIPT,
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
                ])
                .env_clear()
                .env("PATH", std::env::var_os("PATH").expect("PATH"))
                .env("HOME", &home.0)
                .env("TMPDIR", &home.0)
                .current_dir(&home.0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(stderr)
                .spawn()
                .expect("start CPython 3.13.18"),
        );
        let output = BufReader::new(process.0.stdout.take().expect("stdout"));
        Self {
            process,
            output,
            home,
            counts: BTreeMap::new(),
        }
    }

    // activity.py: def collect_activity(now=None, *, current_evidence=None)
    fn home(&self) -> &Path {
        &self.home.0
    }

    // activity.py: def collect_activity(now=None, *, current_evidence=None)
    fn check(&mut self, name: &str, args: Vec<Value>, result: Result<Value, ActivityError>) {
        self.check_raw(
            name,
            &json::dumps(&Array(args), json::DUMPS_COMPACT),
            result,
        );
    }

    // activity.py: def collect_activity(now=None, *, current_evidence=None)
    fn check_raw(&mut self, name: &str, args: &str, result: Result<Value, ActivityError>) {
        self.compare(name, args, result, false);
    }

    // activity.py: def _live_rows(now)
    fn compare(
        &mut self,
        name: &str,
        args: &str,
        result: Result<Value, ActivityError>,
        normalize_output: bool,
    ) {
        let case = format!(r#"["{name}",{args}]"#);
        let input = self.process.0.stdin.as_mut().expect("stdin");
        writeln!(input, "{case}").expect("oracle request");
        let result = match result {
            Ok(v) => Array(vec![Value::string("ok"), v]),
            Err(error) => Array(vec![
                Value::string(error.code),
                Value::String(error.message),
            ]),
        };
        let actual = json::dumps(
            &Array(vec![result, Value::string(""), Value::string("")]),
            json::DUMPS_COMPACT,
        );
        let mut expected = String::new();
        self.output
            .read_line(&mut expected)
            .expect("oracle response");
        assert!(
            !expected.is_empty(),
            "oracle exited: {}",
            fs::read_to_string(self.home().join("stderr")).unwrap()
        );
        if normalize_output {
            let json::Parsed::Value(value) = json::loads(&expected, json::LOADS) else {
                panic!("invalid oracle response")
            };
            expected = json::dumps(&value, json::DUMPS_COMPACT) + "\n";
        }
        let index = self.counts.entry(name.to_string()).or_default();
        *index += 1;
        assert_eq!(actual + "\n", expected, "{name} case {index} {case:.700}");
    }
}

impl Drop for Oracle {
    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        drop(self.process.0.stdin.take());
        assert!(
            self.output.fill_buf().expect("stdout").is_empty(),
            "extra stdout"
        );
        let status = self.process.0.wait().expect("oracle exit");
        let errors = fs::read(self.home().join("stderr")).expect("stderr");
        assert_eq!(status.code(), Some(0));
        assert_eq!(errors, b"");
        for (name, n) in &self.counts {
            assert_eq!(
                *n,
                count() + fixed_cases(name),
                "direct parity checks for {name}"
            );
        }
    }
}

// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn fixed_cases(name: &str) -> usize {
    match name {
        "_read_record" | "_read_archive" | "_read_retry" => 27,
        "_listing" => 12,
        "_age" => 19,
        "_per_run_names" | "_read_actives" | "_archive_files" | "_receipt_files" => 23,
        "_project_monitor_receipt" => 35,
        "_role_identity_only"
        | "_verified_stage_call"
        | "_completion_evidence"
        | "_completion_owner_bound"
        | "_project_archive" => 24,
        _ => 16,
    }
}

// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn count() -> usize {
    std::env::var("AGIW_FUZZ_CASES").map_or(128, |s| s.parse().expect("cases"))
}

struct Rng(XorShift64Star);

impl Rng {
    // CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
    fn new() -> Self {
        let seed =
            std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
        Self(XorShift64Star::new(seed))
    }

    // CPython 3.13, Lib/random.py: def _randbelow_with_getrandbits(self, n)
    fn pick(&mut self, n: usize) -> usize {
        self.0.below(n)
    }
}

// activity.py: def current_run_evidence(evidence, now)
fn noise(rng: &mut Rng) -> Value {
    match rng.pick(13) {
        0 => Null,
        1 => Bool(rng.pick(2) == 0),
        2 => Value::integer(rng.pick(9) as i128 - 3),
        3 => Value::integer((1 << 53) + rng.pick(7) as i128 - 3),
        4 => Value::Integer("9".repeat(400)),
        5 => Float(rng.pick(2000) as f64 / 1000.0),
        6 => Float(-0.0),
        7 => Array(vec![Null, Bool(true)]),
        8 => Value::object(vec![("extra", Null)]),
        9 => Value::String("a".repeat(rng.pick(4) + 62)),
        _ => Value::String(soup(&mut rng.0, 12)),
    }
}

// activity.py: def _listing(rows, scan_cut)
fn path_value(path: &Path) -> Value {
    Value::string(path.to_str().expect("temporary path"))
}

// activity.py: def _listing(rows, scan_cut)
fn listing_value(listing: &Listing) -> Value {
    Value::object(vec![
        (
            "paths",
            Array(listing.paths.iter().map(|p| path_value(p)).collect()),
        ),
        ("cut_mtime", listing.cut_mtime.map_or(Null, Float)),
        ("scan_cut", Bool(listing.scan_cut)),
        ("read_failed", Bool(listing.read_failed)),
    ])
}

#[test]
// activity.py: def _project_archive(record, now)
fn projection_matches_python() {
    let mut oracle = Oracle::new();
    let mut cases = fixtures::projection_cases(&mut Rng::new(), count());
    for date in [
        "0001-01-01T00:00:00.000004+00:00",
        "2256-01-01T00:00:00.000001Z",
        "9999-01-01T00:00:00.000016+00:00",
        "2026-07-11T12:34:56:9Z",
        "20260711T12345678Z",
        "2026-07-11T12:34:56.123456abc+00:00",
        "2026-07-11T12:34:56xZ",
        "2026-07-11T12:34:56.xxZ",
        "2026-W27-1T12123456+000000",
        "2026W257T12:123456Z",
        "2026W25712:12.1234567-02",
    ] {
        let mut receipt = fixtures::receipt("dated", 0.0, &"e".repeat(64));
        receipt.set("finishedAt", Value::string(date));
        cases.push((
            "_project_monitor_receipt",
            vec![receipt, Float(1_700_000_000.0)],
        ));
    }
    for (name, args) in cases {
        let result = projection(name, &args);
        oracle.check(name, args, result);
    }
}

// activity.py: def _project_archive(record, now)
fn projection(name: &str, args: &[Value]) -> Result<Value, ActivityError> {
    use agiw_orchestrator_mcp::eci_fast_check::values::{number, text};
    let value = &args[0];
    let result = match name {
        "_role_identity_only" => {
            activity::role_identity_only(value, text(&args[1]), text(&args[2]))
        }
        "_verified_stage_call" => {
            activity::verified_stage_call(value, text(&args[1]), text(&args[2]), &args[3])
        }
        "_completion_evidence" => Ok(activity::completion_evidence(value)),
        "_completion_owner_bound" => {
            activity::completion_owner_bound(value, &args[1], text(&args[2]), text(&args[3]))
                .map(|bound| Some(Bool(bound)))
        }
        "_project_archive" => activity::project_archive(value, number(&args[1]).unwrap()),
        "_project_monitor_receipt" => {
            activity::project_monitor_receipt(value, number(&args[1]).unwrap())
        }
        _ => unreachable!("projection case"),
    };
    result.map(|value| value.unwrap_or(Null))
}
