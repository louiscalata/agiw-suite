mod checkout;
mod fuzz_support;
mod leaf_oracle;
mod python_version;

use agiw_orchestrator_mcp::jev_connection::{
    bundled_helper, check_state, default_helper, key_status, Association, Credential,
    CredentialState, HelperOutput, JevConnection, ProbeState,
};
use agiw_orchestrator_mcp::json::{self, Value};
use fuzz_support::{soup, XorShift64Star};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

const ORACLE: &str = r#"
import json, os, subprocess, sys, threading
from pathlib import Path
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
import jev_connection as j

def credential(revision):
    if revision is None:
        return j.Credential()
    if revision == "":
        return j.Credential(j.CredentialState.UNCONFIGURED)
    return j.Credential(j.CredentialState.CONFIGURED, revision)

def evidence(c):
    return [c._credential.state.name, c._credential.revision, c._probe.state.name,
            c._probe.revision, c._probe.result, c._snapshot_locked()]

def finished(result):
    c = j.JevConnection("fixture")
    c._transition_locked("observe", credential=credential("A"))
    c._transition_locked("start")
    c._transition_locked("finish", revision="A", result=result)
    try:
        return c._snapshot_locked()
    except KeyError as exc:
        return [type(exc).__name__, exc.args[0]]

def receipts(code, raw):
    c = j.JevConnection("fixture")
    helper = None if code is None else SimpleNamespace(returncode=code, stdout=bytes.fromhex(raw))
    c._helper_command = lambda *args, **kw: helper
    status = c.status()
    observed = evidence(c)
    c._key_status = lambda: credential("A")
    c._transition_locked("observe", credential=c._key_status())
    c._transition_locked("start")
    c._run_probe("A")
    return [status, observed, evidence(c)]

def sequence(steps):
    c = j.JevConnection("fixture")
    class Worker:
        def __init__(self, *, target, args, name, daemon):
            assert name == "JevConnectionCheck" and daemon
            self.target, self.args, self.alive = target, args, False
        def start(self):
            if op == "fail":
                raise RuntimeError("synthetic start failure")
            self.alive = True
        def is_alive(self):
            return self.alive
    j.threading = SimpleNamespace(Thread=Worker, Lock=threading.Lock)
    def check(command, *, timeout=1.5):
        nonlocal current
        if command == "status-revision":
            assert timeout == 1.5
            if current == "<timeout>":
                raise subprocess.TimeoutExpired(command, timeout)
            if current is None:
                return None
            status = {"configured": bool(current), "available": True, "revision": current or None}
            return SimpleNamespace(returncode=0, stdout=json.dumps(status).encode())
        assert command == "check" and timeout == 35.0
        calls.append(command)
        current = during
        calls.append(c.request_check())
        current = after
        if result == "<timeout>":
            raise subprocess.TimeoutExpired(command, timeout)
        return SimpleNamespace(returncode=0, stdout=json.dumps({"state": result}).encode())
    c._helper_command = check
    trace = []
    for op, current, during, after, result in steps:
        calls = []
        try:
            if op == "status":
                answer = c.status()
            elif op in ("request", "fail"):
                answer = c.request_check()
            elif op == "run":
                answer = None
                if c._worker and c._worker.is_alive():
                    w = c._worker
                    answer = w.target(*w.args)
                    w.alive = False
            else:
                answer = c._transition_locked(op, revision=current, result=result)
        except ValueError as exc:
            answer = type(exc).__name__.upper()
        pending = c._worker.args[0] if c._worker and c._worker.is_alive() else None
        trace.append([answer, calls, pending, evidence(c)])
    return trace

def bundle(darwin, module, exists):
    j.os = SimpleNamespace(name="posix", uname=lambda: SimpleNamespace(sysname="Darwin" if darwin else "Linux"))
    j.__file__ = os.fsdecode(bytes(module))
    Path.resolve = lambda self: self
    Path.is_file = lambda self: exists
    path = j._default_helper()
    return list(os.fsencode(str(path))) if path is not None else None

def unavailable(path):
    if isinstance(path, list):
        path = os.fsdecode(bytes(path))
    c = j.JevConnection(path)
    return [c.status(), c.request_check()]

def inherited_pipes(path):
    c = j.JevConnection(path)
    before, after = c.status(), c.status()
    report = subprocess.check_output([path, "report"], timeout=10)
    return [before, after, report.decode()]

for line in sys.stdin:
    kind, args = json.loads(line)
    answer = {"receipts":receipts, "sequence":sequence, "bundle":bundle, "unavailable":unavailable,
              "finished":finished, "inherited_pipes":inherited_pipes}[kind](*args)
    print(json.dumps(answer, sort_keys=True, separators=(",",":")))
"#;

const STATES: &[&str] = &[
    "connected",
    "not-configured",
    "auth-failed",
    "rate-limited",
    "network-error",
    "invalid-response",
    "unavailable",
    "error",
];

#[derive(Default)]
struct Cases {
    input: String,
    answers: Vec<String>,
}

impl Cases {
    // jev_connection.py: def _snapshot_locked(self) -> dict[str, Any]
    fn add(&mut self, kind: &str, args: Vec<Value>, answer: Value) {
        let case = Value::Array(vec![Value::string(kind), Value::Array(args)]);
        self.input
            .push_str(&json::dumps(&case, json::DUMPS_COMPACT));
        self.input.push('\n');
        self.answers
            .push(json::dumps(&answer, json::DUMPS_COMPACT_SORTED));
    }

    // jev_connection.py: def _snapshot_locked(self) -> dict[str, Any]
    fn compare(self) {
        leaf_oracle::compare(ORACLE, &self.input, self.answers);
    }
}

// jev_connection.py: def _key_status(self) -> Credential | None
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// jev_connection.py: def _key_status(self) -> Credential | None
fn credential(revision: Option<&str>) -> Option<Credential> {
    Some(match revision {
        Some("<timeout>") => return None,
        None => Credential::default(),
        Some("") => Credential {
            state: CredentialState::Unconfigured,
            revision: None,
        },
        Some(text) => Credential {
            state: CredentialState::Configured,
            revision: Some(text.into()),
        },
    })
}

// jev_connection.py: def _snapshot_locked(self) -> dict[str, Any]
fn evidence(a: &Association) -> Value {
    Value::Array(vec![
        Value::string(match a.credential.state {
            CredentialState::Unavailable => "UNAVAILABLE",
            CredentialState::Unconfigured => "UNCONFIGURED",
            CredentialState::Configured => "CONFIGURED",
        }),
        a.credential
            .revision
            .as_deref()
            .map_or(Value::Null, Value::string),
        Value::string(match a.probe.state {
            ProbeState::NotRun => "NOT_RUN",
            ProbeState::Checking => "CHECKING",
            ProbeState::Finished => "FINISHED",
        }),
        a.probe
            .revision
            .as_deref()
            .map_or(Value::Null, Value::string),
        a.probe.result.as_deref().map_or(Value::Null, Value::string),
        a.snapshot_locked(),
    ])
}

// jev_connection.py: def _run_probe(self, revision: str) -> None
fn receipts(cases: &mut Cases, code: Option<i32>, raw: &[u8]) {
    let hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    let output = code.map(|returncode| HelperOutput {
        returncode,
        stdout: raw.to_vec(),
    });
    let mut a = Association::default();
    a.observe(Some(key_status(output.as_ref())));
    let status = a.snapshot_locked();
    let observed = evidence(&a);
    let revision = a
        .start_check(credential(Some("A")), false)
        .expect("configured");
    a.finish(&revision, check_state(output.as_ref()));
    cases.add(
        "receipts",
        vec![
            code.map_or(Value::Null, |v| Value::integer(v.into())),
            Value::string(hex),
        ],
        Value::Array(vec![status, observed, evidence(&a)]),
    );
}

#[test]
// jev_connection.py: def _key_status(self) -> Credential | None
fn helper_receipts_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    for raw in [
        r#"{"configured":true,"available":true,"revision":"A:0-z"}"#,
        r#"{"state":"connected"}"#,
    ] {
        for code in [None, Some(-9), Some(0), Some(1)] {
            for len in [raw.len(), 1023, 1024, 1025] {
                let padded = format!("{raw:len$}");
                receipts(&mut cases, code, padded.as_bytes());
            }
        }
        for suffix in [b"\xff".as_slice(), b"\0", b"\r\n", b"{}", b"\xc2"] {
            receipts(&mut cases, Some(0), &[raw.as_bytes(), suffix].concat());
        }
    }
    for raw in [
        "",
        "null",
        "true",
        "NaN",
        "[]",
        "{}",
        "{",
        r#"{"state":[]}"#,
        r#"{"state":{}}"#,
        r#"{"state":"start-failed"}"#,
        r#"{"state":"idle"}"#,
        r#"{"state":"checking"}"#,
        r#"{"state":"connected","extra":false}"#,
        r#"{"state":"bad","state":"connected"}"#,
        r#"{"state":"connected","state":null}"#,
        r#"{"\u0073tate":"c\u006fnnected"}"#,
        r#"{"configured":true,"available":true}"#,
        r#"{"configured":false,"configured":true,"available":true,"revision":"A"}"#,
        r#"{"configured":true,"available":true,"revision":"A","extra":1}"#,
        r#"{"configured":true,"available":true,"revision":"\ud800"}"#,
        r#"{"configured":true,"available":true,"revision":"\u0041"}"#,
    ] {
        receipts(&mut cases, Some(0), raw.as_bytes());
    }
    for state in STATES {
        receipts(
            &mut cases,
            Some(0),
            format!(r#"{{"state":"{state}"}}"#).as_bytes(),
        );
    }
    for configured in ["true", "false", "0", "1", "null"] {
        for available in ["true", "false", "1", "null"] {
            for revision in [
                "null",
                "false",
                "0",
                "[]",
                "{}",
                r#""""#,
                r#""a:b-C9""#,
                r#""_""#,
                r#""a\n""#,
                r#""é""#,
            ] {
                let raw = format!(
                    r#"{{"available":{available},"revision":{revision},"configured":{configured}}}"#
                );
                receipts(&mut cases, Some(0), raw.as_bytes());
            }
        }
    }
    for len in [1, 127, 128, 129] {
        let revision = "Z".repeat(len);
        let raw = format!(r#"{{"configured":true,"available":true,"revision":"{revision}"}}"#);
        receipts(&mut cases, Some(0), raw.as_bytes());
    }
    for _ in 0..count {
        let junk = soup(&mut rng, 8);
        let length = rng.below(135);
        let valid: String = (0..length)
            .map(|_| char::from(*rng.choice(b"ABaz90:-")))
            .collect();
        let revision = match rng.below(4) {
            0 => Value::Null,
            1 => Value::string(junk.clone()),
            _ => Value::string(valid),
        };
        let mut payload = Value::object(vec![
            ("configured", Value::Bool(rng.below(4) != 0)),
            ("available", Value::Bool(rng.below(5) != 0)),
            ("revision", revision),
        ]);
        if rng.below(4) == 0 {
            payload.set(
                rng.choice(&["configured", "available", "revision", "extra"]),
                Value::string(&junk),
            );
        }
        let state = match rng.below(5) {
            0 => Value::string(&junk),
            1 => Value::integer(rng.below(4) as i128),
            2 => Value::Array(vec![Value::string(&junk)]),
            _ => Value::string(rng.choice(STATES)),
        };
        for value in [payload, Value::object(vec![("state", state)])] {
            let mut raw = json::dumps(&value, json::DUMPS_COMPACT).into_bytes();
            match rng.below(8) {
                0 => raw.truncate(rng.below(raw.len())),
                1 => raw.resize(1023 + rng.below(3), b' '),
                2 => raw.insert(rng.below(raw.len()), rng.below(256) as u8),
                _ => {}
            }
            receipts(
                &mut cases,
                *rng.choice(&[Some(0), Some(0), Some(0), Some(2), None]),
                &raw,
            );
        }
        receipts(&mut cases, Some(0), junk.as_bytes());
    }
    cases.compare();
}

type Step<'a> = (
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
);

// jev_connection.py: def request_check(self) -> dict[str, Any]
fn sequence(cases: &mut Cases, steps: &[Step<'_>]) {
    let mut a = Association::default();
    let mut pending = None;
    let mut input = Vec::new();
    let mut trace = Vec::new();
    for &(op, current, during, after, result) in steps {
        input.push(Value::Array(vec![
            Value::string(op),
            current.map_or(Value::Null, Value::string),
            during.map_or(Value::Null, Value::string),
            after.map_or(Value::Null, Value::string),
            Value::string(result),
        ]));
        let mut calls = Vec::new();
        let answer = match op {
            "status" => {
                a.observe(credential(current));
                a.snapshot_locked()
            }
            "request" | "fail" => {
                if let Some(revision) = a.start_check(credential(current), pending.is_some()) {
                    if op == "fail" {
                        a.finish(&revision, "start-failed");
                    } else {
                        pending = Some(revision);
                    }
                }
                a.snapshot_locked()
            }
            "run" => {
                if let Some(revision) = pending.take() {
                    if a.can_probe(credential(current), &revision) {
                        calls.push(Value::string("check"));
                        assert_eq!(a.start_check(credential(during), true), None);
                        calls.push(a.snapshot_locked());
                        a.observe(credential(after));
                        a.finish(
                            &revision,
                            if result == "<timeout>" {
                                check_state(None)
                            } else {
                                result
                            },
                        );
                    }
                }
                Value::Null
            }
            _ => match a.transition_locked(op, None, current, Some(result)) {
                Ok(()) => Value::Null,
                Err(code) => Value::string(code),
            },
        };
        trace.push(Value::Array(vec![
            answer,
            Value::Array(calls),
            pending.as_deref().map_or(Value::Null, Value::string),
            evidence(&a),
        ]));
    }
    cases.add("sequence", vec![Value::Array(input)], Value::Array(trace));
}

// jev_connection.py: def _snapshot_locked(self) -> dict[str, Any]
fn invalid_finished_result(result: &str) {
    python_version::require_python();
    let mut cases = Cases::default();
    cases.add(
        "finished",
        vec![Value::string(result)],
        Value::Array(vec![Value::string("KeyError"), Value::string(result)]),
    );
    cases.compare();

    let mut a = Association::default();
    let revision = a
        .start_check(credential(Some("A")), false)
        .expect("configured");
    a.finish(&revision, result);
    a.snapshot_locked();
}

#[test]
#[should_panic(expected = "validated check state")]
fn finished_idle_matches_python() {
    invalid_finished_result("idle");
}

#[test]
#[should_panic(expected = "validated check state")]
fn finished_checking_matches_python() {
    invalid_finished_result("checking");
}

#[test]
// jev_connection.py: def _key_status(self) -> Credential | None
fn helper_timeouts_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let slow = Some("<timeout>");
    let status = ("status", slow, None, None, "connected");
    let request = ("request", slow, None, None, "connected");
    sequence(
        &mut cases,
        &[
            status,
            request,
            ("request", Some("A"), None, None, "connected"),
            status,
            ("run", slow, slow, slow, "connected"),
            status,
            request,
            ("run", slow, slow, slow, "<timeout>"),
            status,
            ("status", None, None, None, "connected"),
            status,
        ],
    );
    cases.compare();
}

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove helper fixtures");
    }
}

#[test]
// jev_connection.py: def _helper_command(self, command: str, *, timeout: float = 1.5) -> subprocess.CompletedProcess[bytes] | None
fn timeout_closes_inherited_pipes_like_python() {
    use std::os::unix::fs::PermissionsExt;

    python_version::require_python();
    let dir = Scratch(agiw_orchestrator_mcp::urandom::mkdtemp("jev-pipes-").expect("mkdtemp"));
    let path = dir.0.join("helper");
    let python = leaf_oracle::run(
        Command::new(python_version::python()).args([
            "-IBS",
            "-c",
            "import sys; print(sys.executable)",
        ]),
        "",
    );
    let script = r#"
import os, sys, time
from pathlib import Path
os.chdir(Path(__file__).parent)
def wait(path):
    deadline = time.monotonic() + 6
    while not path.exists():
        if time.monotonic() >= deadline:
            sys.exit("pipe handshake timed out")
        time.sleep(0.01)

primed, release, result = map(Path, ("primed", "release", "result"))
if sys.argv[1] == "report":
    release.touch()
    wait(result)
    print(result.read_text(), end="")
    for path in (primed, release, result):
        path.unlink()
elif not primed.exists():
    primed.touch()
    print('{"configured":true,"available":true,"revision":"A"}')
elif os.fork() == 0:
    wait(release)
    closed = []
    for fd in (1, 2):
        try:
            os.write(fd, b"x")
        except BrokenPipeError:
            closed.append(fd)
    Path("writing").write_text(str(closed))
    os.replace("writing", result)
    os._exit(0)
"#;
    fs::write(&path, format!("#!{} -IBS\n{script}", python.trim())).expect("write helper");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).expect("executable helper");
    let connection = JevConnection::new(&dir.0, Some(&path));
    let before = connection.status();
    let after = connection.status();
    let report = leaf_oracle::run(Command::new(&path).arg("report"), "");
    let mut cases = Cases::default();
    cases.add(
        "inherited_pipes",
        vec![Value::string(path.to_str().expect("fixture path"))],
        Value::Array(vec![before, after, Value::string(report)]),
    );
    cases.compare();
}

#[test]
// jev_connection.py: def _transition_locked(self, event: str, *, credential: Credential | None = None, revision: str | None = None, result: str | None = None) -> None
fn association_sequences_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    let a = Some("A");
    let b = Some("B");
    let observations = [a, a, b, Some(""), None];
    let request = ("request", a, None, None, "connected");
    let run = ("run", a, a, a, "connected");
    let status = ("status", a, None, None, "connected");
    sequence(
        &mut cases,
        &[
            status,
            ("fail", a, None, None, "error"),
            status,
            request,
            request,
            ("finish", b, None, None, "auth-failed"),
            run,
            status,
            ("finish", a, None, None, "error"),
            ("unknown", None, None, None, "error"),
            ("reset", None, None, None, "error"),
            status,
        ],
    );
    for &state in STATES {
        for change in [a, b, None, Some("")] {
            for (before, during, after) in [(change, a, a), (a, change, a), (a, a, change)] {
                sequence(
                    &mut cases,
                    &[
                        request,
                        ("run", before, during, after, state),
                        status,
                        ("status", change, None, None, state),
                        status,
                        request,
                        run,
                    ],
                );
            }
        }
    }
    sequence(
        &mut cases,
        &[
            request,
            ("status", b, None, None, "error"),
            ("request", b, None, None, "error"),
            status,
            request,
            run,
            request,
            run,
        ],
    );
    for _ in 0..count {
        let mut steps = vec![request];
        for _ in 0..(5 + rng.below(20)) {
            steps.push((
                *rng.choice(&[
                    "status", "request", "request", "run", "run", "run", "fail", "reset", "finish",
                    "bad",
                ]),
                *rng.choice(&observations),
                *rng.choice(&observations),
                *rng.choice(&observations),
                *rng.choice(STATES),
            ));
        }
        sequence(&mut cases, &steps);
    }
    cases.compare();
}

// jev_connection.py: def _default_helper() -> Path | None
fn path_bytes(raw: &[u8]) -> Value {
    Value::Array(raw.iter().map(|&b| Value::integer(b.into())).collect())
}

#[test]
// jev_connection.py: def _default_helper() -> Path | None
fn default_helper_resolves_module_directory() {
    use std::os::unix::fs::symlink;

    let tmp = Scratch(agiw_orchestrator_mcp::urandom::mkdtemp("jev-bundle-").expect("mkdtemp"));
    let contents = tmp.0.join("Example.app/Contents");
    let resources = contents.join("Resources");
    let module = resources.join("jev_connection.py");
    fs::create_dir_all(&resources).unwrap();
    fs::write(&module, []).unwrap();
    fs::create_dir(contents.join("MacOS")).unwrap();
    fs::write(contents.join("MacOS/JevKeychain"), []).unwrap();
    let alias = tmp.0.join("alias");
    symlink("Example.app/Contents/Resources", &alias).unwrap();
    let checkout = tmp.0.join("checkout");
    fs::create_dir(&checkout).unwrap();
    symlink(&module, checkout.join("jev_connection.py")).unwrap();
    let mut roots = vec![
        alias,
        checkout,
        resources.clone(),
        resources.join(OsStr::from_bytes(b"missing-\xff/..")),
        tmp.0.join("Other.app/Contents/Resources"),
        tmp.0.clone(),
    ];
    let (mut rng, count) = corpus();
    let fixed = roots.len();
    for _ in 0..count {
        let base = rng.choice(&roots[..fixed]);
        roots.push(base.join(format!("missing-{}/..", rng.next_u64())));
    }
    let cases: Vec<_> = roots
        .iter()
        .map(|p| path_bytes(p.as_os_str().as_bytes()))
        .collect();
    let replies = leaf_oracle::run(
        Command::new(python_version::python())
            .args([
                "-IB",
                "-c",
                include_str!("jev_connection_default_helper.pyfragment"),
            ])
            .arg(checkout::root())
            .env_clear()
            .current_dir(&tmp.0),
        &json::dumps(&Value::Array(cases), json::DUMPS_COMPACT),
    );
    assert_eq!(roots.len(), replies.lines().count());
    for (root, reply) in roots.iter().zip(replies.lines()) {
        let helper = default_helper(root);
        assert_eq!(
            json::Parsed::Value(
                helper.map_or(Value::Null, |p| path_bytes(p.as_os_str().as_bytes()))
            ),
            json::loads(reply, json::LOADS),
            "{root:?}"
        );
    }
}

#[test]
// jev_connection.py: def _default_helper() -> Path | None
fn helper_discovery_matches_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let mut paths = vec![
        "/Contents/Resources/jev_connection.py".to_owned(),
        "/Example.app/Contents/Resources/jev_connection.py".to_owned(),
        "/Apps//Example.app///Contents/Resources/jev_connection.py".to_owned(),
        "//Apps/./Example.app/Contents//Resources/jev_connection.py".to_owned(),
        "///Example.app/Contents/Resources/jev_connection.py".to_owned(),
        "/Example.app/Contents/MacOS/jev_connection.py".to_owned(),
        "/Resources/jev_connection.py".to_owned(),
        "/checkout/jev_connection.py".to_owned(),
    ];
    for _ in 0..count {
        let prefix = soup(&mut rng, 5).replace('/', "-");
        let contents = rng.choice(&["Contents", "contents", "Contents ", "Contents"]);
        let resources = rng.choice(&["Resources", "Resources", "resources", "Resource"]);
        paths.push(format!(
            "/Test{prefix}.app/{contents}/{resources}/jev_connection.py"
        ));
    }
    let non_utf8: &[&[u8]] = &[
        b"/Apps/Example-\xff.app/Contents/Resources/jev_connection.py",
        b"/Apps//Example-\xff.app///Contents/Resources/jev_connection.py",
        b"//Apps/./Example-\xff.app/Contents/Resources/jev_connection.py",
        b"///Apps/Example-\xff.app/Contents/Resources/jev_connection.py",
        b"./Example-\xff.app/../Contents/Resources/jev_connection.py/",
        b"./Contents/Resources/jev-\xff",
    ];
    for raw in paths
        .iter()
        .map(String::as_bytes)
        .chain(non_utf8.iter().copied())
    {
        let path = Path::new(OsStr::from_bytes(raw));
        for darwin in [true, false] {
            for exists in [true, false] {
                let candidate = bundled_helper(darwin, path).filter(|_| exists);
                cases.add(
                    "bundle",
                    vec![Value::Bool(darwin), path_bytes(raw), Value::Bool(exists)],
                    candidate.map_or(Value::Null, |p| path_bytes(p.as_os_str().as_bytes())),
                );
            }
        }
    }
    cases.compare();
}

#[test]
// jev_connection.py: def _helper_command(self, command: str, *, timeout: float = 1.5) -> subprocess.CompletedProcess[bytes] | None
fn unavailable_helpers_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for path in [
        None,
        Some("Cargo.toml"),
        Some("/"),
        Some("/nonexistent/fixture"),
        Some("/bin/echo"),
    ] {
        let connection = JevConnection::new(checkout::root(), path.map(Path::new));
        cases.add(
            "unavailable",
            vec![path.map_or(Value::Null, Value::string)],
            Value::Array(vec![connection.status(), connection.request_check()]),
        );
    }
    cases.compare();
}

#[test]
// jev_connection.py: def __init__(self, helper_path: str | os.PathLike[str] | None = None)
fn non_utf8_helper_matches_python() {
    python_version::require_python();
    let raw = b"/nonexistent/jev-\xff";
    let path = Path::new(OsStr::from_bytes(raw));
    let connection = JevConnection::new(checkout::root(), Some(path));
    let mut cases = Cases::default();
    cases.add(
        "unavailable",
        vec![path_bytes(raw)],
        Value::Array(vec![connection.status(), connection.request_check()]),
    );
    cases.compare();
}
