pub mod oracle_io;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::py_int::PyInt;
use agiw_orchestrator_mcp::telemetry_live::{
    afm_status, bounded_command, bounded_lms_json, collect_lms_activity, find_lms,
    inventory_listener, listener_executable, lms_server_status, observe_retry, private_dir,
    process_table, real_root, router_listing, router_namespace_initialized, router_note,
    router_openers, router_record, safe_file, system_run, CommandOutcome, CommandSpec, LmsError,
    LmsStatusCache, Opener, ProcessInfo, RouterRecordCache, TelemetryRoots,
};
use agiw_orchestrator_mcp::telemetry_records::TelemetryError;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ORACLE: &str = r#"
import json, os, pathlib, platform, sys, threading
from unittest.mock import patch
sys.path.insert(0, sys.argv[1])
import telemetry
import telemetry_records
run_command = retain_session_leader(telemetry._bounded_command)

def fixture_command(arguments, **kwargs):
    if arguments[:1] == ["/bin/ps"]:
        assert arguments == ["/bin/ps", "-axo", "uid=,comm=", "-ww"], arguments
        return f"{os.getuid()} llmster\n"
    return run_command(arguments, **kwargs)

telemetry._bounded_command = fixture_command

def fail(code):
    if code == "FILENOTFOUNDERROR":
        raise FileNotFoundError("fixture")
    if code == "TIMEOUTERROR":
        raise TimeoutError("fixture")
    if code == "PERMISSIONERROR":
        raise PermissionError("fixture")
    if code == "OSERROR":
        raise OSError("fixture")
    if code == "VALUEERROR":
        raise ValueError("fixture")
    if code == "SUBPROCESSERROR":
        raise telemetry.subprocess.SubprocessError("fixture")
    if code == "UNICODEDECODEERROR":
        b"\xff".decode("utf-8")
    raise RuntimeError(code)

assert sys.implementation.name == "cpython"
print(json.dumps({"version": platform.python_version()}, separators=(",", ":")), flush=True)
for line in sys.stdin:
    case = json.loads(line)
    kind = case["kind"]
    try:
        if kind == "safe_file":
            if case.get("fifo"):
                os.mkfifo(case["path"], 0o600)
            answer = telemetry_records._safe_file(pathlib.Path(case["path"]), case["limit"])
        elif kind == "afm_status":
            answer = telemetry._afm_status(pathlib.Path(case["path"]))
        elif kind == "router_namespace":
            saved = telemetry._ROUTER_ROOT
            telemetry._ROUTER_ROOT = pathlib.Path(case["root"])
            try:
                answer = telemetry._router_namespace_initialized()
            finally:
                telemetry._ROUTER_ROOT = saved
        elif kind == "router_listing":
            answer = telemetry._router_listing(pathlib.Path(case["path"]), case["suffix"])
        elif kind == "private_dir":
            answer = telemetry._private_dir(pathlib.Path(case["path"]))
        elif kind == "observe_retry":
            actions = iter(case["actions"])
            sleeps = []
            saved_reader, saved_sleep = telemetry._safe_file, telemetry.time.sleep
            def reader(path, limit):
                action = next(actions)
                if action == "ok":
                    return {"value": limit}
                if action == "missing":
                    raise FileNotFoundError("fixture")
                if action == "changed":
                    raise telemetry._RecordChanged("fixture")
                raise ValueError("fixture")
            telemetry._safe_file = reader
            telemetry.time.sleep = lambda seconds: sleeps.append(seconds)
            try:
                answer = {"result": telemetry._observe_retry(pathlib.Path("fixture"), case["limit"]), "sleeps": sleeps}
            finally:
                telemetry._safe_file, telemetry.time.sleep = saved_reader, saved_sleep
        elif kind == "router_note":
            answer = telemetry._router_note(pathlib.Path(case["root"]), case["runId"])
        elif kind == "router_record":
            if case.get("clearCache"):
                telemetry._ROUTER_RECORD_CACHE.clear()
            path = pathlib.Path(case["path"])
            info = pathlib.Path(case.get("infoPath", case["path"])).lstat()
            if case.get("unlinkAfterStat"):
                path.unlink()
            status, value = telemetry._router_record(path, info)
            answer = {"status": status, "value": value}
        elif kind == "router_openers":
            calls = []
            saved = telemetry._bounded_command
            def command(arguments, **kwargs):
                calls.append((arguments, kwargs))
                if case["outcome"] != "ok":
                    fail(case["outcome"])
                return case["output"]
            telemetry._bounded_command = command
            try:
                value = telemetry._router_openers(pathlib.Path(case["root"]))
            finally:
                telemetry._bounded_command = saved
            arguments, kwargs = calls[0]
            answer = {
                "value": value,
                "call": {"arguments": arguments, "limit": kwargs["limit"], "okCodes": list(kwargs["ok_codes"])},
            }
        elif kind == "listener_executable":
            answer = telemetry._listener_executable(case["pid"])
        elif kind == "inventory_listener":
            calls = []
            saved_command, saved_executable, saved_home = telemetry._bounded_command, telemetry._listener_executable, telemetry._HOME
            def command(arguments, **kwargs):
                calls.append((arguments, kwargs))
                if case["outcome"] != "ok":
                    fail(case["outcome"])
                return case["output"]
            telemetry._bounded_command = command
            lookups = []
            def resolve(pid):
                lookups.append(pid)
                return case.get("executable")
            telemetry._listener_executable = resolve
            telemetry._HOME = pathlib.Path(case["home"])
            try:
                value = telemetry._inventory_listener(case["port"])
            finally:
                telemetry._bounded_command, telemetry._listener_executable, telemetry._HOME = saved_command, saved_executable, saved_home
            arguments, kwargs = calls[0]
            answer = {
                "value": value,
                "call": {"arguments": arguments, "limit": kwargs["limit"], "okCodes": list(kwargs["ok_codes"])},
            }
            if case.get("track"):
                answer["lookups"] = lookups
        elif kind == "process_table":
            calls = []
            saved = telemetry._bounded_command
            def command(arguments, **kwargs):
                calls.append((arguments, kwargs))
                if case["outcome"] != "ok":
                    fail(case["outcome"])
                return case["output"]
            telemetry._bounded_command = command
            try:
                pids = case["pids"]
                if case.get("huge"):
                    pids.append(10**4300)
                value = telemetry._process_table(pids)
            finally:
                telemetry._bounded_command = saved
            if not calls:
                answer = {"value": value, "call": None}
            else:
                arguments, kwargs = calls[0]
                env = kwargs["env"]
                answer = {
                    "value": value,
                    "call": {
                        "arguments": arguments,
                        "limit": kwargs["limit"],
                        "okCodes": list(kwargs["ok_codes"]),
                        "lcAllRemoved": "LC_ALL" not in env,
                        "lcTime": env["LC_TIME"],
                        "tz": env["TZ"],
                    },
                }
        elif kind == "real_root":
            answer = str(telemetry._real_root(pathlib.Path(case["root"])))
        elif kind == "bounded_command":
            inherited_fd = case.get("inheritedFd")
            keeper = None
            if isinstance(inherited_fd, int):
                keeper = os.open(os.devnull, os.O_RDONLY)
                if keeper == inherited_fd:
                    os.set_inheritable(keeper, True)
                else:
                    os.dup2(keeper, inherited_fd, inheritable=True)
            env = os.environ.copy()
            for key in case.get("remove", []):
                env.pop(key, None)
            env.update(case.get("set", {}))
            cancel = threading.Event()
            timer = None
            if case.get("cancel") == "before":
                cancel.set()
            elif case.get("cancel") == "during":
                timer = threading.Timer(0.05, cancel.set)
                timer.start()
            try:
                answer = telemetry._bounded_command(
                    case["arguments"],
                    limit=case["limit"],
                    timeout=case["timeout"],
                    ok_codes=tuple(case["okCodes"]),
                    merge_stderr=case["mergeStderr"],
                    env=env,
                    cancel=cancel if case.get("cancel") else None,
                )
            finally:
                if timer:
                    timer.cancel()
                    timer.join()
                if isinstance(inherited_fd, int):
                    os.close(inherited_fd)
                    if keeper != inherited_fd:
                        os.close(keeper)
        elif kind == "confstr_path":
            answer = os.confstr("CS_PATH")
        elif kind == "find_lms":
            saved_home = telemetry._HOME
            saved_cwd = os.getcwd()
            saved_confstr = os.confstr
            path_was_set = "PATH" in os.environ
            saved_path = os.environ.get("PATH")
            if "fifo" in case:
                os.mkfifo(case["fifo"], 0o700)
            telemetry._HOME = pathlib.Path(case["home"])
            if case.get("unsetPath"):
                os.chdir(case["cwd"])
                os.environ.pop("PATH", None)
                os.confstr = lambda name: case["confstrPath"] if name == "CS_PATH" else saved_confstr(name)
            else:
                os.chdir(case["cwd"])
                os.environ["PATH"] = case["path"]
            try:
                answer = telemetry._find_lms()
            finally:
                os.chdir(saved_cwd)
                os.confstr = saved_confstr
                if path_was_set:
                    os.environ["PATH"] = saved_path
                else:
                    os.environ.pop("PATH", None)
                telemetry._HOME = saved_home
        elif kind == "relative_lms":
            saved_home, saved_cwd, saved_path = telemetry._HOME, os.getcwd(), os.environ.get("PATH")
            telemetry._HOME = pathlib.Path(case["home"])
            os.chdir(case["cwd"])
            os.environ["PATH"] = case["path"]
            try:
                answer = telemetry._bounded_lms_json([], 64)
            finally:
                telemetry._HOME = saved_home
                os.chdir(saved_cwd)
                if saved_path is None:
                    os.environ.pop("PATH", None)
                else:
                    os.environ["PATH"] = saved_path
        elif kind == "bounded_lms_json":
            saved = telemetry._find_lms
            telemetry._find_lms = lambda: case.get("executable")
            try:
                answer = telemetry._bounded_lms_json(case["arguments"], case["limit"], timeout=case["timeout"])
            finally:
                telemetry._find_lms = saved
        elif kind == "lms_sample":
            home = pathlib.Path(case["home"])
            checks, history = [], []
            initial = [f"{os.getuid()} /sbin/launchd", ""] if case["reopen"] else []
            def processes(arguments, *, limit, timeout):
                assert arguments == ["/bin/ps", "-axo", "uid=,comm=", "-ww"], arguments
                checks.append([arguments, limit, timeout])
                if initial:
                    return initial.pop(0)
                if case["outcome"] != "ok":
                    fail(case["outcome"])
                return case["listing"]
            sources, models = [], case["models"]
            cache = {"nextCheck": float("-inf"), "value": None}
            with (patch.object(telemetry, "_bounded_command", processes),
                  patch.object(telemetry, "_LMS_STATUS_CACHE", cache),
                  patch.object(telemetry, "_HOME", home), patch.dict(os.environ, PATH=case["bin"])):
                for _ in range(len(initial)):
                    history.append(telemetry._lms_server_status())
                status = telemetry._lms_server_status()
                try:
                    inventory = {"ok": telemetry._bounded_lms()}
                except Exception as error:
                    inventory = {"error": type(error).__name__.upper()}
                    if isinstance(error, (telemetry._LMStudioUnknownError, telemetry._LMStudioNotRunningError)):
                        cause = error.__cause__
                        inventory.update(message=str(error), cause=type(cause).__name__.upper() if cause else None)
                        if cause is not None and case["outcome"] == "ok":
                            inventory["causeMessage"] = str(cause)
                observations = telemetry._collect_lms_activity(1000.0, sources, models)
            answer = {"checks": checks, "history": history, "status": status, "inventory": inventory,
                      "backoff": cache["nextCheck"] > telemetry.time.monotonic(),
                      "sources": sources, "models": models, "observations": observations,
                      "calls": os.fsdecode((pathlib.Path(case["bin"]) / "lms.calls").read_bytes())}
        elif kind == "lms_status":
            outcomes = iter(case["outcomes"])
            times = iter(case["times"])
            calls = [0]
            saved_runner, saved_clock, saved_cache = telemetry._bounded_lms_json, telemetry.time.monotonic, telemetry._LMS_STATUS_CACHE
            def runner(arguments, limit, timeout=telemetry._LMS_COMMAND_TIMEOUT):
                calls[0] += 1
                outcome = next(outcomes)
                if "error" in outcome:
                    fail(outcome["error"])
                return outcome["value"]
            telemetry._bounded_lms_json = runner
            telemetry.time.monotonic = lambda: next(times)
            telemetry._LMS_STATUS_CACHE = {"nextCheck": float("-inf"), "value": None}
            try:
                values = [telemetry._lms_server_status() for _ in case["times"]]
                answer = {"values": values, "calls": calls[0], "nextCheck": telemetry._LMS_STATUS_CACHE["nextCheck"]}
            finally:
                telemetry._bounded_lms_json, telemetry.time.monotonic, telemetry._LMS_STATUS_CACHE = saved_runner, saved_clock, saved_cache
        elif kind == "live_activity":
            saved_home, saved_path = telemetry._HOME, os.environ.get("PATH")
            telemetry._HOME = pathlib.Path(case["home"])
            os.environ["PATH"] = ""
            sources, models = [], {}
            try:
                observations = telemetry._collect_lms_activity(1000.0, sources, models)
                answer = {"sources": sources, "models": models, "observations": observations}
            finally:
                telemetry._HOME = saved_home
                if saved_path is None:
                    os.environ.pop("PATH", None)
                else:
                    os.environ["PATH"] = saved_path
        elif kind == "collect_lms_activity":
            saved = telemetry._bounded_lms
            def runner():
                if case["outcome"] != "ok":
                    fail(case["outcome"])
                return case["payload"]
            telemetry._bounded_lms = runner
            sources = case["sources"]
            models = case["models"]
            try:
                observations = telemetry._collect_lms_activity(case["sampled"], sources, models)
            finally:
                telemetry._bounded_lms = saved
            answer = {"sources": sources, "models": models, "observations": observations}
        else:
            raise RuntimeError("unknown kind")
    except Exception as exc:
        result = {"error": type(exc).__name__.upper()}
    else:
        result = {"ok": answer}
    print(json.dumps(result, sort_keys=True, separators=(",", ":")), flush=True)
"#;

struct Scratch {
    path: PathBuf,
    descendants: Vec<PathBuf>,
}

impl Scratch {
    // telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
    fn new() -> Self {
        Self {
            path: agiw_orchestrator_mcp::urandom::mkdtemp("agiw-telemetry-live-").expect("mkdtemp"),
            descendants: Vec::new(),
        }
    }

    // telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
    fn path(&self) -> &Path {
        &self.path
    }

    // telemetry.py: def _private_dir(directory: Path) -> str
    fn mkdir(&self, relative: &str, mode: u32) -> PathBuf {
        let path = self.path.join(relative);
        std::fs::create_dir_all(&path).expect("create fixture directory");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
            .expect("fixture directory mode");
        path
    }

    // telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
    fn write(&self, relative: &str, content: &[u8], mode: u32) -> PathBuf {
        let path = self.path.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create fixture parent");
        }
        std::fs::write(&path, content).expect("write fixture");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
            .expect("fixture mode");
        path
    }

    // telemetry.py: def _find_lms() -> str | None
    fn script(&self, relative_home: &str, body: &str) -> (PathBuf, PathBuf) {
        let home = self.mkdir(relative_home, 0o700);
        let executable = home.join(".lmstudio/bin/lms");
        std::fs::create_dir_all(executable.parent().expect("lms parent"))
            .expect("create lms parent");
        std::fs::write(&executable, format!("#!/bin/sh\n{body}\n")).expect("write lms");
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))
            .expect("executable lms");
        (home, executable)
    }

    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn with_descendant(
        &mut self,
        relative_home: &str,
        mode: &str,
        command: &str,
    ) -> (PathBuf, PathBuf) {
        let (home, executable) = self.script(
            relative_home,
            &format!(r#"exec "$0.python" -IB "$0.fixture" "$0" {mode}"#),
        );
        if !executable.with_extension("python").exists() {
            symlink(oracle_io::python(), executable.with_extension("python"))
                .expect("fixture Python");
        }
        std::fs::write(
            executable.with_extension("fixture"),
            include_str!("telemetry_live_parity/descendant.pyfragment"),
        )
        .expect("fixture");
        std::fs::write(executable.with_extension("command"), command).expect("command");
        self.descendants
            .push(executable.with_extension("child.pid"));
        (home, executable)
    }

    // telemetry.py: def _bounded_lms_json(arguments: list[str], limit: int, *, timeout: float = _LMS_COMMAND_TIMEOUT) -> Any
    fn release_lms(&self, executable: &Path) {
        let (marker, lease) = descendant_lease(executable);
        assert!(self.descendants.contains(&marker));
        assert!(
            matches!(lease.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
            "LMS descendant survives CLI cleanup"
        );
        std::fs::remove_file(marker).expect("release LMS descendant");
        wait_for_descendant(&lease).expect("LMS descendant survived release");
    }
}

impl Drop for Scratch {
    // telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
    fn drop(&mut self) {
        for marker in &self.descendants {
            if let Ok(lease) = std::fs::File::open(marker) {
                drop(std::fs::remove_file(marker));
                drop(wait_for_descendant(&lease));
            }
        }
        drop(std::fs::remove_dir_all(&self.path));
    }
}

struct Oracle {
    pipe: oracle_io::Oracle,
    home: Scratch,
}

impl Oracle {
    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("repository root");
        let home = Scratch::new();
        let mut pipe = oracle_io::Oracle::new(
            Command::new(oracle_io::python())
                .args(["-I", "-B", "-c"])
                .arg(format!(
                    "{}{ORACLE}",
                    include_str!("unreaped_session.pyfragment")
                ))
                .arg(root)
                .env("HOME", home.path())
                .env("TMPDIR", home.path()),
        );
        let version = pipe.read();
        assert_eq!(
            version.trim(),
            r#"{"version":"3.13.18"}"#,
            "the parity suite requires CPython 3.13.18"
        );
        Self { pipe, home }
    }

    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn runner(&self) -> impl FnMut(&CommandSpec) -> CommandOutcome + '_ {
        |request| {
            if let Some(table) = running_lmstudio(request) {
                return table;
            }
            let mut spec = request.clone();
            for name in ["HOME", "TMPDIR"] {
                if !spec.env_remove.iter().any(|key| key == name)
                    && !spec.env_set.iter().any(|(key, _)| key == name)
                {
                    spec.env_set.push((
                        name.into(),
                        self.home.path().to_str().expect("fixture directory").into(),
                    ));
                }
            }
            system_run(&spec)
        }
    }

    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn ask(&mut self, case: &Value) -> Value {
        let line = self.pipe.ask(&json::dumps(case, json::DUMPS_COMPACT));
        match json::loads(line.trim_end(), json::LOADS) {
            Parsed::Value(value) => value,
            other => panic!("oracle answer parsed as {other:?}: {line}"),
        }
    }
}

impl Drop for Oracle {
    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.pipe.finish();
        }
    }
}

macro_rules! value {
    ($text:expr) => {{
        match json::loads($text, json::LOADS) {
            Parsed::Value(value) => value,
            other => panic!("fixture parsed as {other:?}"),
        }
    }};
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn assert_same(case: &Value, python: &Value, rust: &Value) {
    assert_eq!(
        json::dumps(rust, json::DUMPS_COMPACT_SORTED),
        json::dumps(python, json::DUMPS_COMPACT_SORTED),
        "case {}",
        json::dumps(case, json::DUMPS_COMPACT_SORTED)
    );
}

// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
fn wire_result(result: Result<Value, TelemetryError>) -> Value {
    match result {
        Ok(value) => Value::object(vec![("ok", value)]),
        Err(TelemetryError(code)) => {
            Value::object(vec![("error", Value::string(code.to_string()))])
        }
    }
}

// telemetry.py: def _require_lmstudio_running(), def _bounded_lms_json(arguments, limit, *, timeout)
fn wire_lms_result(result: Result<Value, LmsError>) -> Value {
    match result {
        Ok(value) => wire_ok(value),
        Err(error) => {
            let mut value = wire_result(Err(error.kind));
            if error.message.is_some() {
                value.set("message", Value::string(error.to_string()));
                assert_eq!(
                    std::error::Error::source(&error).is_some(),
                    error.cause.is_some()
                );
                value.set(
                    "cause",
                    error
                        .cause
                        .as_ref()
                        .map_or(Value::Null, |cause| Value::string(cause.kind.0)),
                );
                if let Some(text) = error.cause.as_ref().and_then(|cause| cause.message) {
                    value.set("causeMessage", Value::string(text));
                }
            }
            value
        }
    }
}

// telemetry.py: def _afm_status(path: Path = _AFM_EXECUTABLE) -> dict[str, Any]
fn wire_ok(value: Value) -> Value {
    Value::object(vec![("ok", value)])
}

// telemetry.py: def _router_listing(directory: Path, suffix: str) -> tuple[list[str], bool, str]
fn listing_value(value: (Vec<String>, bool, String)) -> Value {
    Value::Array(vec![
        Value::Array(value.0.into_iter().map(Value::string).collect()),
        Value::Bool(value.1),
        Value::string(value.2),
    ])
}

// telemetry.py: def _router_openers(root: Path) -> list[tuple[int, str, str]] | None
fn openers_value(value: Option<Vec<Opener>>) -> Value {
    value.map_or(Value::Null, |rows| {
        Value::Array(
            rows.into_iter()
                .map(|row| {
                    Value::Array(vec![
                        Value::Integer(row.pid.lexeme()),
                        Value::string(row.access),
                        Value::string(row.name),
                    ])
                })
                .collect(),
        )
    })
}

// telemetry.py: def _router_record(path: Path, info: os.stat_result) -> tuple[str, dict[str, Any] | None]
fn router_record_value(value: (String, Option<Value>)) -> Value {
    Value::object(vec![
        ("status", Value::string(value.0)),
        ("value", value.1.unwrap_or(Value::Null)),
    ])
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn fake_outcome(outcome: &str, output: &str) -> CommandOutcome {
    match outcome {
        "ok" => CommandOutcome::Exited {
            code: Some(0),
            stdout: output.as_bytes().to_vec(),
        },
        "TIMEOUTERROR" => CommandOutcome::TimedOut,
        "FILENOTFOUNDERROR" => CommandOutcome::NotStarted(TelemetryError("FILENOTFOUNDERROR")),
        "PERMISSIONERROR" => CommandOutcome::NotStarted(TelemetryError("PERMISSIONERROR")),
        "OSERROR" => CommandOutcome::Exited {
            code: Some(3),
            stdout: output.as_bytes().to_vec(),
        },
        "VALUEERROR" => CommandOutcome::Oversized,
        other => panic!("unknown fake outcome {other}"),
    }
}

// telemetry.py: def _require_lmstudio_running()
fn running_lmstudio(spec: &CommandSpec) -> Option<CommandOutcome> {
    if spec.arguments.first().is_some_and(|arg| arg == "/bin/ps") {
        assert_eq!(spec.arguments, ["/bin/ps", "-axo", "uid=,comm=", "-ww"]);
        return Some(fake_outcome(
            "ok",
            &format!("{} llmster\n", agiw_posix_sys::getuid()),
        ));
    }
    None
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn command_call(spec: &CommandSpec, process: bool) -> Value {
    let mut call = Value::object(vec![
        (
            "arguments",
            Value::Array(
                spec.arguments
                    .iter()
                    .map(|value| Value::string(value.clone()))
                    .collect(),
            ),
        ),
        ("limit", Value::integer(spec.limit as i128)),
        (
            "okCodes",
            Value::Array(
                spec.ok_codes
                    .iter()
                    .map(|value| Value::integer(i128::from(*value)))
                    .collect(),
            ),
        ),
    ]);
    if process {
        call.set(
            "lcAllRemoved",
            Value::Bool(spec.env_remove.iter().any(|name| name == "LC_ALL")),
        );
        call.set(
            "lcTime",
            Value::string(agiw_orchestrator_mcp::python_str::fsdecode(
                &spec
                    .env_set
                    .iter()
                    .find(|(name, _)| name == "LC_TIME")
                    .expect("LC_TIME")
                    .1,
            )),
        );
        call.set(
            "tz",
            Value::string(agiw_orchestrator_mcp::python_str::fsdecode(
                &spec
                    .env_set
                    .iter()
                    .find(|(name, _)| name == "TZ")
                    .expect("TZ")
                    .1,
            )),
        );
    }
    call
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn process_value(value: BTreeMap<PyInt, ProcessInfo>) -> Value {
    Value::Object(
        value
            .into_iter()
            .map(|(pid, row)| {
                (
                    pid.lexeme().into(),
                    Value::Array(vec![
                        Value::Float(row.started),
                        Value::Array(row.arguments.into_iter().map(Value::string).collect()),
                    ]),
                )
            })
            .collect(),
    )
}

// telemetry.py: def _find_lms() -> str | None
fn roots(home: PathBuf, router_root: PathBuf) -> TelemetryRoots {
    TelemetryRoots {
        current_dir: home.clone(),
        home,
        default_search_path: agiw_posix_sys::default_search_path()
            .unwrap_or_else(|| OsString::from("/bin:/usr/bin")),
        router_root,
        router_script: PathBuf::from("/fixture/pipeline_router.py"),
        system_applications: PathBuf::from("/Applications"),
        uid: agiw_posix_sys::getuid(),
    }
}

#[test]
// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
fn record_files_match_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let valid = scratch.write("valid.json", br#"{"a":1}"#, 0o600);
    let duplicate = scratch.write("duplicate.json", br#"{"a":1,"a":2}"#, 0o600);
    let public = scratch.write("public.json", br#"{"a":1}"#, 0o644);
    let hard = scratch.write("hard.json", br#"{"a":1}"#, 0o600);
    std::fs::hard_link(&hard, scratch.path().join("hard-link.json")).expect("hard link");
    let link = scratch.path().join("link.json");
    symlink(&valid, &link).expect("record symlink");
    let valid_slash = PathBuf::from(format!("{}/", valid.to_str().expect("UTF-8 valid")));
    let empty = PathBuf::new();
    let nul = PathBuf::from("record\0path");
    for (path, limit) in [
        (&valid, 64),
        (&valid_slash, 64),
        (&valid, 2),
        (&duplicate, 64),
        (&public, 64),
        (&hard, 64),
        (&link, 64),
        (&empty, 64),
        (&nul, 64),
        (&scratch.path().join("missing.json"), 64),
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("safe_file")),
            (
                "path",
                Value::string(path.to_str().expect("UTF-8 fixture").to_string()),
            ),
            ("limit", Value::integer(limit)),
        ]);
        let python = oracle.ask(&case);
        let rust = wire_result(safe_file(path, limit as usize, agiw_posix_sys::getuid()));
        assert_same(&case, &python, &rust);
    }

    let python_record = scratch.write("python-cache/active.json", br#"{"value":1}"#, 0o600);
    let rust_record = scratch.write("rust-cache/active.json", br#"{"value":1}"#, 0o600);
    let mut cache = RouterRecordCache::default();
    for (clear_cache, unlink_after_stat) in [(true, false), (false, true)] {
        let case = Value::object(vec![
            ("kind", Value::string("router_record")),
            (
                "path",
                Value::string(
                    python_record
                        .to_str()
                        .expect("UTF-8 Python record")
                        .to_string(),
                ),
            ),
            ("clearCache", Value::Bool(clear_cache)),
            ("unlinkAfterStat", Value::Bool(unlink_after_stat)),
        ]);
        let rust_info = std::fs::symlink_metadata(&rust_record).expect("Rust record metadata");
        if unlink_after_stat {
            std::fs::remove_file(&rust_record).expect("unlink Rust cached record");
        }
        let python = oracle.ask(&case);
        let rust = wire_ok(router_record_value(router_record(
            &rust_record,
            &rust_info,
            3 * 1024 * 1024,
            agiw_posix_sys::getuid(),
            &mut cache,
        )));
        assert_same(&case, &python, &rust);
    }

    let python_record = scratch.write("python-cache/active.json", br#"{"value":2}"#, 0o600);
    let rust_record = scratch.write("rust-cache/active.json", br#"{"value":2}"#, 0o600);
    for (python_path, rust_path, mode, hard_link) in [
        (python_record, rust_record, 0o600, false),
        (
            scratch.write("python-hard/hard.json", br#"{"value":3}"#, 0o600),
            scratch.write("rust-hard/hard.json", br#"{"value":3}"#, 0o600),
            0o600,
            true,
        ),
        (
            scratch.write("python-public/public.json", br#"{"value":4}"#, 0o644),
            scratch.write("rust-public/public.json", br#"{"value":4}"#, 0o644),
            0o644,
            false,
        ),
    ] {
        if hard_link {
            std::fs::hard_link(&python_path, python_path.with_extension("link"))
                .expect("Python record hard link");
            std::fs::hard_link(&rust_path, rust_path.with_extension("link"))
                .expect("Rust record hard link");
        }
        std::fs::set_permissions(&python_path, std::fs::Permissions::from_mode(mode))
            .expect("Python record mode");
        std::fs::set_permissions(&rust_path, std::fs::Permissions::from_mode(mode))
            .expect("Rust record mode");
        let case = Value::object(vec![
            ("kind", Value::string("router_record")),
            (
                "path",
                Value::string(
                    python_path
                        .to_str()
                        .expect("UTF-8 Python record")
                        .to_string(),
                ),
            ),
            ("clearCache", Value::Bool(false)),
            ("unlinkAfterStat", Value::Bool(false)),
        ]);
        let python = oracle.ask(&case);
        let rust_info = std::fs::symlink_metadata(&rust_path).expect("Rust record metadata");
        let rust = wire_ok(router_record_value(router_record(
            &rust_path,
            &rust_info,
            3 * 1024 * 1024,
            agiw_posix_sys::getuid(),
            &mut cache,
        )));
        assert_same(&case, &python, &rust);
    }

    let python_info = scratch.write("python-absent/info.json", b"{}", 0o600);
    let rust_info_path = scratch.write("rust-absent/info.json", b"{}", 0o600);
    let python_missing = scratch.path().join("python-absent/missing.json");
    let rust_missing = scratch.path().join("rust-absent/missing.json");
    let case = Value::object(vec![
        ("kind", Value::string("router_record")),
        (
            "path",
            Value::string(
                python_missing
                    .to_str()
                    .expect("UTF-8 missing record")
                    .to_string(),
            ),
        ),
        (
            "infoPath",
            Value::string(python_info.to_str().expect("UTF-8 record info").to_string()),
        ),
        ("clearCache", Value::Bool(false)),
        ("unlinkAfterStat", Value::Bool(false)),
    ]);
    let python = oracle.ask(&case);
    let rust_info = std::fs::symlink_metadata(rust_info_path).expect("Rust absent metadata");
    let rust = wire_ok(router_record_value(router_record(
        &rust_missing,
        &rust_info,
        3 * 1024 * 1024,
        agiw_posix_sys::getuid(),
        &mut cache,
    )));
    assert_same(&case, &python, &rust);

    let executable = scratch.write("afm-executable", b"fixture", 0o700);
    let not_executable = scratch.write("afm-data", b"fixture", 0o600);
    let group_executable = scratch.write("afm-group-executable", b"fixture", 0o010);
    let afm_link = scratch.path().join("afm-link");
    symlink(&executable, &afm_link).expect("afm symlink");
    let executable_slash = PathBuf::from(format!("{}/", executable.to_str().expect("UTF-8 AFM")));
    let afm_link_slash = PathBuf::from(format!("{}/", afm_link.to_str().expect("UTF-8 AFM link")));
    let afm_nul = PathBuf::from("afm\0path");
    for path in [
        &executable,
        &executable_slash,
        &not_executable,
        &group_executable,
        &afm_link,
        &afm_link_slash,
        &empty,
        &afm_nul,
        &scratch.path().join("afm-missing"),
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("afm_status")),
            (
                "path",
                Value::string(path.to_str().expect("UTF-8 fixture").to_string()),
            ),
        ]);
        let python = oracle.ask(&case);
        let rust = wire_result(afm_status(path, agiw_posix_sys::getuid()));
        assert_same(&case, &python, &rust);
    }

    let router = scratch.mkdir("router", 0o700);
    scratch.mkdir("router/archive", 0o700);
    scratch.mkdir("router/checkpoints", 0o700);
    scratch.write("router/owner.lock", b"", 0o600);
    let router_link = scratch.path().join("router-link");
    symlink(&router, &router_link).expect("router symlink");
    let router_link_slash = PathBuf::from(format!(
        "{}/",
        router_link.to_str().expect("UTF-8 router link")
    ));
    let router_nul = PathBuf::from("router\0path");
    for root in [&router, &router_link_slash, &empty, &router_nul] {
        let case = Value::object(vec![
            ("kind", Value::string("router_namespace")),
            (
                "root",
                Value::string(root.to_str().expect("UTF-8 router").to_string()),
            ),
        ]);
        let python = oracle.ask(&case);
        let rust = wire_result(
            router_namespace_initialized(root, agiw_posix_sys::getuid()).map(Value::Bool),
        );
        assert_same(&case, &python, &rust);
    }

    let active = scratch.mkdir("router/active", 0o700);
    scratch.write("router/active/run-z.json", b"{}", 0o600);
    scratch.write("router/active/run-a.json", b"{}", 0o600);
    scratch.write("router/active/bad name.json", b"{}", 0o600);
    let active_link = scratch.path().join("active-link");
    symlink(&active, &active_link).expect("active symlink");
    let active_slash = PathBuf::from(format!("{}/", active.to_str().expect("UTF-8 active")));
    let active_link_slash = PathBuf::from(format!(
        "{}/",
        active_link.to_str().expect("UTF-8 active link")
    ));
    let active_nul = PathBuf::from("active\0path");
    for path in [
        &active,
        &active_slash,
        &active_link_slash,
        &empty,
        &active_nul,
        &scratch.path().join("absent-directory"),
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("router_listing")),
            (
                "path",
                Value::string(path.to_str().expect("UTF-8 fixture").to_string()),
            ),
            ("suffix", Value::string(".json")),
        ]);
        let python = oracle.ask(&case);
        let rust =
            wire_result(router_listing(path, ".json", agiw_posix_sys::getuid()).map(listing_value));
        assert_same(&case, &python, &rust);
    }
    for path in [&active_slash, &active_link_slash, &empty, &active_nul] {
        let case = Value::object(vec![
            ("kind", Value::string("private_dir")),
            (
                "path",
                Value::string(path.to_str().expect("UTF-8 fixture").to_string()),
            ),
        ]);
        let python = oracle.ask(&case);
        let rust = wire_result(private_dir(path, agiw_posix_sys::getuid()).map(Value::string));
        assert_same(&case, &python, &rust);
    }
    std::fs::set_permissions(&active, std::fs::Permissions::from_mode(0o755))
        .expect("unsafe active mode");
    let case = Value::object(vec![
        ("kind", Value::string("private_dir")),
        (
            "path",
            Value::string(active.to_str().expect("UTF-8 active").to_string()),
        ),
    ]);
    let python = oracle.ask(&case);
    let rust = wire_result(private_dir(&active, agiw_posix_sys::getuid()).map(Value::string));
    assert_same(&case, &python, &rust);

    for actions in [
        vec!["ok"],
        vec!["missing"],
        vec!["invalid"],
        vec!["changed", "ok"],
        vec!["changed", "changed", "changed"],
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("observe_retry")),
            ("limit", Value::integer(77)),
            (
                "actions",
                Value::Array(
                    actions
                        .iter()
                        .map(|item| Value::string((*item).to_string()))
                        .collect(),
                ),
            ),
        ]);
        let python = oracle.ask(&case);
        let mut queue: VecDeque<&str> = actions.into();
        let mut sleeps = Vec::new();
        let mut reader = |_path: &Path, limit: usize| match queue.pop_front().expect("action") {
            "ok" => Ok(Value::object(vec![(
                "value",
                Value::integer(limit as i128),
            )])),
            "missing" => Err(TelemetryError("FILENOTFOUNDERROR")),
            "changed" => Err(TelemetryError("_RECORDCHANGED")),
            "invalid" => Err(TelemetryError("VALUEERROR")),
            other => panic!("unknown action {other}"),
        };
        let mut sleeper = |duration: Duration| sleeps.push(duration.as_secs_f64());
        let result = observe_retry(Path::new("fixture"), 77, &mut reader, &mut sleeper);
        let answer = Value::object(vec![
            (
                "result",
                Value::Array(vec![
                    Value::string(result.0),
                    result.1.unwrap_or(Value::Null),
                ]),
            ),
            (
                "sleeps",
                Value::Array(sleeps.into_iter().map(Value::Float).collect()),
            ),
        ]);
        assert_same(&case, &python, &wire_ok(answer));
    }

    let notes = scratch.mkdir("router/notes", 0o700);
    let valid_note = value!(
        r#"{"schemaVersion":1,"kind":"codemode.router.note.v1","runId":"run-a","inputSha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","operation":"work","client":"codex","host":"mac","admission":"shared","phase":"running","resource":null,"step":"backend","sinceUnix":1000.0,"untilUnix":null,"pid":41}"#
    );
    let note_path = notes.join("run-a.json");
    std::fs::write(&note_path, json::dumps(&valid_note, json::DUMPS_COMPACT)).expect("write note");
    std::fs::set_permissions(&note_path, std::fs::Permissions::from_mode(0o600))
        .expect("note mode");
    let case = Value::object(vec![
        ("kind", Value::string("router_note")),
        (
            "root",
            Value::string(router.to_str().expect("UTF-8 router").to_string()),
        ),
        ("runId", Value::string("run-a")),
    ]);
    let python = oracle.ask(&case);
    let rust =
        wire_ok(router_note(&router, "run-a", agiw_posix_sys::getuid()).unwrap_or(Value::Null));
    assert_same(&case, &python, &rust);
    let mut empty_note = valid_note;
    empty_note.set("operation", Value::string(""));
    std::fs::write(&note_path, json::dumps(&empty_note, json::DUMPS_COMPACT))
        .expect("write empty note field");
    let python = oracle.ask(&case);
    let rust =
        wire_ok(router_note(&router, "run-a", agiw_posix_sys::getuid()).unwrap_or(Value::Null));
    assert_same(&case, &python, &rust);
}

#[test]
// telemetry.py: def _router_openers(root: Path) -> list[tuple[int, str, str]] | None
fn local_command_callers_match_python() {
    let mut scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let router = scratch.mkdir("router", 0o700);
    scratch.mkdir("router/locks", 0o700);
    scratch.write("router/owner.lock", b"", 0o600);
    let owner = router.join("owner.lock");
    let run_lock = router.join("locks/run-a.lock");
    let listing = format!(
        "p41\nf3\nau\nn{}\nf4\nar\nn{}\n",
        owner.to_str().expect("UTF-8 owner"),
        run_lock.to_str().expect("UTF-8 run lock")
    );
    for outcome in ["ok", "TIMEOUTERROR"] {
        let case = Value::object(vec![
            ("kind", Value::string("router_openers")),
            (
                "root",
                Value::string(router.to_str().expect("UTF-8 router").to_string()),
            ),
            ("outcome", Value::string(outcome.to_string())),
            ("output", Value::string(listing.clone())),
        ]);
        let python = oracle.ask(&case);
        let mut seen = None;
        let mut runner = |spec: &CommandSpec| {
            seen = Some(spec.clone());
            fake_outcome(outcome, &listing)
        };
        let value = router_openers(&mut runner, &router).expect("router root");
        let answer = Value::object(vec![
            ("value", openers_value(value)),
            (
                "call",
                command_call(seen.as_ref().expect("lsof call"), false),
            ),
        ]);
        assert_same(&case, &python, &wire_ok(answer));
    }

    let nul_router = PathBuf::from(format!("{}\0bad", router.to_str().expect("UTF-8 router")));
    let case = Value::object(vec![
        ("kind", Value::string("router_openers")),
        (
            "root",
            Value::string(nul_router.to_str().expect("UTF-8 NUL root").to_string()),
        ),
        ("outcome", Value::string("ok")),
        ("output", Value::string(listing.clone())),
    ]);
    let python = oracle.ask(&case);
    let mut runner = |_spec: &CommandSpec| panic!("NUL root must not run lsof");
    let rust = wire_result(router_openers(&mut runner, &nul_router).map(openers_value));
    assert_same(&case, &python, &rust);

    let home = scratch.mkdir("home", 0o700);
    let executable = home.join("Applications/LM Studio.app/Contents/MacOS/LM Studio");
    let listener_listing = "p41\nf5\nn127.0.0.1:1235\n";
    for (port, output, found) in [
        (1235_u16, listener_listing, Some(executable.clone())),
        (
            1235,
            "p41\nf5\nn127.0.0.1:1235\np42\nf6\nn*:1235\n",
            Some(executable.clone()),
        ),
        (
            1235,
            "n127.0.0.1:1235\np41\nf5\nn127.0.0.1:1235\n",
            Some(executable.clone()),
        ),
        (
            1235,
            "p0\nf4\nn127.0.0.1:1235\np41\nf5\nn127.0.0.1:1235\n",
            Some(executable.clone()),
        ),
        (
            1235,
            listener_listing,
            Some(PathBuf::from("/Applications/Other.app/Other")),
        ),
        (
            0,
            "p41\nf5\nn127.0.0.1:0\n",
            Some(PathBuf::from(
                "/Applications/LM Studio.app/Contents/MacOS/LM Studio",
            )),
        ),
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("inventory_listener")),
            (
                "home",
                Value::string(home.to_str().expect("UTF-8 home").to_string()),
            ),
            ("port", Value::integer(i128::from(port))),
            ("outcome", Value::string("ok")),
            ("output", Value::string(output.to_string())),
            (
                "executable",
                found.as_ref().map_or(Value::Null, |path| {
                    Value::string(path.to_str().expect("UTF-8 executable").to_string())
                }),
            ),
        ]);
        let python = oracle.ask(&case);
        let mut seen = None;
        let mut runner = |spec: &CommandSpec| {
            seen = Some(spec.clone());
            fake_outcome("ok", output)
        };
        let mut resolver = |_pid| found.clone();
        let root_set = roots(home.clone(), router.clone());
        let value = inventory_listener(&mut runner, &mut resolver, &root_set, port).map_or(
            Value::Null,
            |(pid, kind, path)| {
                Value::Array(vec![
                    Value::Integer(pid.lexeme()),
                    Value::string(kind),
                    Value::string(path),
                ])
            },
        );
        let answer = Value::object(vec![
            ("value", value),
            (
                "call",
                command_call(seen.as_ref().expect("listener call"), false),
            ),
        ]);
        assert_same(&case, &python, &wire_ok(answer));
    }

    let pid = i128::from(std::process::id());
    for pid in [pid, pid + (1_i128 << 32)] {
        let case = Value::object(vec![
            ("kind", Value::string("listener_executable")),
            ("pid", Value::integer(pid)),
        ]);
        let python = oracle.ask(&case);
        let rust = wire_ok(
            listener_executable(PyInt::from_i128(pid)).map_or(Value::Null, |path| {
                Value::string(path.to_str().expect("UTF-8 executable path").to_string())
            }),
        );
        assert_same(&case, &python, &rust);
    }

    let ps = concat!(
        "123 Sun Nov  1 08:30:00 2020 /usr/bin/python3 worker\n",
        "124 Tue Feb 29 12:34:56 2024 /bin/tool 'two words' \"three four\"\n",
        "125 Xxx Feb 30 25:99:99 2024 rollover\n",
        "126 Tue  Feb 29 12:34:56 2024 invalid-spacing\n",
        "127 Tue Feb 29 12:34:56 2024 \n",
        "١٢٨ Tue Feb ٢٩ ١٢:٣٤:٥٦ ٢٠٢٤ /bin/tool x\\ y\n",
        "\u{001f}129\u{001f}Tue Feb 29 12:34:56 2024\u{001f}/bin/tool\u{001f}\n",
        "130 Tue Feb 29 12:34:56 2024 /bin/tool \"a\\$b\"\n",
        "131 Tue Feb 29 12:34:56 2024 /bin/tool \"a\\`b\"\n"
    );
    let case = Value::object(vec![
        ("kind", Value::string("process_table")),
        (
            "pids",
            Value::Array(vec![
                Value::integer(124),
                Value::integer(-1),
                Value::integer(123),
                Value::integer(124),
                Value::integer(125),
                Value::integer(126),
                Value::integer(127),
                Value::integer(128),
                Value::integer(129),
                Value::integer(130),
                Value::integer(131),
            ]),
        ),
        ("outcome", Value::string("ok")),
        ("output", Value::string(ps.to_string())),
    ]);
    let python = oracle.ask(&case);
    let mut seen = None;
    let mut runner = |spec: &CommandSpec| {
        seen = Some(spec.clone());
        fake_outcome("ok", ps)
    };
    let table = process_table(
        &mut runner,
        &[124, -1, 123, 124, 125, 126, 127, 128, 129, 130, 131].map(PyInt::from_i128),
    )
    .expect("process table");
    let answer = Value::object(vec![
        ("value", process_value(table)),
        ("call", command_call(seen.as_ref().expect("ps call"), true)),
    ]);
    assert_same(&case, &python, &wire_ok(answer));

    let real = scratch.mkdir("real-root", 0o700);
    let link = scratch.path().join("root-link");
    symlink(&real, &link).expect("root symlink");
    let inner = scratch.mkdir("real-target/inner", 0o700);
    let inner_link = scratch.path().join("inner-link");
    symlink(&inner, &inner_link).expect("inner symlink");
    let missing_link = scratch.path().join("missing-link");
    symlink(scratch.path().join("absent/inner"), &missing_link).expect("missing symlink");
    for requested in [
        link.join("missing/../leaf"),
        inner_link.join("../leaf"),
        missing_link.join("../leaf"),
        PathBuf::from(format!(
            "{}\0bad",
            scratch.path().to_str().expect("UTF-8 scratch")
        )),
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("real_root")),
            (
                "root",
                Value::string(requested.to_str().expect("UTF-8 root").to_string()),
            ),
        ]);
        let python = oracle.ask(&case);
        let rust = wire_result(real_root(&requested).map(|resolved| {
            Value::string(resolved.to_str().expect("UTF-8 real root").to_string())
        }));
        assert_same(&case, &python, &rust);
    }

    let (_, merged) = scratch.script("command-merged", "printf a; printf b >&2; printf c");
    let (_, pipe_kind) = scratch.script(
        "command-pipe",
        "if [ -p /dev/fd/1 ]; then printf pipe; else printf other; fi",
    );
    let inherited_files: Vec<std::fs::File> = (0..512)
        .map(|_| std::fs::File::open("/dev/null").expect("open inherited fixture"))
        .collect();
    let inherited = inherited_files.last().expect("high inherited fixture");
    agiw_posix_sys::set_inheritable(inherited).expect("inheritable fixture");
    let inherited_fd = inherited.as_raw_fd();
    let (_, close_fds) = scratch.script(
        "command-close-fds",
        &format!("if [ -e /dev/fd/{inherited_fd} ]; then printf open; else printf closed; fi"),
    );
    let (_, session) = scratch.script(
        "command-session",
        "exec \"$0.python\" -I -c 'import os; p=os.getpid(); print(\"session\" if p==os.getpgid(0)==os.getsid(0) else \"shared\", end=\"\")'",
    );
    symlink(oracle_io::python(), session.with_extension("python")).expect("session interpreter");
    let (_, held) = scratch.with_descendant("command-held", "held", "printf ok; exit 0");
    let (_, zero) = scratch.script("command-zero", "printf ok");
    let (_, huge) = scratch.script("command-huge", "head -c 1048576 /dev/zero");
    for (executable, limit, timeout, merge_stderr, inherited_fd) in [
        (&merged, 64, 1.0, true, None),
        (&pipe_kind, 64, 1.0, false, None),
        (&close_fds, 64, 1.0, false, Some(inherited_fd)),
        (&session, 64, 1.0, false, None),
        (&zero, 64, 0.0, false, None),
        (&held, 64, 0.3, false, None),
        (&huge, 64, 1.0, false, None),
    ] {
        let arguments = vec![executable
            .to_str()
            .expect("UTF-8 command fixture")
            .to_string()];
        let case = Value::object(vec![
            ("kind", Value::string("bounded_command")),
            (
                "arguments",
                Value::Array(arguments.iter().cloned().map(Value::string).collect()),
            ),
            ("limit", Value::integer(limit)),
            ("timeout", Value::Float(timeout)),
            ("okCodes", Value::Array(vec![Value::integer(0)])),
            ("mergeStderr", Value::Bool(merge_stderr)),
            (
                "inheritedFd",
                inherited_fd.map_or(Value::Null, |fd| Value::integer(i128::from(fd))),
            ),
        ]);
        let python = oracle.ask(&case);
        if executable == &held {
            assert_descendant_gone(executable);
        }
        let request = CommandSpec {
            arguments,
            limit: limit as usize,
            timeout: Duration::from_secs_f64(timeout),
            cancel: None,
            ok_codes: vec![0],
            merge_stderr,
            return_on_exit: false,
            kill_process_group: true,
            env_remove: Vec::new(),
            env_set: Vec::new(),
        };
        let mut runner = oracle.runner();
        let rust = wire_result(bounded_command(&mut runner, &request).map(Value::string));
        assert_same(&case, &python, &rust);
        if executable == &held {
            assert_descendant_gone(executable);
        }
    }
}

#[test]
// telemetry.py: def _bounded_lms_json(arguments: list[str], limit: int, *, timeout: float = _LMS_COMMAND_TIMEOUT) -> Any
fn lms_cli_inventory_matches_python() {
    let mut scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let (ok_home, ok_executable) =
        scratch.script("lms-ok", "printf '{\"running\":true,\"port\":1235}'");
    let (invalid_home, invalid_executable) = scratch.script("lms-invalid", "printf 'not json'");
    let (large_home, large_executable) = scratch.script("lms-large", "printf 'xxxxxxxx'");
    let (exit_home, exit_executable) = scratch.script("lms-exit", "exit 3");
    let (timeout_home, timeout_executable) = scratch.script("lms-timeout", "exec sleep 5");
    let (timeout_child_home, timeout_child_executable) =
        scratch.with_descendant("lms-timeout-child", "held", "exec sleep 5");
    let (held_home, held_executable) = scratch.with_descendant(
        "lms-held",
        "held",
        "printf '{\"running\":true,\"port\":1235}'; exit 0",
    );
    let (delayed_home, delayed_executable) = scratch.script(
        "lms-delayed",
        "(printf '{\"running\":true,\"port\":1235}') & wait",
    );
    let (late_home, late_executable) = scratch.with_descendant("lms-late", "held", "exit 0");
    let (eof_home, eof_executable) = scratch.script("lms-eof", "exec 1>&-; exec sleep 5");
    let (zero_home, zero_executable) =
        scratch.script("lms-zero", "printf '{\"running\":true,\"port\":1235}'");
    let missing_home = scratch.mkdir("lms-missing", 0o700);
    for (home, executable, limit, timeout) in [
        (ok_home, Some(&ok_executable), 4096, 1.0),
        (invalid_home, Some(&invalid_executable), 4096, 1.0),
        (large_home, Some(&large_executable), 4, 1.0),
        (exit_home, Some(&exit_executable), 4096, 1.0),
        (timeout_home, Some(&timeout_executable), 4096, 0.05),
        (
            timeout_child_home,
            Some(&timeout_child_executable),
            4096,
            1.0,
        ),
        (held_home, Some(&held_executable), 4096, 1.0),
        (delayed_home, Some(&delayed_executable), 4096, 1.0),
        (late_home, Some(&late_executable), 4096, 1.0),
        (eof_home, Some(&eof_executable), 4096, 0.1),
        (zero_home, Some(&zero_executable), 4096, 0.0),
        (missing_home, None, 4096, 1.0),
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("bounded_lms_json")),
            (
                "executable",
                executable.as_ref().map_or(Value::Null, |path| {
                    Value::string(path.to_str().expect("UTF-8 lms").to_string())
                }),
            ),
            (
                "arguments",
                Value::Array(
                    ["server", "status", "--json"]
                        .into_iter()
                        .map(Value::string)
                        .collect(),
                ),
            ),
            ("limit", Value::integer(limit)),
            ("timeout", Value::Float(timeout)),
        ]);
        let check_descendant = || match executable {
            Some(path) if path == &timeout_child_executable => assert_descendant_gone(path),
            Some(path) if path == &held_executable || path == &late_executable => {
                scratch.release_lms(path);
            }
            _ => {}
        };
        let python = oracle.ask(&case);
        check_descendant();
        let root_set = roots(home, scratch.path().join("router"));
        let mut runner = oracle.runner();
        let rust = wire_lms_result(bounded_lms_json(
            &mut runner,
            &root_set,
            Some(OsStr::new("/nonexistent")),
            &[
                "server".to_string(),
                "status".to_string(),
                "--json".to_string(),
            ],
            limit as usize,
            Duration::from_secs_f64(timeout),
        ));
        assert_same(&case, &python, &rust);
        check_descendant();
    }

    let (path_home, path_executable) = scratch.script("path-bin", "exit 0");
    let path_directory = path_executable
        .parent()
        .expect("path lms parent")
        .to_path_buf();
    let fallback_home = scratch.mkdir("fallback-home", 0o700);
    let fallback_executable = fallback_home.join(".lmstudio/bin/lms");
    std::fs::create_dir_all(fallback_executable.parent().expect("fallback parent"))
        .expect("fallback parent");
    std::fs::write(&fallback_executable, "#!/bin/sh\nexit 0\n").expect("fallback lms");
    std::fs::set_permissions(&fallback_executable, std::fs::Permissions::from_mode(0o700))
        .expect("fallback executable");
    let denied_home = scratch.mkdir("denied-home", 0o700);
    let denied_executable = denied_home.join(".lmstudio/bin/lms");
    std::fs::create_dir_all(denied_executable.parent().expect("denied parent"))
        .expect("denied parent");
    std::fs::write(&denied_executable, "#!/bin/sh\nexit 0\n").expect("denied lms");
    std::fs::set_permissions(&denied_executable, std::fs::Permissions::from_mode(0o010))
        .expect("denied executable");
    for (home, path) in [
        (path_home, path_directory.as_os_str()),
        (fallback_home, OsStr::new("/nonexistent")),
        (denied_home, OsStr::new("/nonexistent")),
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("find_lms")),
            ("home", Value::string(home.to_str().expect("UTF-8 home"))),
            ("path", Value::string(path.to_str().expect("UTF-8 PATH"))),
            (
                "cwd",
                Value::string(scratch.path().to_str().expect("UTF-8 cwd")),
            ),
        ]);
        let python = oracle.ask(&case);
        let root_set = roots(home, scratch.path().join("router"));
        let rust = wire_ok(
            find_lms(&root_set, Some(path)).map_or(Value::Null, |found| {
                Value::string(found.to_str().expect("UTF-8 lms").to_string())
            }),
        );
        assert_same(&case, &python, &rust);
    }

    let case = Value::object(vec![("kind", Value::string("confstr_path"))]);
    let python = oracle.ask(&case);
    let rust = wire_ok(
        agiw_posix_sys::default_search_path().map_or(Value::Null, |path| {
            Value::string(path.to_str().expect("UTF-8 CS_PATH").to_string())
        }),
    );
    assert_same(&case, &python, &rust);

    let cwd_home = scratch.mkdir("cwd-home", 0o700);
    let cwd = scratch.mkdir("cwd-search", 0o700);
    scratch.write("cwd-search/lms", b"#!/bin/sh\nexit 0\n", 0o700);
    let search = format!("{}{}", "missing:".repeat(600), cwd.display());
    let case = Value::object(vec![
        ("kind", Value::string("find_lms")),
        (
            "home",
            Value::string(cwd_home.to_str().expect("UTF-8 home").to_string()),
        ),
        ("unsetPath", Value::Bool(true)),
        ("confstrPath", Value::string(&search)),
        (
            "cwd",
            Value::string(cwd.to_str().expect("UTF-8 cwd").to_string()),
        ),
    ]);
    let python = oracle.ask(&case);
    let mut root_set = roots(cwd_home.clone(), scratch.path().join("router"));
    root_set.current_dir = cwd.clone();
    root_set.default_search_path = search.into();
    let rust = wire_ok(find_lms(&root_set, None).map_or(Value::Null, |found| {
        Value::string(found.to_str().expect("UTF-8 lms").to_string())
    }));
    assert_same(&case, &python, &rust);
    for path in ["", ":"] {
        let case = Value::object(vec![
            ("kind", Value::string("find_lms")),
            (
                "home",
                Value::string(cwd_home.to_str().expect("UTF-8 home").to_string()),
            ),
            ("path", Value::string(path.to_string())),
            (
                "cwd",
                Value::string(cwd.to_str().expect("UTF-8 cwd").to_string()),
            ),
        ]);
        let python = oracle.ask(&case);
        let mut root_set = roots(cwd_home.clone(), scratch.path().join("router"));
        root_set.current_dir = cwd.clone();
        let rust = wire_ok(
            find_lms(&root_set, Some(OsStr::new(path))).map_or(Value::Null, |found| {
                Value::string(found.to_str().expect("UTF-8 lms").to_string())
            }),
        );
        assert_same(&case, &python, &rust);
    }

    let fifo_directory = scratch.mkdir("fifo-bin", 0o700);
    let fifo_path = fifo_directory.join("lms");
    let case = Value::object(vec![
        ("kind", Value::string("find_lms")),
        (
            "home",
            Value::string(cwd_home.to_str().expect("UTF-8 home").to_string()),
        ),
        (
            "path",
            Value::string(
                fifo_directory
                    .to_str()
                    .expect("UTF-8 FIFO directory")
                    .to_string(),
            ),
        ),
        (
            "fifo",
            Value::string(fifo_path.to_str().expect("UTF-8 FIFO").to_string()),
        ),
        (
            "cwd",
            Value::string(cwd.to_str().expect("UTF-8 cwd").to_string()),
        ),
    ]);
    let python = oracle.ask(&case);
    let mut root_set = roots(cwd_home, scratch.path().join("router"));
    root_set.current_dir = cwd;
    let rust = wire_ok(
        find_lms(&root_set, Some(fifo_directory.as_os_str())).map_or(Value::Null, |found| {
            Value::string(found.to_str().expect("UTF-8 lms").to_string())
        }),
    );
    assert_same(&case, &python, &rust);

    let (status_home, _) = scratch.script("lms-status", "exit 0");
    let case = value!(
        r#"{"kind":"lms_status","times":[1000.0,1001.0,1003.0,1062.0,1064.0],"outcomes":[{"value":{"running":true,"port":1235}},{"value":{"running":true,"port":1235}},{"error":"FILENOTFOUNDERROR"},{"value":{"running":true,"port":1240}}]}"#
    );
    let python = oracle.ask(&case);
    let mut outcomes = VecDeque::from([
        CommandOutcome::Exited {
            code: Some(0),
            stdout: br#"{"running":true,"port":1235}"#.to_vec(),
        },
        CommandOutcome::Exited {
            code: Some(0),
            stdout: br#"{"running":true,"port":1235}"#.to_vec(),
        },
        CommandOutcome::NotStarted(TelemetryError("FILENOTFOUNDERROR")),
        CommandOutcome::Exited {
            code: Some(0),
            stdout: br#"{"running":true,"port":1240}"#.to_vec(),
        },
    ]);
    let mut calls = 0;
    let mut runner = |spec: &CommandSpec| {
        if let Some(table) = running_lmstudio(spec) {
            return table;
        }
        calls += 1;
        outcomes.pop_front().expect("status outcome")
    };
    let mut times = VecDeque::from([1000.0, 1001.0, 1003.0, 1062.0, 1064.0]);
    let mut clock = || times.pop_front().expect("clock value");
    let mut cache = LmsStatusCache {
        next_check: f64::NEG_INFINITY,
        value: None,
    };
    let root_set = roots(status_home, scratch.path().join("router"));
    let mut values = Vec::new();
    for _ in 0..5 {
        values.push(
            lms_server_status(
                &mut runner,
                &mut clock,
                &root_set,
                Some(OsStr::new("/nonexistent")),
                &mut cache,
            )
            .unwrap_or(Value::Null),
        );
    }
    let answer = Value::object(vec![
        ("values", Value::Array(values)),
        ("calls", Value::integer(calls)),
        ("nextCheck", Value::Float(cache.next_check)),
    ]);
    assert_same(&case, &python, &wire_ok(answer));

    let (activity_home, _) = scratch.script("lms-activity", "exit 0");
    let activity_cases = [
        value!(
            r#"{"kind":"collect_lms_activity","outcome":"ok","payload":{"models":[{"identifier":"model-a","status":"idle"}]},"sampled":1000.0,"sources":[],"models":{}}"#
        ),
        value!(
            r#"{"kind":"collect_lms_activity","outcome":"TIMEOUTERROR","payload":{"models":[]},"sampled":1000.0,"sources":[],"models":{"old":{"id":"old","loaded":true,"state":"busy","source":"lmstudio-api"}}}"#
        ),
        value!(
            r#"{"kind":"collect_lms_activity","outcome":"ok","payload":{"models":[{"identifier":"dup"},{"identifier":"dup"}]},"sampled":1000.0,"sources":[],"models":{}}"#
        ),
        value!(
            r#"{"kind":"collect_lms_activity","outcome":"VALUEERROR","payload":{"models":[]},"sampled":1000.0,"sources":[],"models":{"old":{"id":"old","loaded":false,"state":"unknown","source":"lmstudio-api"}}}"#
        ),
    ];
    for case in activity_cases {
        let python = oracle.ask(&case);
        let outcome = match case.get("outcome") {
            Some(Value::String(value)) => value.as_str().expect("fixture value"),
            _ => panic!("activity outcome"),
        };
        let payload = case.get("payload").expect("activity payload");
        let raw = json::dumps(payload.get("models").expect("models"), json::DUMPS_COMPACT);
        let mut runner = |spec: &CommandSpec| {
            running_lmstudio(spec).unwrap_or_else(|| fake_outcome(outcome, &raw))
        };
        let mut sources = case.get("sources").expect("sources").clone();
        let mut models = case.get("models").expect("models").clone();
        let root_set = roots(activity_home.clone(), scratch.path().join("router"));
        let observations = collect_lms_activity(
            &mut runner,
            &root_set,
            Some(OsStr::new("/nonexistent")),
            1000.0,
            &mut sources,
            &mut models,
        );
        let answer = Value::object(vec![
            ("sources", sources),
            ("models", models),
            ("observations", observations),
        ]);
        assert_same(&case, &python, &wire_ok(answer));
    }
}

#[path = "telemetry_live_parity/files.rs"]
mod files;

#[path = "telemetry_live_parity/lms.rs"]
mod lms;

#[path = "telemetry_live_parity/parsing.rs"]
mod parsing;

// telemetry.py: def _bounded_lms_json(arguments, limit, *, timeout)
fn lms_cleanup_probe(oracle: &mut Oracle, (home, exe): &(PathBuf, PathBuf), python: bool) -> Value {
    let start = Instant::now();
    let timeout = Duration::from_secs(1);
    let args = ["server", "status", "--json"];
    let result = if python {
        oracle.ask(&Value::object(vec![
            ("kind", Value::string("bounded_lms_json")),
            (
                "executable",
                Value::string(exe.to_str().expect("fixture path")),
            ),
            ("arguments", Value::Array(args.map(Value::string).into())),
            ("limit", Value::integer(4096)),
            ("timeout", Value::Float(timeout.as_secs_f64())),
        ]))
    } else {
        wire_lms_result(bounded_lms_json(
            &mut oracle.runner(),
            &roots(home.clone(), home.join("router")),
            Some(OsStr::new("")),
            &args.map(str::to_owned),
            4096,
            timeout,
        ))
    };
    // The injected clock checks the exact budget. Beat the fixture's 5 s fallback.
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "LMS cleanup stalled"
    );
    let leader = exe.with_extension("leader.pid");
    let pid: i32 = std::fs::read_to_string(&leader)
        .expect("leader started")
        .trim()
        .parse()
        .expect("leader PID");
    std::fs::remove_file(leader).expect("clear leader marker");
    assert!(pid > 1);
    assert_eq!(
        agiw_posix_sys::kill(pid, 0)
            .expect_err("leader not reaped")
            .raw_os_error(),
        Some(3), // ESRCH
    );
    result
}

#[test]
// telemetry.py: def _bounded_lms_json(arguments, limit, *, timeout)
fn lms_stuck_leader_kills_group_matches_python() {
    let mut scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let stuck = scratch.with_descendant(
        "stuck",
        "held",
        r#"trap '' TERM; echo $$ > "$0.leader.pid"; exec /bin/sleep 5"#,
    );
    let python = lms_cleanup_probe(&mut oracle, &stuck, true);
    assert_descendant_gone(&stuck.1);
    let rust = lms_cleanup_probe(&mut oracle, &stuck, false);
    assert_eq!(rust, python);
    assert_descendant_gone(&stuck.1);
}

#[test]
// telemetry.py: def _bounded_lms_json(arguments, limit, *, timeout)
fn lms_exited_leaders_descendant_survives_next_timeout_matches_python() {
    let mut scratch = Scratch::new();
    let mut oracle = Oracle::new();
    // Even a failed CLI can leave a service holding its output pipe. A later
    // timeout after EOF must clean up only the new session.
    let exited = scratch.with_descendant("exited", "held", r#"echo $$ > "$0.leader.pid"; exit 7"#);
    let closed = scratch.with_descendant(
        "closed",
        "silent",
        r#"echo $$ > "$0.leader.pid"; exec 1>&-; exec /bin/sleep 5"#,
    );
    let mut run = |python| {
        let first = lms_cleanup_probe(&mut oracle, &exited, python);
        let second = lms_cleanup_probe(&mut oracle, &closed, python);
        scratch.release_lms(&exited.1);
        assert_descendant_gone(&closed.1);
        [first, second]
    };
    assert_eq!(run(true), run(false));
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn assert_descendant_gone(executable: &Path) {
    let (marker, lease) = descendant_lease(executable);
    wait_for_descendant(&lease).expect("descendant survived command timeout");
    std::fs::remove_file(marker).expect("discard descendant marker");
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn descendant_lease(executable: &Path) -> (PathBuf, std::fs::File) {
    let marker = executable.with_extension("child.pid");
    let lease = std::fs::File::open(&marker).expect("command spawned a descendant");
    let pid: i32 = std::io::read_to_string(&lease)
        .expect("read descendant marker")
        .parse()
        .expect("child PID");
    assert!(pid > 1);
    (marker, lease)
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn wait_for_descendant(lease: &std::fs::File) -> std::io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match lease.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::ErrorKind::TimedOut.into())
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
// telemetry.py: def _bounded_lms_json(arguments, limit, *, timeout)
fn stale_pid_file_never_signals_another_group() {
    use agiw_orchestrator_mcp::process::ChildGuard;
    use std::io::{Read, Write};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let scratch = Scratch::new();
    let mut other = ChildGuard(
        Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .env_clear()
            .env("HOME", scratch.path())
            .spawn()
            .expect("start separate fixture"),
    );
    let (_, executable) = scratch.script("stale", "exit 0");
    std::fs::write(
        executable.with_extension("child.pid"),
        other.0.id().to_string(),
    )
    .expect("stale pid file");
    drop(scratch);
    let input = other.0.stdin.as_mut().expect("other stdin");
    input
        .write_all(b"x")
        .expect("other process still accepts input");
    let output = other.0.stdout.as_mut().expect("other stdout");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !agiw_posix_sys::pipe_ready(output).expect("poll other process") {
        assert!(Instant::now() < deadline, "cleanup stopped another group");
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut reply = [0];
    output
        .read_exact(&mut reply)
        .expect("other process still running");
    assert_eq!(&reply, b"x");
    assert_eq!(other.0.try_wait().expect("check unrelated group"), None);
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn live_command(oracle: &mut Oracle, body: &str, ok_code: i32, cancel: &str, timeout: f64) {
    let arguments = vec!["/bin/sh".to_string(), "-c".to_string(), body.to_string()];
    let case = Value::object(vec![
        ("kind", Value::string("bounded_command")),
        (
            "arguments",
            Value::Array(arguments.iter().cloned().map(Value::string).collect()),
        ),
        ("limit", Value::integer(64)),
        ("timeout", Value::Float(timeout)),
        (
            "okCodes",
            Value::Array(vec![Value::integer(i128::from(ok_code))]),
        ),
        ("mergeStderr", Value::Bool(false)),
        ("remove", value!(r#"["HOME","LC_ALL"]"#)),
        ("set", value!(r#"{"LC_TIME":"C","TZ":"UTC0"}"#)),
        ("cancel", Value::string(cancel)),
    ]);
    let python = oracle.ask(&case);
    let flag = Arc::new(AtomicBool::new(cancel == "before"));
    let request = CommandSpec {
        arguments,
        cancel: (!cancel.is_empty()).then(|| flag.clone()),
        limit: 64,
        timeout: Duration::from_secs_f64(timeout),
        ok_codes: vec![ok_code],
        merge_stderr: false,
        return_on_exit: false,
        kill_process_group: true,
        env_remove: vec!["HOME".to_string(), "LC_ALL".to_string()],
        env_set: vec![("LC_TIME".into(), "C".into()), ("TZ".into(), "UTC0".into())],
    };
    let rust = std::thread::scope(|scope| {
        if cancel == "during" {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                flag.store(true, Ordering::Release);
            });
        }
        wire_result(bounded_command(&mut oracle.runner(), &request).map(Value::string))
    });
    assert_same(&case, &python, &rust);
}

#[test]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn command_inherits_the_same_fixture_home_and_tmpdir() {
    let mut oracle = Oracle::new();
    let arguments = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        r#"printf '%s|%s' "$HOME" "$TMPDIR""#.to_string(),
    ];
    let case = Value::object(vec![
        ("kind", Value::string("bounded_command")),
        (
            "arguments",
            Value::Array(arguments.iter().cloned().map(Value::string).collect()),
        ),
        ("limit", Value::integer(8192)),
        ("timeout", Value::Float(1.0)),
        ("okCodes", Value::Array(vec![Value::integer(0)])),
        ("mergeStderr", Value::Bool(false)),
    ]);
    let request = CommandSpec {
        arguments,
        limit: 8192,
        timeout: Duration::from_secs(1),
        cancel: None,
        ok_codes: vec![0],
        merge_stderr: false,
        return_on_exit: false,
        kill_process_group: true,
        env_remove: Vec::new(),
        env_set: Vec::new(),
    };
    let python = oracle.ask(&case);
    let rust = wire_result(bounded_command(&mut oracle.runner(), &request).map(Value::string));
    let home = agiw_orchestrator_mcp::python_str::fsdecode(oracle.home.path().as_os_str());
    assert_eq!(rust, wire_ok(Value::string(home.clone() + "|" + &home)));
    assert_same(&case, &python, &rust);
}

#[test]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn command_exit_environment_and_encoding_match_python() {
    let mut oracle = Oracle::new();
    for (script, code) in [
        ("printf '%s' \"$LC_TIME/$TZ/${HOME+x}/${LC_ALL+x}\"", 0),
        ("printf accepted; exit 7", 7),
        ("printf refused; exit 7", 0),
        ("kill -TERM $$", 0),
        ("printf '\\377'", 0),
        ("printf bad\0argument", 0),
    ] {
        live_command(&mut oracle, script, code, "", 1.0);
    }
    live_command(&mut oracle, "exec 1>&-; exec /bin/sleep 5", 0, "", 0.1);
}

#[test]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn command_signal_matches_python() {
    live_command(&mut Oracle::new(), "kill -TERM $$", -15, "", 1.0);
}

#[test]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn command_cancellation_matches_python() {
    let mut oracle = Oracle::new();
    live_command(&mut oracle, "printf never\0run", 0, "before", 5.0);
    for body in ["exec /bin/sleep 0.4", "exec 1>&-; exec /bin/sleep 0.4"] {
        live_command(&mut oracle, body, 0, "during", 5.0);
    }
}

#[test]
// telemetry.py: def _bounded_lms_json(arguments: list[str], limit: int, *, timeout: float = _LMS_COMMAND_TIMEOUT) -> Any
fn lms_integer_limits_match_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let big = format!("1{}", "0".repeat(4300));
    for raw in [
        "1".repeat(4300),
        format!("\"{big}\""),
        format!("[invalid,{big}]"),
        format!("[NaN,invalid,{big}]"),
        big.clone(),
        format!("{{\"x\":[-{big}]}}"),
        format!("[{big},invalid]"),
    ] {
        let (home, executable) = scratch.script("integer", &format!("printf '%s' '{raw}'"));
        let case = Value::object(vec![
            ("kind", Value::string("bounded_lms_json")),
            ("arguments", Value::Array(Vec::new())),
            (
                "executable",
                Value::string(executable.to_str().expect("UTF-8 path")),
            ),
            ("limit", Value::integer(8192)),
            ("timeout", Value::Float(1.0)),
        ]);
        let python = oracle.ask(&case);
        let rust = wire_lms_result(bounded_lms_json(
            &mut oracle.runner(),
            &roots(home, scratch.path().join("router")),
            Some(OsStr::new("")),
            &[],
            8192,
            Duration::from_secs(1),
        ));
        assert_same(&case, &python, &rust);
    }
}

#[test]
// telemetry.py: def _collect_lms_activity(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> list[dict[str, Any]]
fn live_lms_first_invalid_row_matches_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    for payload in [
        r#"[{"identifier":"test","status":"idle"}]"#,
        "invalid",
        "{}",
        r#"[2, {}]"#,
        r#"[{}, "not-an-object"]"#,
        r#"[{"identifier":"dup"},{"identifier":"dup"},123]"#,
        r#"[{"modelKey":"ok"},{"key":"ok"},null]"#,
    ] {
        let (home, _) = scratch.script(
            "activity",
            &format!("[ \"$*\" = 'ps --json' ] || exit 9; printf '%s' '{payload}'"),
        );
        let case = Value::object(vec![
            ("kind", Value::string("live_activity")),
            ("home", Value::string(home.to_str().expect("UTF-8"))),
        ]);
        let python = oracle.ask(&case);
        let mut sources = Value::Array(Vec::new());
        let mut models = Value::object(vec![]);
        let observations = collect_lms_activity(
            &mut oracle.runner(),
            &roots(home, scratch.path().join("router")),
            Some(OsStr::new("")),
            1000.0,
            &mut sources,
            &mut models,
        );
        let answer = Value::object(vec![
            ("sources", sources),
            ("models", models),
            ("observations", observations),
        ]);
        assert_same(&case, &python, &wire_ok(answer));
    }
}

#[test]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn failed_command_stops_silent_descendants() {
    let mut scratch = Scratch::new();
    let mut oracle = Oracle::new();
    for body in ["exit 7", "printf '\\377'"] {
        let (_, executable) = scratch.with_descendant("silent", "silent", body);
        let path = executable.to_str().expect("UTF-8");
        let case = Value::object(vec![
            ("kind", Value::string("bounded_command")),
            ("arguments", Value::Array(vec![Value::string(path)])),
            ("okCodes", Value::Array(vec![Value::integer(0)])),
            ("mergeStderr", Value::Bool(false)),
            ("limit", Value::integer(64)),
            ("timeout", Value::Float(1.0)),
        ]);
        let python = oracle.ask(&case);
        assert_descendant_gone(&executable);
        let request = CommandSpec {
            arguments: vec![path.to_string()],
            limit: 64,
            timeout: Duration::from_secs(1),
            cancel: None,
            ok_codes: vec![0],
            merge_stderr: false,
            return_on_exit: false,
            kill_process_group: true,
            env_remove: Vec::new(),
            env_set: Vec::new(),
        };
        let rust = wire_result(bounded_command(&mut oracle.runner(), &request).map(Value::string));
        assert_same(&case, &python, &rust);
        assert_descendant_gone(&executable);
    }
}

#[test]
// telemetry.py: def _bounded_lms_json(arguments: list[str], limit: int, *, timeout: float = _LMS_COMMAND_TIMEOUT) -> Any
fn lms_relative_launch_matches_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    scratch.script("relative", "printf '42'");
    scratch.write("bin/lms", b"#!/bin/sh\nprintf '43'\n", 0o700);
    for path in ["", "bin"] {
        let case = Value::object(vec![
            ("kind", Value::string("relative_lms")),
            ("home", Value::string("relative")),
            ("path", Value::string(path)),
            (
                "cwd",
                Value::string(scratch.path().to_str().expect("UTF-8")),
            ),
        ]);
        let python = oracle.ask(&case);
        let mut root_set = roots(PathBuf::from("relative"), scratch.path().to_path_buf());
        root_set.current_dir = scratch.path().to_path_buf();
        let rust = wire_lms_result(bounded_lms_json(
            &mut oracle.runner(),
            &root_set,
            Some(OsStr::new(path)),
            &[],
            64,
            Duration::from_secs(1),
        ));
        assert_same(&case, &python, &rust);
    }
}

#[test]
// telemetry.py: def _process_argv(command: str, pid: int) -> list[str]
fn process_table_keeps_spaced_router_script_whole() {
    let script = "/Users/Jane Doe/.codex/skills/local-llm-orchestrator/scripts/pipeline_router.py";
    let listing = format!("123 Sun Nov  1 08:30:00 2020 /usr/bin/python3 -I -B {script} work\n");
    let mut runner = |_: &CommandSpec| fake_outcome("ok", &listing);
    let table = agiw_orchestrator_mcp::telemetry_live::process_table_for(
        &mut runner,
        &[PyInt::from_i128(123)],
        script,
    )
    .expect("process table");
    let row = &table[&PyInt::from_i128(123)];
    assert_eq!(
        row.arguments,
        ["/usr/bin/python3", "-I", "-B", script, "work"]
    );
}

#[test]
// telemetry.py: def _runs_as(pid: int, path: str) -> bool
fn process_table_never_merges_two_words_into_the_interpreter() {
    let script = "/Users/Jane Doe/.codex/skills/local-llm-orchestrator/scripts/pipeline_router.py";
    for prefix in [
        "/Users/Jane Doe/not-router /usr/bin/python3",
        "/Users/Jane Doe/bin/env python3",
    ] {
        let listing = format!("123 Sun Nov  1 08:30:00 2020 {prefix} -I -B {script} work\n");
        let mut runner = |_: &CommandSpec| fake_outcome("ok", &listing);
        let table = agiw_orchestrator_mcp::telemetry_live::process_table_for(
            &mut runner,
            &[PyInt::from_i128(123)],
            script,
        )
        .expect("process table");
        let row = &table[&PyInt::from_i128(123)];
        assert!(row.arguments.len() > 5, "{:?}", row.arguments);
    }
}
