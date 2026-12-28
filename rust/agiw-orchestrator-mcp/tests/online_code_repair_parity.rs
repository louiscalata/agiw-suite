mod checkout;
mod fuzz_support;
#[path = "online_code_repair/nisi.rs"]
mod nisi;
pub mod oracle_io;
#[path = "online_code_repair/owner.rs"]
mod owner;
mod python_version;
#[path = "online_code_repair/route.rs"]
mod route;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::online_code_repair as r;
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::telemetry_live as live;
use agiw_orchestrator_mcp::telemetry_records::TelemetryError;
use agiw_orchestrator_mcp::urandom::token_hex;
use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

struct Temp(PathBuf);
impl Temp {
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("online-repair-{}", token_hex(12).unwrap()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .expect("temp directory");
        Self(root)
    }
}
impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove fixtures");
    }
}

// CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
fn fuzz() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5eed_a61f, |v| v.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(128, |v| v.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// online_code_repair.py: def _strict_json(raw)
fn s(value: &str) -> Value {
    Value::string(value)
}

// online_code_repair.py: def _strict_json(raw)
fn arr(values: Vec<Value>) -> Value {
    Value::Array(values)
}

// online_code_repair.py: def _strict_json(raw)
fn i(value: i128) -> Value {
    Value::integer(value)
}

// online_code_repair.py: def _strict_json(raw)
fn parse(value: &str) -> Value {
    let json::Parsed::Value(value) = json::loads(value, json::LOADS) else {
        panic!("invalid fixture")
    };
    value
}

// online_code_repair.py: def _decode(raw)
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(const { &Value::Null })
}

// online_code_repair.py: def _decode(raw)
fn text(value: &Value) -> &str {
    let Value::String(text) = value else {
        panic!("expected str")
    };
    text.as_str().unwrap()
}

struct Oracle {
    pipe: oracle_io::Oracle,
}
impl Oracle {
    // online_code_repair.py: def _work(self, operation_id, action)
    fn new(source: &str, root: &Path) -> Self {
        python_version::require_python();
        let pipe = oracle_io::Oracle::new(
            Command::new(oracle_io::python())
                .env_clear()
                .env("PATH", std::env::var_os("PATH").expect("PATH"))
                .env("HOME", root)
                .env("TMPDIR", root)
                .current_dir(root)
                .args([
                    "-I",
                    "-B",
                    "-c",
                    include_str!("online_code_repair_oracle.pyfragment"),
                ])
                .arg(checkout::root())
                .arg(root)
                .arg(source),
        );
        Self { pipe }
    }

    // online_code_repair.py: def _work(self, operation_id, action)
    fn check(&mut self, request: Value, result: r::Result<Value>) {
        let input = json::dumps(&request, json::DUMPS_COMPACT);
        let line = self.pipe.ask(&input);
        let result = match result {
            Ok(value) => Value::object(vec![("ok", value)]),
            Err(e) => Value::object(vec![
                ("error", s(e.code)),
                ("message", Value::string(e.message)),
            ]),
        };
        let actual = json::dumps(&arr(vec![result, s(""), s("")]), json::DUMPS_COMPACT_SORTED);
        assert_eq!(actual, line.trim_end(), "request: {input}");
    }

    // online_code_repair.py: def join(self, timeout)
    fn finish(mut self) {
        self.pipe.finish();
    }
}

const SOURCE: &str = include_str!("online_code_repair.pyfragment");

#[test]
// online_code_repair.py: def _strict_json(raw)
fn strict_outputs() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, count) = fuzz();
    let mut inputs: Vec<_> = [
        "",
        " ",
        r#"{"duplicate":0,"duplicate":2}"#,
        r#"[{"a":1,"\u0061":2}]"#,
        "NaN",
        "Infinity",
        "-Infinity",
        "1e400",
        "null",
        "true",
        "{}",
        "[1,2,3]",
        "\"string\"",
        "{\"x\":\"⚡\"}",
        "{\"nested\":[null,true,0.25]}",
        "[1,]",
        "\u{feff}{}",
        "{\n \"a\": \"\\x\" }",
    ]
    .into_iter()
    .map(|v| v.as_bytes().to_owned())
    .collect();
    inputs.extend([
        vec![0xff],
        vec![0xe0, 0x99],
        vec![b'9'; 4301],
        vec![b' '; r::MAX_OUTPUT + 1],
    ]);
    for index in 0..count {
        let raw = soup(&mut rng, 10);
        let encoded = json::dumps(&s(&raw), json::DUMPS_COMPACT);
        let input = match index % 4 {
            0 => raw,
            1 => format!("{{\"k\":{encoded}}}"),
            2 => format!("{{{encoded}:1,{encoded}:2}}"),
            _ => format!("[{encoded}]"),
        };
        inputs.push(input.into_bytes());
    }
    for raw in inputs {
        let request = std::str::from_utf8(&raw)
            .map_or_else(|_| arr(raw.iter().map(|&b| i(b.into())).collect()), s);
        oracle.check(
            arr(vec![s("strict"), request.clone()]),
            r::strict_json(&raw),
        );
        oracle.check(arr(vec![s("decode"), request]), r::decode(&raw));
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _pc_llm_message(value)
fn path_redaction() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, count) = fuzz();
    let pieces = [
        "queue I/O unavailable",
        "ON/OFF",
        "'oh /a b'",
        "\"c:\\temp\\file\"",
        "a-b/c.d..",
        "中文/lower_1",
        "xx:/a",
        "./../x",
        "~//x",
        "\n\r\u{7}",
        "  ",
        "\u{200d}",
        "/",
        ".",
        "?",
        "a",
        "_/~b",
        "a/b/c",
        "/path:22",
        "\\",
        "a+b",
        "'",
        "\"",
    ];
    let mut cases: Vec<_> = pieces.iter().map(|v| s(v)).collect();
    cases.push(parse(r#""queue\ud800unavailable\udfffnow""#));
    cases.extend([Value::Null, i(17), s(&"z".repeat(210)), s("‘ok’ /X\u{a0}a")]);
    for _ in 0..count {
        let value: String = (0..rng.below(20)).map(|_| *rng.choice(&pieces)).collect();
        cases.push(s(&value));
    }
    for value in cases {
        let answer = s(&r::pc_llm_message(&value));
        oracle.check(arr(vec![s("redact"), value]), Ok(answer));
    }
    oracle.finish();
}

// online_code_repair.py: def __init__(self, runner, **options)
fn scripted(root: &Path) -> r::Options {
    r::Options::scripted(
        root,
        Arc::new(|_, _, _| panic!("unexpected owner invocation")),
    )
}

#[test]
// online_code_repair.py: def read_only_diagnosis(action, snapshot=None, *, now=None)
fn cached_diagnosis() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, count) = fuzz();
    let sample = parse(
        r#"{"sampledAt":99,"machines":[null,{"id":"local","platform":"mac","state":"up","reasonCode":"ok","hidden":3},{"state":"down","platform":"windows","reasonCode":"Bad Message","lastState":"up","lastReasonCode":"previous"}]}"#,
    );
    let mut cases = vec![
        Value::Null,
        s("x"),
        sample.clone(),
        Value::object(vec![("machines", i(5))]),
    ];
    let ages = [
        Value::Null,
        i(0),
        i(97),
        i(100),
        i(101),
        Value::Float(96.999),
        Value::Bool(true),
        Value::Integer("9".repeat(60)),
    ];
    for index in 0..count + ages.len() {
        let mut snapshot = sample.clone();
        let age = if index < ages.len() {
            ages[index].clone()
        } else {
            rng.choice(&ages).clone()
        };
        snapshot.set("fullSampledAt", age);
        if index >= ages.len() {
            let row = Value::object(vec![
                (
                    "platform",
                    s(rng.choice(&["linux", "other", "mac", "windows"])),
                ),
                ("state", s(rng.choice(&["up", "down", "?", "unknown"]))),
                ("reasonCode", s(&soup(&mut rng, 4))),
            ]);
            snapshot.set("machines", arr(vec![row, Value::Null, i(3)]));
        }
        cases.push(snapshot);
    }
    for value in cases {
        let result = r::read_only_diagnosis(Some("fix-all"), &value, 100.0);
        oracle.check(arr(vec![s("diagnosis"), s("fix-all"), value]), Ok(result));
    }
    for open in [Value::Null, i(0), i(1), s("false"), Value::Bool(false)] {
        let mut options = scripted(&root.0);
        let snapshots = vec![
            sample.clone(),
            Value::Null,
            parse(r#"{"sampledAt":0}"#),
            sample.clone(),
            Value::object(vec![]),
        ];
        let request = arr([vec![s("closed"), open.clone()], snapshots.clone()].concat());
        let result = options.set_l2_open(&open).and_then(|()| {
            let readings = std::sync::Mutex::new(snapshots.into_iter());
            options.snapshot_read = Some(Arc::new(move || {
                readings.lock().expect("snapshots").next().expect("reading")
            }));
            options.clock = Arc::new(|| 100.0);
            let repair = r::OnlineCodeRepair::new(options);
            Ok(arr(vec![
                repair.read(),
                repair.request(),
                repair.read(),
                repair.request_entry(),
                repair.request_fix("all")?,
                repair.request_headless("on")?,
                Value::Bool(repair.join(0.0)),
            ]))
        });
        oracle.check(request, result);
    }
    let repair = r::OnlineCodeRepair::new(scripted(&root.0));
    for value in ["", "unknown", "On", "local ", "fix-all"] {
        oracle.check(
            arr(vec![s("invalid"), s("fix"), s(value)]),
            repair.request_fix(value),
        );
        oracle.check(
            arr(vec![s("invalid"), s("switch"), s(value)]),
            repair.request_headless(value),
        );
    }
    oracle.finish();
}

use std::os::unix::fs::PermissionsExt;
use std::sync::Mutex;

// online_code_repair.py: def _runner(self, args, data, timeout)
fn response(returncode: i32, value: &Value) -> r::Result<r::CommandResult> {
    Ok(r::CommandResult {
        returncode,
        stdout: json::dumps(value, json::DUMPS_COMPACT).into_bytes(),
    })
}

#[test]
// online_code_repair.py: def cancel(self)
fn cancel_and_refuse_overlap() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    for scope in ["", "nisi", "route", "both", "all"] {
        let (enter, entered) = std::sync::mpsc::channel();
        let (release, done) = std::sync::mpsc::channel();
        let done = Mutex::new(done);
        let mut options = r::Options::scripted(
            &root.0,
            Arc::new(move |_, _, _| {
                enter.send(()).expect("enter");
                done.lock()
                    .expect("receiver")
                    .recv_timeout(Duration::from_secs(5))
                    .expect("released");
                response(3, &parse("{}"))
            }),
        );
        options.l2_open = true;
        let repair = r::OnlineCodeRepair::new(options);
        let first = if scope.is_empty() {
            repair.request()
        } else {
            repair.request_fix(scope).expect("scope")
        };
        entered
            .recv_timeout(Duration::from_secs(5))
            .expect("runner started");
        let second = repair.request_entry();
        let waiting = repair.join(0.0);
        repair.cancel();
        let cancelled = repair.read();
        release.send(()).expect("release");
        assert!(repair.join(5.0));
        oracle.check(
            arr(vec![s("cancel"), s(scope)]),
            Ok(arr(vec![
                first,
                second,
                Value::Bool(waiting),
                cancelled,
                repair.read(),
                repair.request(),
            ])),
        );
    }
    oracle.finish();
}

struct PrivateGroup {
    _release: fs::File,
    marker: PathBuf,
}

impl PrivateGroup {
    // online_code_repair.py: def _run_bounded(command, data, timeout)
    fn new(path: &Path) -> Self {
        let release = fs::File::create_new(path.with_extension("release")).expect("release file");
        release.lock().expect("hold fixture group");
        std::os::unix::fs::symlink(oracle_io::python(), path.with_extension("python"))
            .expect("fixture interpreter");
        fs::write(
            path.with_extension("py"),
            include_str!("online_code_repair_group.pyfragment"),
        )
        .expect("group fixture");
        Self {
            _release: release,
            marker: path.with_extension("live"),
        }
    }

    // online_code_repair.py: def _kill_private_group(child)
    fn assert_stopped(&self) {
        let lifetime =
            fs::File::open(&self.marker).expect("fixture spawned a private group member");
        let end = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match lifetime.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("private group member survived cleanup: {error}"),
            }
        }
        fs::remove_file(&self.marker).expect("remove lifetime marker");
    }
}

// online_code_repair.py: def _headless(self, action)
fn headless_result(root: &Path, action: &str) -> Value {
    let mut options = scripted(root);
    options.l2_open = true;
    options.pc_llm = Some(root.join("switch"));
    let repair = r::OnlineCodeRepair::new(options);
    let first = repair.request_headless(action).expect("switch");
    assert!(repair.join(5.0));
    arr(vec![first, repair.read()])
}

#[test]
// online_code_repair.py: def _headless(self, action)
fn headless_without_shebang() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let path = root.0.join("switch");
    private_file(
        &path,
        b": > \"$0.ran\"\nprintf '%s\\n' '{\"state\":\"off\"}'\n",
        0o700,
    );
    oracle.check(
        arr(vec![s("headless"), s("off")]),
        Ok(headless_result(&root.0, "off")),
    );
    assert!(!path.with_extension("ran").try_exists().expect("marker"));
    oracle.finish();
}

// online_code_repair.py: def _headless(self, action)
fn write_switch(path: &Path, mode: u32, code: i32, output: &str) {
    private_file(
        path,
        format!("#!/bin/sh\n\"$0.python\" -IB \"$0.py\" || exit 99\nprintf '%s\\n' '{output}'\nexit {code}\n")
            .as_bytes(),
        mode,
    );
}

#[test]
// online_code_repair.py: def _headless(self, action)
fn headless_switch() {
    let root = Temp::new();
    let path = root.0.join("switch");
    let group = PrivateGroup::new(&path);
    let mut oracle = Oracle::new(SOURCE, &root.0);
    for (action, mode, code, output) in [
        ("on", 0, 0, ""),
        ("off", 0o722, 0, ""),
        (
            "on",
            0o700,
            0,
            r#"{"state":"on","probe":{"elapsedSeconds":1.25}}"#,
        ),
        ("off", 0o700, 0, r#"{"state":"off"}"#),
        ("off", 0o700, 0, r#"{"state":"on"}"#),
        (
            "on",
            0o700,
            3,
            r#"{"status":"error","code":"PC_PROBE_FAILED","message":"queue I/O failed at /fixture/path"}"#,
        ),
        ("off", 0o700, 3, r#"{"status":"error"}"#),
        ("on", 0o700, 0, "{}\n{}"),
        ("off", 0o700, 0, "{"),
    ] {
        if mode != 0 {
            write_switch(&path, mode, code, output);
        }
        let result = headless_result(&root.0, action);
        if mode == 0o700 {
            group.assert_stopped();
        }
        oracle.check(arr(vec![s("headless"), s(action)]), Ok(result));
        if mode == 0o700 {
            group.assert_stopped();
        }
    }
    oracle.finish();
}

// online_code_repair.py: def _headless(self, action)
fn check_headless_timing(property: impl Fn(&str) -> String) {
    let root = Temp::new();
    let path = root.0.join("switch");
    let group = PrivateGroup::new(&path);
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let huge = format!("1{}", "0".repeat(400));
    for (action, raw) in [
        ("off", huge.as_str()),
        ("on", "true"),
        ("on", "-0.0"),
        ("on", "3600"),
        ("on", "3600.1"),
        ("on", "1e400"),
        ("on", &format!("{:.0}", f64::MAX)),
        ("on", &huge),
        ("on", &format!("-{huge}")),
        ("on", &format!("2{}", "0".repeat(308))),
    ] {
        let output = format!(r#"{{"state":"{action}",{}}}"#, property(raw));
        write_switch(&path, 0o700, 0, &output);
        let result = headless_result(&root.0, action);
        group.assert_stopped();
        oracle.check(arr(vec![s("headless"), s(action)]), Ok(result));
        group.assert_stopped();
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _headless(self, action)
fn headless_expiry_overflow() {
    check_headless_timing(|raw| format!(r#""expiresAtUnix":{raw}"#));
}

#[test]
// online_code_repair.py: def _headless(self, action)
fn headless_elapsed_overflow() {
    check_headless_timing(|raw| format!(r#""probe":{{"elapsedSeconds":{raw}}}"#));
}

type Trace = Arc<Mutex<Vec<Value>>>;

struct Feed {
    sources: Mutex<Vec<(bool, bool)>>,
    owners: Mutex<Vec<Value>>,
    ports: Mutex<Vec<bool>>,
    start: bool,
    trace: Trace,
}

impl r::LocalRuntime for Feed {
    // online_code_repair.py: def _runtime_sources()
    fn sources(&self) -> r::Result<(bool, bool)> {
        self.trace.lock().expect("trace").push(s("sources"));
        let mut rows = self.sources.lock().expect("samples");
        Ok(if rows.len() == 1 {
            rows[0]
        } else {
            rows.remove(0)
        })
    }

    // online_code_repair.py: def _local_server_stopped()
    fn status(&self) -> r::Result<Value> {
        self.trace.lock().expect("trace").push(s("status"));
        Ok(self.owners.lock().expect("owners").remove(0))
    }

    // online_code_repair.py: def _loopback_port_free()
    fn port_free(&self) -> r::Result<bool> {
        self.trace.lock().expect("trace").push(s("free"));
        Ok(self.ports.lock().expect("ports").remove(0))
    }

    // online_code_repair.py: def _start_local_api()
    fn start(&self) -> r::Result<bool> {
        self.trace.lock().expect("trace").push(s("start"));
        Ok(self.start)
    }
}

// telemetry.py: def _require_lmstudio_running()
fn process_table_probe(spec: &live::CommandSpec) -> bool {
    spec.arguments == ["/bin/ps", "-axo", "uid=,comm=", "-ww"]
        && spec.limit == 1_048_576
        && spec.timeout == Duration::from_secs(1)
        && spec.cancel.is_none()
        && spec.ok_codes == [0]
        && !spec.merge_stderr
        && !spec.return_on_exit
        && spec.kill_process_group
        && spec.env_remove.is_empty()
        && spec.env_set.is_empty()
}

#[test]
// online_code_repair.py: def _runtime_sources()
fn local_status_cache_isolation() -> std::io::Result<()> {
    let Some(root) = std::env::var_os("AGIW_REPAIR_CACHE_CHILD") else {
        let root = Temp::new();
        let output = Command::new(std::env::current_exe()?)
            .args(["--exact", "local_status_cache_isolation", "--nocapture"])
            .env_clear()
            .env("HOME", &root.0)
            .env("PATH", &root.0)
            .env("AGIW_REPAIR_CACHE_CHILD", &root.0)
            .output()?;
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return Ok(());
    };
    let root = PathBuf::from(root);
    assert_eq!(std::env::home_dir().as_ref(), Some(&root));
    assert_eq!(std::env::var_os("PATH").as_deref(), Some(root.as_os_str()));
    assert!(fs::read_dir(&root)?.next().is_none());

    // Prime production's missing-CLI backoff before making a fixture discoverable.
    assert_eq!((r::Options::production(&root).verified_listener)(), None);
    let cli = root.join("lms");
    private_file(&cli, b"#!/bin/sh\nexit 1\n", 0o700);
    let program = cli
        .to_str()
        .ok_or_else(|| std::io::Error::other("non-UTF-8 fixture path"))?;
    for _ in 0..2 {
        let (calls, received) = std::sync::mpsc::channel();
        let table = format!("{} /fixture/llmster\n", agiw_posix_sys::getuid()).into_bytes();
        let options = r::Options::production_with_local_runner(&root, move |spec| {
            if process_table_probe(spec) {
                return live::CommandOutcome::Exited {
                    code: Some(0),
                    stdout: table.clone(),
                };
            }
            let _ = calls.send(spec.arguments.clone());
            live::CommandOutcome::NotStarted(TelemetryError("FILENOTFOUNDERROR"))
        });
        assert_eq!(options.local.sources(), Ok((false, false)));
        assert_eq!(options.local.sources(), Ok((false, false)));
        // Only this runtime's second status probe is suppressed. Activity is uncached.
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            [
                vec![program, "server", "status", "--json"],
                vec![program, "ps", "--json"],
                vec![program, "ps", "--json"],
            ]
        );
    }
    Ok(())
}

#[test]
// online_code_repair.py: def _fix_local_runtime(self)
fn local_deleted_cwd() -> std::io::Result<()> {
    let Some(case) = std::env::var_os("AGIW_REPAIR_DELETED_CWD_CHILD") else {
        for case in ["missing", "closed", "running"] {
            let root = Temp::new();
            std::os::unix::fs::symlink(oracle_io::python(), root.0.join("python3"))?;
            if case != "missing" {
                let bin = root.0.join(".lmstudio/bin");
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&bin)?;
                private_file(
                    &bin.join("lms"),
                    // Both implementations run this script. Prefix each argv with
                    // argc and terminate every field with NUL, including empty args.
                    br#"#!/bin/sh
printf '%s\000' "$#" "$@" >> "$HOME/calls"
if [ "$1" = ps ]; then echo '[]'; else echo '{"running":true}'; fi
"#,
                    0o700,
                );
            }
            let output = Command::new(std::env::current_exe()?)
                .args(["--exact", "local_deleted_cwd", "--nocapture"])
                .env_clear()
                .env("HOME", &root.0)
                .env("TMPDIR", &root.0)
                .env("PATH", &root.0)
                .env("AGIW_REPAIR_DELETED_CWD_CHILD", case)
                .output()?;
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{case}: {output:?}"
            );
        }
        return Ok(());
    };
    let root = std::env::temp_dir();
    assert_eq!(std::env::home_dir().as_deref(), Some(root.as_path()));
    let mut oracle = Oracle::new(SOURCE, &root);
    const STATUS: &str = "3\0server\0status\0--json\0";
    const ACTIVITY: &str = "2\0ps\0--json\0";
    let (listing, expected_calls): (_, &[&str]) = match case.to_str() {
        Some("missing") => (String::new(), &[]),
        Some("closed") => ("0 /sbin/launchd\n".to_owned(), &[STATUS]),
        Some("running") => (
            format!(
                "{} /Applications/LM Studio.app/Contents/MacOS/LM Studio\n",
                agiw_posix_sys::getuid()
            ),
            &[STATUS, ACTIVITY, STATUS],
        ),
        _ => return Err(std::io::Error::other("unknown deleted-cwd case")),
    };
    let (probes, received) = std::sync::mpsc::channel();
    let cli = root.join(".lmstudio/bin/lms");
    let running = case == "running";
    let table = listing.as_bytes().to_vec();
    let mut options = r::Options::production_with_local_runner(&root, move |spec| {
        if let [program, args @ ..] = spec.arguments.as_slice() {
            if running
                && cli.as_os_str() == program.as_str()
                && (args == ["server", "status", "--json"] || args == ["ps", "--json"])
            {
                return live::system_run(spec);
            }
        }
        // Record even rejected commands (including listener lookups) before
        // telemetry can convert their failures into unavailable readings.
        if probes.send(spec.clone()).is_err() || !process_table_probe(spec) {
            return live::CommandOutcome::NotStarted(TelemetryError("ASSERTIONERROR"));
        }
        live::CommandOutcome::Exited {
            code: Some(0),
            stdout: table.clone(),
        }
    });
    options.l2_open = true;
    let repair = r::OnlineCodeRepair::new(options);
    fs::write(root.join("calls"), "")?;
    let gone = root.join("gone");
    fs::create_dir(&gone)?;
    std::env::set_current_dir(&gone)?;
    fs::remove_dir(&gone)?;
    assert!(std::env::current_dir().is_err());
    let first = repair
        .request_fix("local")
        .map_err(|e| std::io::Error::other(e.message))?;
    assert!(repair.join(5.0));
    let mut checks = 0;
    for probe in received.try_iter() {
        if !process_table_probe(&probe) {
            return Err(std::io::Error::other(format!(
                "unexpected probe: {probe:?}"
            )));
        }
        checks += 1;
    }
    assert_eq!(checks, if case == "missing" { 0 } else { 2 });
    let calls = fs::read_to_string(root.join("calls"))?;
    assert_eq!(calls, expected_calls.concat());
    fs::write(root.join("calls"), "")?;
    oracle.check(
        arr(vec![s("deleted-cwd"), s(&listing)]),
        Ok(arr(vec![first, repair.read(), s(&calls), i(checks)])),
    );
    oracle.finish();
    Ok(())
}

#[test]
// online_code_repair.py: def _fix_local_runtime(self)
fn local_and_combined() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, count) = fuzz();
    let states = [(false, false), (false, true), (true, false), (true, true)];
    let stopped = parse(r#"{"running":false,"port":50001}"#);
    let running = parse(r#"{"running":true}"#);
    let invalid = [
        parse("{}"),
        parse(r#"{"running":false,"extra":0}"#),
        parse(r#"{"running":false,"port":true}"#),
        parse(r#"{"running":0}"#),
        parse(r#"{"running":false,"port":65536}"#),
    ];
    for case in 0..17 + count {
        let mut sources = vec![states[0], states[0], states[1], states[3]];
        let mut owners = vec![stopped.clone(); 2];
        let mut ports = vec![true, true];
        let mut start = true;
        let mut scope = "local";
        match case {
            0..=4 => owners[0] = invalid[case].clone(),
            5 => sources[0] = states[2],
            6 => owners[0] = running.clone(),
            7 => ports[0] = false,
            8 => sources[1] = states[3],
            9 => sources[1] = states[2],
            10 => owners[1] = running.clone(),
            11 => ports[1] = false,
            12 => start = false,
            13 => sources[3] = states[0],
            14 => (),
            15 => scope = "both",
            16 => scope = "all",
            _ => {
                for sample in &mut sources {
                    *sample = *rng.choice(&states)
                }
                for owner in &mut owners {
                    let bad = rng.choice(&invalid);
                    *owner = (*rng.choice(&[&stopped, &running, bad])).clone()
                }
                for free in &mut ports {
                    *free = rng.below(2) == 0
                }
                start = rng.below(2) == 0;
            }
        }
        let request = arr(vec![
            s("local"),
            s(scope),
            arr(sources
                .iter()
                .map(|&(a, b)| arr(vec![Value::Bool(a), Value::Bool(b)]))
                .collect()),
            arr(owners.clone()),
            arr(ports.iter().copied().map(Value::Bool).collect()),
            Value::Bool(start),
        ]);
        let trace: Trace = Arc::default();
        let log = trace.clone();
        let mut options = r::Options::scripted(
            &root.0,
            Arc::new(move |args, _, _| {
                log.lock()
                    .expect("trace")
                    .push(arr(args.iter().map(|v| s(v)).collect()));
                response(3, &parse(r#"{"code":"ROUTER_OWNER_BUSY"}"#))
            }),
        );
        options.l2_open = true;
        options.local = Arc::new(Feed {
            sources: Mutex::new(sources),
            owners: Mutex::new(owners),
            ports: Mutex::new(ports),
            start,
            trace: trace.clone(),
        });
        let now = Arc::new(Mutex::new(0.0));
        let clock = now.clone();
        options.monotonic = Arc::new(move || *clock.lock().expect("clock"));
        let log = trace.clone();
        options.sleep = Some(Arc::new(move |delay| {
            log.lock()
                .expect("trace")
                .push(arr(vec![s("sleep"), Value::Float(delay)]));
            *now.lock().expect("clock") += delay;
        }));
        let repair = r::OnlineCodeRepair::new(options);
        let first = repair.request_fix(scope).expect("scope");
        assert!(repair.join(5.0));
        let calls = arr(trace.lock().expect("trace").clone());
        oracle.check(request, Ok(arr(vec![first, repair.read(), calls])));
    }
    oracle.finish();
}

// online_code_repair.py: def _read_nisi_marker(self)
fn private_file(path: &Path, raw: &[u8], mode: u32) {
    fs::write(path, raw).expect("write fixture");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("mode");
}

// online_code_repair.py: def _fix_nisi_recover(self, marker)
fn recovery_runner(
    case: &'static str,
    dir: &Path,
    inventory: Value,
    recovered: Value,
    trace: Trace,
) -> Arc<r::Runner> {
    let pending = dir.join("pending.json");
    let destination = dir.join(format!("recovered-{}.json", "a".repeat(32)));
    Arc::new(move |args, data, timeout| {
        assert!(data.is_none());
        trace.lock().expect("trace").push(arr(vec![
            arr(args.iter().map(|v| s(v)).collect()),
            Value::Float(timeout),
        ]));
        if args == r::ROUTE_STATUS {
            match case {
                "route-key" => return Err(r::Error::new("KEYERROR", "'fixture'")),
                "route-value" => return Err(r::Error::new("VALUEERROR", "fixture")),
                "route-permission" => return Err(r::Error::new("PERMISSIONERROR", "fixture")),
                "route-unicode" => return Err(r::Error::new("UNICODEDECODEERROR", "fixture")),
                "route-timeout" => return Err(r::Error::new("TIMEOUTEXPIRED", "fixture")),
                "route-type" => return Err(r::Error::new("TYPEERROR", "fixture")),
                _ => (),
            }
            let active = if case == "active" {
                parse("{}")
            } else {
                Value::Null
            };
            return response(
                0,
                &Value::object(vec![("schemaVersion", i(1)), ("active", active)]),
            );
        }
        if args == r::NISI_STATUS {
            let mut status = field(&inventory, "nisi").clone();
            status.set(
                "recoveryRequired",
                Value::Bool(pending.exists() || case == "missing"),
            );
            let mut data = inventory.clone();
            data.set("nisi", status);
            return response(0, &data);
        }
        if args == r::JEV_STATUS {
            return response(
                0,
                &Value::object(vec![
                    ("kind", s("chami.intake.typesafe.status.v1")),
                    ("enabled", Value::Bool(case != "jev")),
                    ("network_contacted", Value::Bool(false)),
                ]),
            );
        }
        assert_eq!(args, r::NISI_RECOVER);
        match case {
            "busy" => return response(3, &parse(r#"{"code":"NISI_OWNER_BUSY"}"#)),
            "timeout" => return Err(r::Error::new("TIMEOUTEXPIRED", "fixture")),
            "invalid" => {
                return Ok(r::CommandResult {
                    returncode: 0,
                    stdout: b"!".to_vec(),
                })
            }
            "wrong" => return response(0, &parse("{}")),
            "mismatch" => {
                private_file(&destination, &fs::read(&pending).expect("pending"), 0o600);
                fs::remove_file(&pending).expect("moved");
            }
            "unconfirmed" => fs::remove_file(&pending).expect("missing destination"),
            "retained" => (),
            _ => fs::rename(&pending, &destination).expect("owner move"),
        }
        response(0, &recovered)
    })
}

#[test]
// online_code_repair.py: def _fix_nisi(self)
fn recovery_conditions_and_journal() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let inventory = parse(
        r#"{"kind":"codemode.integrations.v1","nisi":{"status":"ADAPTER_PRESENT","root":"fixture","recoveryRequired":false,"ownership_scope":"local","model_inference":"NOT_RUN","workflow_acceptance":"NOT_RUN"}}"#,
    );
    let recovered = parse(
        r#"{"kind":"codemode.integrations.v1","status":"RECOVERY_ACKNOWLEDGED","remoteInferenceStopped":"NOT_OBSERVED","certification":"NOT_RUN"}"#,
    );
    let idle = parse(
        r#"[{"type":"llm","status":"idle","queued":0,"identifier":"alpha","modelKey":"alpha"},{"type":"llm","status":"idle","queued":0,"identifier":"beta","modelKey":"beta"}]"#,
    );
    let busy = parse(r#"[{"type":"llm","status":"loading","queued":1}]"#);
    for case in [
        "clear",
        "pair",
        "jev",
        "active",
        "missing",
        "unsafe",
        "young",
        "future",
        "absent",
        "owner",
        "llm",
        "sockets",
        "changed",
        "busy",
        "timeout",
        "invalid",
        "wrong",
        "mismatch",
        "unconfirmed",
        "retained",
        "recovered",
        "legacy",
        "server-runtime",
        "server-type",
        "server-control",
        "pair-runtime",
        "route-key",
        "route-value",
        "route-permission",
        "route-unicode",
        "route-timeout",
        "route-type",
    ] {
        let dir = root.0.join(case);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .expect("private state");
        let pending = dir.join("pending.json");
        let router = dir.join("router.lock");
        let journal = dir.join("journal");
        let mut marker = Value::object(vec![
            ("kind", s("codemode.nisi.pending.v1")),
            (
                "started_unix",
                i(match case {
                    "young" => 999,
                    "future" => 1010,
                    _ => 400,
                }),
            ),
            ("input_sha256", s(&"b".repeat(64))),
        ]);
        if case != "legacy" {
            marker.set("runId", s("fixture"));
            marker.set("operation", s("review"));
        }
        if !matches!(case, "clear" | "missing" | "pair" | "pair-runtime" | "jev") {
            private_file(
                &pending,
                json::dumps(&marker, json::DUMPS_COMPACT).as_bytes(),
                if case == "unsafe" { 0o640 } else { 0o600 },
            );
        }
        if case != "absent" {
            private_file(&router, b"", 0o600)
        }
        if case != "owner" {
            private_file(&dir.join("owner.lock"), b"", 0o600)
        }
        let trace: Trace = Arc::default();
        let runner = recovery_runner(
            case,
            &dir,
            inventory.clone(),
            recovered.clone(),
            trace.clone(),
        );
        let mut options = r::Options::scripted(&dir, runner);
        options.l2_open = true;
        options.nisi_pending_path = pending.clone();
        options.router_lock_path = Some(router);
        options.fix_journal_path = Some(journal.clone());
        options.clock = Arc::new(|| 1000.125);
        let log = trace.clone();
        let idle_list = idle.clone();
        let busy_list = busy.clone();
        options.lms_ps = Some(Arc::new(move || {
            let mut log = log.lock().expect("trace");
            log.push(s("lms"));
            match case {
                "server-runtime" | "pair-runtime" => {
                    return Err(r::Error::new("RUNTIMEERROR", "fixture"))
                }
                "server-type" => return Err(r::Error::new("TYPEERROR", "fixture")),
                "server-control" => return Err(r::Error::new("CONTROLERROR", "fixture")),
                _ => (),
            }
            if case == "pair" {
                let Value::Array(rows) = &idle_list else {
                    panic!("models")
                };
                return Ok(arr(rows[..1].to_vec()));
            }
            if case == "llm" && log.iter().filter(|v| **v == s("lms")).count() == 2 {
                return Ok(busy_list.clone());
            }
            Ok(idle_list.clone())
        }));
        let log = trace.clone();
        options.loopback_sockets = Some(Arc::new(move || {
            log.lock().expect("trace").push(s("sockets"));
            Ok(if case == "sockets" {
                "bad"
            } else {
                "p83\ncfixture\nf1\nn127.0.0.1:54102\nTST=LISTEN\n"
            }
            .into())
        }));
        options.verified_listener = Arc::new(|| Some(("127.0.0.1".into(), 54102, 83)));
        let path = pending.clone();
        let log = trace.clone();
        options.sleep = Some(Arc::new(move |seconds| {
            log.lock()
                .expect("trace")
                .push(arr(vec![s("sleep"), Value::Float(seconds)]));
            if case == "changed" {
                fs::write(&path, b"{}").expect("changed marker")
            }
        }));
        let repair = r::OnlineCodeRepair::new(options);
        let first = repair.request_fix("nisi").expect("request");
        assert!(repair.join(5.0));
        let calls = arr(trace.lock().expect("trace").clone());
        let destination = dir.join(format!("recovered-{}.json", "a".repeat(32)));
        let result = arr(vec![
            first,
            repair.read(),
            calls,
            Value::string(fs::read_to_string(journal).expect("journal")),
            Value::Bool(pending.exists()),
            Value::Bool(destination.exists()),
        ]);
        oracle.check(
            arr(vec![
                s("nisi"),
                s(case),
                marker,
                inventory.clone(),
                recovered.clone(),
                idle.clone(),
                busy.clone(),
            ]),
            Ok(result),
        );
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _verified_direct_endpoint()
fn endpoint_and_inventory() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, n) = fuzz();
    let payloads = [
        parse(r#"{"models":[]}"#),
        parse(r#"{"models":[null]}"#),
        parse("{}"),
        parse(r#"{"models":[{"key":"fixture"}]}"#),
    ];
    let states = ["stopped", "missing", "changed", "foreign", "free", "busy"];
    for case in 0..states.len() + n {
        let mode = if case < states.len() {
            states[case]
        } else {
            *rng.choice(&states)
        };
        let payload = if case < states.len() {
            payloads[0].clone()
        } else {
            rng.choice(&payloads).clone()
        };
        let status = if mode == "missing" {
            Value::Null
        } else {
            Value::object(vec![
                ("running", Value::Bool(mode != "stopped")),
                ("port", i(54102)),
            ])
        };
        let listener = || {
            (
                83,
                if mode == "foreign" {
                    "other".to_owned()
                } else {
                    "lmstudio".to_owned()
                },
                "fixture".to_owned(),
            )
        };
        let verified = || r::verify_endpoint(&status, None, |_| Some(listener()));
        let endpoint = verified().map_or(Value::Null, |(host, port, (pid, owner, file))| {
            arr(vec![
                Value::object(vec![
                    ("host", s(&host)),
                    ("port", i(port.into())),
                    ("portSource", s("lms")),
                ]),
                arr(vec![i(pid.into()), s(&owner), s(&file)]),
            ])
        });
        let (api, activity) = r::runtime_sources(
            verified,
            |_| Some(payload.clone()),
            |_| (mode != "changed").then(listener),
            || Some(payload.clone()),
        )
        .expect("sample");
        let free = r::loopback_port_free(|port| {
            assert_eq!(port, 1234);
            Ok(mode == "free")
        })
        .expect("mock bind");
        oracle.check(
            arr(vec![s("native"), s(mode), payload]),
            Ok(arr(vec![
                endpoint,
                Value::Bool(api),
                Value::Bool(activity),
                Value::Bool(free),
            ])),
        );
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def loopback_api_sockets()
fn cancellable_listings() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, n) = fuzz();
    for index in 0..n + 6 {
        let mode = match index {
            0 => "absent",
            1 => "changed",
            2 => "sockets",
            _ => "lms",
        };
        let output = match index {
            0..=2 => "listing".to_owned(),
            3 => "[]".into(),
            4 => "[".into(),
            5 => r#"{"ok":1,"ok":2}"#.into(),
            _ => soup(&mut rng, 6),
        };
        let command = |args: Vec<std::ffi::OsString>, limit: usize, timeout: f64, codes: &[i32]| {
            assert_eq!(timeout, 5.0);
            if mode == "lms" {
                assert_eq!(args, ["fixture", "ps", "--json"]);
                assert_eq!(limit, 524288);
                assert_eq!(codes, [0]);
            } else {
                assert_eq!(
                    args,
                    [
                        "/usr/sbin/lsof",
                        "-nP",
                        "-b",
                        "-w",
                        "-F",
                        "pcnT",
                        "-iTCP@127.0.0.1:54102"
                    ]
                );
                assert_eq!(limit, 65536);
                assert_eq!(codes, [0, 1]);
            }
            Ok(output.clone())
        };
        let listener = || (83, "lmstudio".to_owned(), "fixture".to_owned());
        let result = if mode == "lms" {
            r::lms_ps_listing_with(|| Ok("fixture".into()), command)
        } else {
            r::loopback_api_sockets_with(
                || (mode != "absent").then(|| ("127.0.0.1".into(), 54102, listener())),
                |args, limit, timeout, codes| {
                    command(
                        args.into_iter().map(Into::into).collect(),
                        limit,
                        timeout,
                        codes,
                    )
                },
                |_| (mode != "changed").then(listener),
            )
            .map(Value::string)
        };
        oracle.check(arr(vec![s("listing"), s(mode), s(&output)]), result);
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _call(self, args, *, data=None, timeout=12)
fn reader_guards_and_repeat() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    for mode in ["lock", "unknown", "blocked", "clear"] {
        let calls: Trace = Arc::default();
        let log = calls.clone();
        let mut options = r::Options::scripted(
            &root.0,
            Arc::new(move |args, _, _| {
                log.lock()
                    .expect("calls")
                    .push(arr(args.iter().map(|a| s(a)).collect()));
                response(
                    3,
                    &parse(
                        r#"{"schemaVersion":1,"operation":"readiness","status":"unavailable","evidence":"launcher-timeout"}"#,
                    ),
                )
            }),
        );
        let first_count = Mutex::new(match mode {
            "blocked" => Some(1),
            "unknown" => None,
            _ => Some(0),
        });
        options.l2_open = true;
        options.guard_windows_reader = true;
        options.stuck_readers = Arc::new(move || first_count.lock().expect("readers").replace(0));
        let repair = r::OnlineCodeRepair::new(options);
        let lock = (mode == "lock").then(|| r::WINDOWS_WORKER_IO_LOCK.lock().expect("hold"));
        let first = repair.request_entry();
        assert!(repair.join(5.0));
        let previous = repair.read();
        drop(lock);
        let second = repair.request_entry();
        assert!(repair.join(5.0));
        repair.cancel();
        let trace = arr(calls.lock().expect("calls").clone());
        oracle.check(
            arr(vec![s("gate"), s(mode)]),
            Ok(arr(vec![
                first,
                previous,
                second,
                repair.read(),
                repair.request(),
                trace,
            ])),
        );
    }
    oracle.finish();
}

#[test]
fn panic_in_repair_settles_and_wakes_joiners() {
    let root = Temp::new();
    let mut options = scripted(&root.0);
    options.l2_open = true;
    let repair = r::OnlineCodeRepair::new(options);
    for id in 1..=2 {
        assert_eq!(field(&repair.request(), "operationId"), &i(id));
        assert!(repair.join(5.));
        assert_eq!(field(&repair.read(), "status"), &s("error"));
    }
}
