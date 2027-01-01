mod fuzz_support;
mod leaf_oracle;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::pc_tunnel::{self as tunnel, ForwardProcess};
use fuzz_support::{soup, XorShift64Star};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const ORACLE: &str = r#"
import contextlib, io, json, pathlib, subprocess, sys
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
import pc_tunnel as t

def outcome(function, *args):
    try:
        return function(*args)
    except ValueError as exc:
        return {"error": type(exc).__name__.upper()}

def lifecycle(config, limit, lifetime, timeout, on_spawn, pause):
    log = []
    stopped = limit == 0
    def wait(seconds):
        nonlocal limit, stopped
        log.append(["wait", seconds])
        limit -= 1
        stopped = limit <= 0
        return stopped
    class Proc:
        def __init__(self, argv):
            nonlocal stopped
            log.append(["spawn", argv])
            self.remaining = lifetime
            if on_spawn:
                stopped = True
        def poll(self):
            log.append("poll")
            self.remaining -= 1
            return 0 if self.remaining < 0 else None
        def terminate(self):
            log.append("terminate")
        def wait(self, timeout=None):
            if timeout is None:
                return
            log.append(["exit", timeout])
            if expires:
                raise subprocess.TimeoutExpired("ssh", timeout)
        def kill(self):
            log.append("kill")
    expires = timeout
    event = SimpleNamespace(is_set=lambda: stopped, wait=wait)
    return [t.supervise(config, event, spawn=Proc, pause=pause), log]

def run(kind, args):
    if kind == "validate":
        v, = args
        config = t._blank()
        return [t._port(v), outcome(t._identity, v), outcome(t._forwards, v),
                outcome(t._apply, config, v), config]
    if kind == "path":
        path, env, use_home, exists = args
        class FakePath(type(pathlib.Path())):
            @classmethod
            def home(cls):
                return cls("/fixture")
            def is_file(self):
                return exists
        t.Path = FakePath
        selected = t._config_file(path, env, use_home)
        return str(selected) if selected is not None else None
    if kind == "load":
        return t.load_config(*args)
    if kind == "supervise":
        return lifecycle(*args)
    if kind == "config":
        raw, env, mask = args
        class File:
            def __init__(self, path):
                assert path == "fixture"
            def read_text(self, encoding):
                data = bytes.fromhex(raw)
                return io.TextIOWrapper(io.BytesIO(data), encoding=encoding).read()
        t.Path = File
        config = t.load_config("fixture" if raw is not None else None, env)
        probes = []
        def accepts(port):
            probes.append(port)
            return mask & (1 << (len(probes)-1))
        status, targets = t.targets(config, accepts)
        calls = probes[:]
        probes.clear()
        original = t.load_config, t.port_accepts, t.supervise, t.signal
        t.load_config = lambda: config
        t.port_accepts = accepts
        t.supervise = lambda *a: None
        t.signal = SimpleNamespace(SIGTERM=15, SIGINT=2, signal=lambda *a: None)
        try:
            with contextlib.redirect_stdout(io.StringIO()) as output:
                code = t.main()
        finally:
            t.load_config, t.port_accepts, t.supervise, t.signal = original
        return [config, t.runnable(config), outcome(t.ssh_command, config),
                status, targets, calls, code, output.getvalue(), probes]
    raise AssertionError(kind)

for line in sys.stdin:
    kind, args = json.loads(line)
    print(json.dumps(run(kind, args), sort_keys=True, separators=(",", ":")))
"#;

#[derive(Default)]
struct Cases {
    input: String,
    answers: Vec<String>,
}

impl Cases {
    // pc_tunnel.py: def main(argv=None)
    fn add(&mut self, kind: &str, args: Vec<Value>, answer: Value) {
        let case = Value::Array(vec![Value::string(kind), Value::Array(args)]);
        self.input
            .push_str(&json::dumps(&case, json::DUMPS_COMPACT));
        self.input.push('\n');
        self.answers
            .push(json::dumps(&answer, json::DUMPS_COMPACT_SORTED));
    }

    // pc_tunnel.py: def main(argv=None)
    fn compare(self) {
        leaf_oracle::compare(ORACLE, &self.input, self.answers);
    }
}

// pc_tunnel.py: def load_config(path=None, environ=None)
fn corpus() -> (XorShift64Star, usize) {
    let seed =
        std::env::var("AGIW_FUZZ_SEED").map_or(0x5043_5455_4e4e_454c, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// pc_tunnel.py: def _apply(config, parsed)
fn outcome<T>(result: Result<T, &'static str>, convert: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(value) => convert(value),
        Err(code) => Value::object(vec![("error", Value::string(code))]),
    }
}

// pc_tunnel.py: def _forwards(value)
fn forward(name: &str, local: i128, remote: i128) -> Value {
    Value::object(vec![
        ("name", Value::string(name)),
        ("localPort", Value::integer(local)),
        ("remotePort", Value::integer(remote)),
    ])
}

// pc_tunnel.py: def _apply(config, parsed)
fn fixture(rows: Vec<Value>) -> Value {
    Value::object(vec![
        ("user", Value::string("fixture-user")),
        ("host", Value::string("pc.example")),
        ("identityFile", Value::string("/fixture/file")),
        ("forwards", Value::Array(rows)),
    ])
}

// pc_tunnel.py: def _port(value)
fn candidate(rng: &mut XorShift64Star) -> Value {
    match rng.below(10) {
        0 => Value::Null,
        1 => Value::Bool(rng.below(2) != 0),
        2 => Value::Float(*rng.choice(&[1.0, 0.0, 1.5, f64::NAN, f64::INFINITY])),
        3 => Value::Object(Vec::new()),
        4 => Value::Array(Vec::new()),
        5 => Value::integer(*rng.choice(&[-1, 0, 1, 65535, 65536])),
        6 => Value::integer(rng.below(70000) as i128),
        7 => Value::string(format!("/{}", soup(rng, 7))),
        8 => Value::string(rng.choice(&[
            "", "ok", "_", ".", "-", "::", "u:s:e:r", "1", "bad\n", "a\0",
        ])),
        _ => Value::string(soup(rng, 5)),
    }
}

// pc_tunnel.py: def _forwards(value)
fn random_rows(rng: &mut XorShift64Star, mutate: bool) -> Vec<Value> {
    (0..1 + rng.below(8))
        .map(|i| {
            let label = if rng.below(2) == 0 {
                "same".to_string()
            } else {
                format!("n_{i}")
            };
            let mut row = forward(
                &label,
                20000 + rng.below(4) as i128,
                1 + rng.below(65535) as i128,
            );
            if rng.below(2) == 0 {
                row.set(
                    "id",
                    Value::string(rng.choice(&["lane", "pc:lane", ":x::y:"])),
                );
            }
            if mutate && rng.below(3) == 0 {
                let key = *rng.choice(&["name", "id", "localPort", "remotePort", "ignored"]);
                row.set(key, candidate(rng));
            }
            row
        })
        .collect()
}

// pc_tunnel.py: def _apply(config, parsed)
fn validate(cases: &mut Cases, value: Value) {
    let mut config = tunnel::blank();
    let result = Value::Array(vec![
        Value::Bool(tunnel::port(&value)),
        outcome(tunnel::identity(&value), |path| {
            path.map_or(Value::Null, Value::string)
        }),
        outcome(tunnel::forwards(&value), |v| v),
        outcome(tunnel::apply(&mut config, &value), |()| Value::Null),
        config,
    ]);
    cases.add("validate", vec![value], result);
}

#[test]
// pc_tunnel.py: def _forwards(value)
fn validators_and_partial_updates_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let row = forward("n", 1, 65535);
    for value in [
        Value::Null,
        Value::Bool(true),
        Value::Float(1.0),
        Value::Integer("9".repeat(4300)),
        Value::string("/"),
        Value::string("/\r"),
        Value::string("/a\nb"),
        Value::string("/a\0b"),
        Value::string(format!("/{}", "🌕".repeat(399))),
        Value::string(format!("/{}", "é".repeat(400))),
        Value::Array(vec![]),
        Value::Array(vec![Value::Null]),
        Value::Array(vec![Value::Object(vec![])]),
        Value::Array(vec![row.clone(); 8]),
        Value::Array(vec![row.clone(); 9]),
    ] {
        validate(&mut cases, value);
    }
    for n in [-1, 0, 1, 65535, 65536] {
        validate(&mut cases, Value::integer(n));
        validate(&mut cases, Value::Array(vec![forward("ok", n, 1)]));
        validate(&mut cases, Value::Array(vec![forward("ok", 1, n)]));
    }
    for len in [0, 1, 62, 63, 64, 65, 253, 254] {
        for key in ["user", "host", "identityFile", "extra"] {
            let mut config = fixture(vec![row.clone()]);
            config.set(key, Value::string("a".repeat(len)));
            validate(&mut cases, config);
        }
        for key in ["name", "id"] {
            let mut item = row.clone();
            item.set(
                key,
                Value::string(
                    if key == "id" {
                        ":".repeat(80)
                    } else {
                        String::new()
                    } + &"x".repeat(len),
                ),
            );
            validate(&mut cases, Value::Array(vec![item]));
        }
    }
    for _ in 0..count {
        validate(&mut cases, candidate(&mut rng));
        let rows = random_rows(&mut rng, true);
        validate(&mut cases, Value::Array(rows.clone()));
        let mut config = fixture(rows);
        let key = *rng.choice(&["user", "host", "identityFile", "forwards", "extra"]);
        config.set(key, candidate(&mut rng));
        validate(&mut cases, config);
    }
    cases.compare();
}

#[test]
// pc_tunnel.py: def _config_file(path, env, use_home)
fn paths_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    for index in 0..count + 36 {
        let random = soup(&mut rng, 6);
        let path = [None, Some(""), Some(random.as_str())][index % 3];
        let mut env = Value::Object(vec![]);
        if (index / 3) % 3 != 0 {
            env.set(
                "AGIW_PC_SSH_CONFIG",
                Value::string(if (index / 3) % 3 == 1 {
                    ""
                } else {
                    "./explicit"
                }),
            );
        }
        let home = (index / 9) % 2 == 0;
        let exists = (index / 18) % 2 == 0;
        let file = tunnel::config_file(path, &env, home, || {
            exists.then(|| "/fixture/.config/agiw/pc-tunnel.json".to_string())
        });
        cases.add(
            "path",
            vec![
                path.map_or(Value::Null, Value::string),
                env,
                Value::Bool(home),
                Value::Bool(exists),
            ],
            file.map_or(Value::Null, Value::string),
        );
    }
    let empty = Value::Object(vec![]);
    assert_eq!(tunnel::load_config(None, Some(&empty)), tunnel::blank());
    let mut invalid = tunnel::blank();
    invalid.set("error", Value::string("config_invalid"));
    assert_eq!(
        tunnel::load_config(Some("Cargo.toml"), Some(&empty)),
        invalid
    );
    assert_eq!(
        tunnel::load_config(Some("Cargo.toml/missing"), Some(&empty)),
        invalid
    );
    cases.compare();
}

#[test]
// pc_tunnel.py: def load_config(path=None, environ=None)
fn non_string_config_paths_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for value in [
        Value::integer(1),
        Value::Bool(true),
        Value::Array(vec![Value::string("path")]),
        Value::object(vec![("path", Value::string("file"))]),
        Value::integer(0),
        Value::Bool(false),
        Value::Array(vec![]),
        Value::Object(vec![]),
    ] {
        let env = Value::object(vec![
            ("AGIW_PC_SSH_CONFIG", value),
            ("AGIW_PC_SSH_USER", Value::string("override")),
        ]);
        for path in [None, Some("")] {
            cases.add(
                "load",
                vec![path.map_or(Value::Null, Value::string), env.clone()],
                tunnel::load_config(path, Some(&env)),
            );
        }
    }
    cases.compare();

    let env = Value::object(vec![("AGIW_PC_SSH_CONFIG", Value::integer(1))]);
    assert!(tunnel::config_file(None, &env, true, || panic!("home fallback")).is_none());
}

// pc_tunnel.py: def load_config(path=None, environ=None)
fn process_configs(vars: &[(&str, &OsStr)]) {
    check_process_configs(vars, |actual, expected| assert_eq!(actual, expected));
}

// pc_tunnel.py: def load_config(path=None, environ=None)
fn check_process_configs(vars: &[(&str, &OsStr)], check: impl FnOnce(Value, Value)) {
    const CHILD: &str = "AGIW_PC_TUNNEL_PARITY_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let output = leaf_oracle::run(
            Command::new(python_version::python())
                .env("HOME", std::env::var_os("HOME").expect("fixture HOME"))
                .args([
                    "-I",
                    "-B",
                    "-c",
                    "import json, sys
sys.path.insert(0, sys.argv[1])
import pc_tunnel
print(json.dumps(pc_tunnel.load_config()))",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
                ]),
            "",
        );
        let json::Parsed::Value(expected) = json::loads(&output, json::LOADS) else {
            panic!("invalid oracle JSON");
        };
        check(tunnel::load_config(None, None), expected);
        return;
    }

    python_version::require_python();
    let thread = std::thread::current();
    let test = thread.name().expect("test name");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}-{}", std::process::id()));
    for &(name, value) in vars {
        fs::create_dir(&dir).unwrap();
        fs::create_dir_all(dir.join(".config/agiw")).unwrap();
        fs::write(
            dir.join(".config/agiw/pc-tunnel.json"),
            json::dumps(
                &fixture(vec![forward("test", 20001, 30001)]),
                json::DUMPS_COMPACT,
            ),
        )
        .unwrap();
        fs::write(dir.join("bad\u{fffd}"), "{}").unwrap();
        let lossy_home = dir.join("home\u{fffd}/.config/agiw");
        fs::create_dir_all(&lossy_home).unwrap();
        fs::write(lossy_home.join("pc-tunnel.json"), r#"{"user":"decoy"}"#).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", test])
            .current_dir(&dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env(CHILD, "1")
            .env("HOME", ".")
            .env(name, value);
        if name == "AGIW_PC_SSH_IDENTITY" {
            child
                .env("AGIW_PC_SSH_USER", "override")
                .env("AGIW_PC_SSH_HOST", "env.example");
        }
        let output = child.output().unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert!(
            output.status.success(),
            "{name}={value:?}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
// pc_tunnel.py: def _config_file(path, env, use_home)
fn empty_home_matches_python() {
    assert!(!Path::new("/.config/agiw/pc-tunnel.json").is_file());
    process_configs(&[("HOME", OsStr::new(".")), ("HOME", OsStr::new(""))]);
}

#[test]
// pc_tunnel.py: def load_config(path=None, environ=None)
fn non_utf8_environment_matches_python() {
    process_configs(&[
        ("AGIW_PC_SSH_USER", OsStr::from_bytes(b"bad\xff")),
        ("AGIW_PC_SSH_HOST", OsStr::from_bytes(b"bad\xe2\x82")),
        ("AGIW_PC_SSH_IDENTITY", OsStr::from_bytes(b"bad\xff")),
        ("AGIW_PC_SSH_IDENTITY", OsStr::from_bytes(b"/bad\xff\n")),
        ("AGIW_PC_SSH_CONFIG", OsStr::from_bytes(b"bad\xff")),
        ("HOME", OsStr::from_bytes(b"home\xff")),
    ]);
}

#[test]
// pc_tunnel.py: def ssh_command(config)
fn non_utf8_absolute_identity_is_refused() {
    let vars = [("AGIW_PC_SSH_IDENTITY", OsStr::from_bytes(b"/key\xff"))];
    check_process_configs(&vars, |actual, mut expected| {
        assert!(tunnel::runnable(&expected));
        expected.set("error", Value::string("config_invalid"));
        assert_eq!(actual, expected);
        assert_eq!(tunnel::ssh_command(&actual), Err("VALUEERROR"));

        let without_file = tunnel::load_config(Some(""), None);
        assert_eq!(
            without_file.get("error"),
            Some(&Value::string("config_invalid"))
        );
    });
}

// pc_tunnel.py: def ssh_command(config)
fn strings(args: &[json::PyStr]) -> Value {
    Value::Array(args.iter().cloned().map(Value::string).collect())
}

// pc_tunnel.py: def targets(config, accepts)
fn config_case(cases: &mut Cases, raw: Option<&[u8]>, env: Value, mask: usize) {
    let config = tunnel::config_from_bytes(raw, &env);
    let mut probes = Vec::new();
    let accepts = |probes: &mut Vec<Value>, port: u16| {
        let open = mask & (1 << probes.len()) != 0;
        probes.push(Value::integer(port.into()));
        open
    };
    let (status, targets) = tunnel::targets(&config, |port| accepts(&mut probes, port));
    let calls = std::mem::take(&mut probes);
    let output = tunnel::main_output(&config, |port| accepts(&mut probes, port));
    let command = outcome(tunnel::ssh_command(&config), |args| strings(&args));
    let answer = Value::Array(vec![
        config.clone(),
        Value::Bool(tunnel::runnable(&config)),
        command,
        status,
        targets,
        Value::Array(calls),
        Value::integer(i128::from(output.is_some())),
        Value::string(output.map_or_else(String::new, |s| format!("{s}\n"))),
        Value::Array(probes),
    ]);
    let hex = raw.map_or(Value::Null, |bytes| {
        Value::string(bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
    });
    cases.add(
        "config",
        vec![hex, env, Value::integer(mask as i128)],
        answer,
    );
}

#[test]
// pc_tunnel.py: def load_config(path=None, environ=None)
fn config_commands_and_listeners_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let empty = Value::Object(vec![]);
    let overrides = Value::object(vec![
        ("AGIW_PC_SSH_USER", Value::string("env-user")),
        ("AGIW_PC_SSH_HOST", Value::string("env.example")),
        ("AGIW_PC_SSH_IDENTITY", Value::string("/fixture/env")),
    ]);
    for env in [&empty, &overrides] {
        config_case(&mut cases, None, env.clone(), 0);
        for raw in [
            "",
            "{",
            "null",
            "[]",
            "{}",
            "\u{feff}{}",
            r#"{"host":"bad host","user":"ok"}"#,
            r#"{"user":"bad user","user":"ok","identityFile":""}"#,
            r#"{"user":"ok","host":"pc","forwards":[]}"#,
            r#"{"user":"ok","identityFile":"relative"}"#,
            r#"{"user":"ok","unknown":0}"#,
            r#"{"forwards":[{"name":"n","localPort":1,"remotePort":2}]}"#,
            r#"{"user":"ok","host":"pc","identityFile":"/a\udcff","forwards":[{"name":"n","localPort":1,"remotePort":2}]}"#,
        ] {
            config_case(&mut cases, Some(raw.as_bytes()), env.clone(), 0);
        }
        config_case(&mut cases, Some(b"{\"user\":\"\xff\"}"), env.clone(), 0);
        for len in [8191, 8192, 8193] {
            let content = format!("{{\"identityFile\":\"/{}\"}}", "é".repeat(399));
            let raw = "\r\n".repeat(len - content.chars().count()) + &content;
            config_case(&mut cases, Some(raw.as_bytes()), env.clone(), 0);
        }
    }
    for len in [62, 63, 64, 65] {
        let file = fixture(vec![forward(&"a".repeat(len), 1, 65535)]);
        config_case(
            &mut cases,
            Some(json::dumps(&file, json::DUMPS_COMPACT).as_bytes()),
            overrides.clone(),
            1,
        );
    }
    for mask in 0..8 {
        let mut file = fixture(vec![
            forward("dup", 20001, 30001),
            forward("other", 20002, 30002),
            forward("dup", 20001, 30003),
        ]);
        for id in [Value::string("/a path/é"), Value::Null] {
            file.set("identityFile", id);
            let raw = json::dumps(&file, json::DUMPS_COMPACT);
            config_case(&mut cases, Some(raw.as_bytes()), empty.clone(), mask);
        }
    }
    for _ in 0..count {
        let mutate = rng.below(3) == 0;
        let mut file = fixture(random_rows(&mut rng, mutate));
        let mut env = Value::Object(vec![]);
        for (key, var, valid) in [
            ("user", "AGIW_PC_SSH_USER", "env"),
            ("host", "AGIW_PC_SSH_HOST", "env.example"),
            ("identityFile", "AGIW_PC_SSH_IDENTITY", "/env path"),
        ] {
            match rng.below(8) {
                0 => file.set(key, candidate(&mut rng)),
                1 => env.set(var, candidate(&mut rng)),
                2 => env.set(var, Value::string("")),
                3 => env.set(var, Value::string(valid)),
                4 => {
                    let Value::Object(pairs) = &mut file else {
                        unreachable!()
                    };
                    pairs.retain(|(name, _)| name != key);
                }
                _ => (),
            }
        }
        let raw = json::dumps(&file, json::DUMPS_COMPACT);
        config_case(&mut cases, Some(raw.as_bytes()), env, rng.below(256));
    }
    cases.compare();
}

#[test]
fn leading_dash_user_is_rejected() {
    let mut config = fixture(vec![forward("pc", 10001, 20001)]);
    config.set("user", Value::string("-Fevil"));
    assert!(tunnel::apply(&mut tunnel::blank(), &config).is_err());
    assert!(tunnel::ssh_command(&config).is_err());
    let env = Value::object(vec![("AGIW_PC_SSH_USER", Value::string("-Fevil"))]);
    assert_eq!(
        tunnel::config_from_bytes(None, &env).get("error"),
        Some(&Value::string("config_invalid"))
    );
}

#[test]
fn duplicate_forwards_are_rejected() {
    let first = forward("pc", 10001, 20001);
    for duplicate in [
        first.clone(),
        forward("other", 10001, 20002),
        forward("pc", 10002, 20002),
    ] {
        assert!(tunnel::forwards(&Value::Array(vec![first.clone(), duplicate])).is_err());
    }
}

struct Proc<'a> {
    log: &'a RefCell<Vec<Value>>,
    remaining: usize,
    expires: bool,
}

impl ForwardProcess for Proc<'_> {
    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn running(&mut self) -> bool {
        self.log.borrow_mut().push(Value::string("poll"));
        let running = self.remaining > 0;
        self.remaining = self.remaining.saturating_sub(1);
        running
    }

    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn terminate(&mut self) {
        self.log.borrow_mut().push(Value::string("terminate"));
    }

    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn wait_for_exit(&mut self, timeout: Duration) -> bool {
        self.log.borrow_mut().push(Value::Array(vec![
            Value::string("exit"),
            Value::integer(timeout.as_secs().into()),
        ]));
        !self.expires
    }

    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn force_kill(&mut self) {
        self.log.borrow_mut().push(Value::string("kill"));
    }
}

#[test]
fn short_lived_forwards_back_off() {
    let config = fixture(vec![forward("pc", 10001, 20001)]);
    let log = RefCell::new(Vec::new());
    let mut delays = Vec::new();
    tunnel::supervise_with(
        &config,
        |delay| {
            if let Some(duration) = delay {
                delays.push(duration.as_secs());
            }
            delays.len() >= 7
        },
        |_| Proc {
            log: &log,
            remaining: 0,
            expires: false,
        },
        Duration::from_secs(2),
    );
    assert_eq!(delays, [2, 4, 8, 16, 32, 60, 60]);
}

#[test]
// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
fn supervisor_matches_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let valid = fixture(vec![forward("test", 20001, 30001)]);
    let stop = tunnel::Stop::default();
    assert!(!stop.wait(Duration::ZERO));
    stop.stop();
    assert!(stop.wait(Duration::from_secs(1)));
    assert_eq!(
        tunnel::supervise(&valid, &stop).unwrap().get("state"),
        Some(&Value::string("stopped"))
    );
    for index in 0..count + 10 {
        let mut config = valid.clone();
        match index {
            0 => config.set("error", Value::string("anything")),
            1 => config.set("host", Value::Null),
            2 => config.set("forwards", Value::Array(Vec::new())),
            3 => config.set("identityFile", Value::Null),
            _ => (),
        }
        let (limit, lifetime, expires, on_spawn, pause) = match index {
            4 => (0, 1, false, false, 2.0),
            5 => (1, 1, false, true, 0.0),
            6 => (1, 2, true, true, 2.0),
            7 => (3, 0, false, false, 0.0),
            8 => (5, 1, false, false, 0.25),
            9 => (2, 4, true, false, 2.0),
            _ => (
                rng.below(10),
                rng.below(5),
                rng.below(2) == 0,
                rng.below(4) == 0,
                *rng.choice(&[0.0, 0.25, 2.0, 3.5]),
            ),
        };
        let log = RefCell::new(Vec::new());
        let mut left = limit;
        let result = tunnel::supervise_with(
            &config,
            |delay| {
                if let Some(duration) = delay {
                    log.borrow_mut().push(Value::Array(vec![
                        Value::string("wait"),
                        Value::Float(duration.as_secs_f64()),
                    ]));
                    left = left.checked_sub(1).expect("bounded stop");
                }
                left == 0 || (on_spawn && !log.borrow().is_empty())
            },
            |argv| {
                log.borrow_mut()
                    .push(Value::Array(vec![Value::string("spawn"), strings(argv)]));
                Proc {
                    log: &log,
                    remaining: lifetime,
                    expires,
                }
            },
            Duration::from_secs_f64(pause),
        );
        cases.add(
            "supervise",
            vec![
                config,
                Value::integer(limit as i128),
                Value::integer(lifetime as i128),
                Value::Bool(expires),
                Value::Bool(on_spawn),
                Value::Float(pause),
            ],
            Value::Array(vec![result, Value::Array(log.into_inner())]),
        );
    }
    cases.compare();
}

#[test]
// pc_tunnel.py: def ssh_command(config)
fn surrogate_arguments() {
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    for _ in 0..count + 1 {
        let mut name = json::PyStr::from("fixture");
        name.push_codepoint(0xd800 + rng.below(2048) as u32);
        let mut row = forward("test", 10001, 10002);
        row.set("name", Value::string(&name));
        row.set("id", Value::string(&name));
        let mut config = fixture(vec![row]);
        config.set("user", Value::string(&name));
        config.set("host", Value::string(&name));
        let argv = tunnel::ssh_command(&config).unwrap();
        let (status, targets) = tunnel::targets(&config, |_| true);
        cases.add(
            "command",
            vec![config],
            Value::Array(vec![strings(&argv), status, targets]),
        );
    }
    leaf_oracle::compare(
        include_str!("pc_tunnel_arguments.pyfragment"),
        &cases.input,
        cases.answers,
    );
}

#[test]
// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
fn supervisor_argument_encoding_matches_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let keys = ["identityFile", "host", "user", "localPort", "remotePort"];
    for index in 0..count + 10 {
        let key = keys[index % keys.len()];
        let mut value = json::PyStr::from("/fixture/🦀");
        value.push_codepoint(match index {
            0..5 => 0xd800,
            5..10 => 0xdc80,
            _ => 0xd800 + rng.below(2048) as u32,
        });
        let mut row = forward("fixture", 20001, 30001);
        let is_port = key.ends_with("Port");
        if is_port {
            row.set(key, Value::string(&value));
        }
        let mut config = fixture(vec![row]);
        if !is_port {
            config.set(key, Value::string(&value));
        }
        for stopped in [true, false] {
            let stop = tunnel::Stop::default();
            if stopped {
                stop.stop();
            }
            let log = RefCell::new(Vec::new());
            let result = tunnel::supervise_os_with(&config, &stop, |argv| {
                let encoded = argv.iter().map(|arg| {
                    Value::string(
                        arg.as_bytes()
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect::<String>(),
                    )
                });
                log.borrow_mut().push(Value::Array(encoded.collect()));
                stop.stop();
                Proc {
                    log: &log,
                    remaining: 0,
                    expires: false,
                }
            });
            let outcome = match result {
                Ok(status) => status,
                Err((code, message)) => {
                    Value::Array(vec![Value::string(code), Value::string(message)])
                }
            };
            cases.add(
                "supervise",
                vec![config.clone(), Value::Bool(stopped)],
                Value::Array(vec![outcome, Value::Array(log.into_inner())]),
            );
        }
    }
    leaf_oracle::compare(
        include_str!("pc_tunnel_arguments.pyfragment"),
        &cases.input,
        cases.answers,
    );
}

#[test]
// pc_tunnel.py: def load_config(path=None, environ=None)
fn unset_home_matches_python() {
    const CHILD: &str = "AGIW_PC_TUNNEL_UNSET_HOME_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let output = leaf_oracle::run(
            Command::new(python_version::python())
                .env_remove("HOME")
                .args([
                    "-I",
                    "-B",
                    "-c",
                    "import json, sys\nsys.path.insert(0, sys.argv[1])\nimport pc_tunnel\nprint(json.dumps(pc_tunnel.load_config()))",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
                ]),
            "",
        );
        let json::Parsed::Value(expected) = json::loads(&output, json::LOADS) else {
            panic!("invalid oracle JSON");
        };
        let actual = tunnel::load_config(None, None);
        assert!(actual == expected, "config differs");
        return;
    }

    python_version::require_python();
    let thread = std::thread::current();
    let test = thread.name().expect("test name");
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", test])
        .env_remove("HOME")
        .env_remove("AGIW_PC_SSH_CONFIG")
        .env_remove("AGIW_PC_SSH_USER")
        .env_remove("AGIW_PC_SSH_HOST")
        .env_remove("AGIW_PC_SSH_IDENTITY")
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env(CHILD, "1");
    let output = child.output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}
