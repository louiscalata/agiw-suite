use crate::json::{self, Parsed, PyStr, Value};
use crate::posix_path;
use crate::python_str::{
    fsdecode, fsencode, fsencode_with_message, universal_newlines, utf8_decode,
};
use crate::telemetry_records::integer;
use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

pub const DEFAULT_FORWARDS: &[Value] = &[];
const OVERRIDES: [(&str, &str); 3] = [
    ("AGIW_PC_SSH_USER", "user"),
    ("AGIW_PC_SSH_HOST", "host"),
    ("AGIW_PC_SSH_IDENTITY", "identityFile"),
];
const CONFIG: &str = "AGIW_PC_SSH_CONFIG";
type Outcome<T> = Result<T, (&'static str, String)>;

// pc_tunnel.py: def _port(value)
pub fn port(value: &Value) -> bool {
    integer(Some(value), 1, 65535).is_some()
}

// pc_tunnel.py: def _identity(value)
pub fn identity(value: &Value) -> Result<Option<&json::PyStr>, &'static str> {
    match value {
        Value::Null => Ok(None),
        Value::String(path) if path.is_empty() => Ok(None),
        Value::String(path)
            if path.starts_with("/")
                && !path.codepoints().any(|c| matches!(c, 10 | 0))
                && json::text::codepoints(path).count() <= 400 =>
        {
            Ok(Some(path))
        }
        _ => Err("VALUEERROR"),
    }
}

// pc_tunnel.py: def _forwards(value)
fn name(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

// pc_tunnel.py: def _forwards(value)
pub fn forwards(value: &Value) -> Result<Value, &'static str> {
    let Value::Array(items) = value else {
        return Err("VALUEERROR");
    };
    if !(1..=8).contains(&items.len()) {
        return Err("VALUEERROR");
    }
    let mut rows: Vec<Value> = Vec::with_capacity(items.len());
    for item in items {
        let Some(label) = item.get("name").and_then(Value::as_str) else {
            return Err("VALUEERROR");
        };
        let local = item.get("localPort").ok_or("VALUEERROR")?;
        let remote = item.get("remotePort").ok_or("VALUEERROR")?;
        if !name(label) || !port(local) || !port(remote) {
            return Err("VALUEERROR");
        }
        if rows
            .iter()
            .any(|row| row.get("localPort") == Some(local) || row.get("name") == item.get("name"))
        {
            return Err("VALUEERROR");
        }
        let lane = match item.get("id") {
            None | Some(Value::Null) => format!("pc:{label}"),
            Some(Value::String(id)) if id.as_str().is_some_and(|s| name(&s.replace(':', ""))) => {
                id.as_str().expect("lane").to_owned()
            }
            _ => return Err("VALUEERROR"),
        };
        rows.push(Value::object(vec![
            ("name", Value::string(label)),
            ("localPort", local.clone()),
            ("remotePort", remote.clone()),
            ("id", Value::string(lane)),
        ]));
    }
    Ok(Value::Array(rows))
}

// pc_tunnel.py: def _blank()
pub fn blank() -> Value {
    Value::object(vec![
        ("user", Value::Null),
        ("host", Value::Null),
        ("identityFile", Value::Null),
        ("forwards", Value::Array(DEFAULT_FORWARDS.to_vec())),
    ])
}

// pc_tunnel.py: def _apply(config, parsed)
fn field(key: &'static str, value: &Value) -> Result<Value, &'static str> {
    match (key, value) {
        ("user", Value::String(user))
            if !user.starts_with("-") && user.as_str().is_some_and(name) =>
        {
            Ok(value.clone())
        }
        ("host", Value::String(host))
            if (1..=253).contains(&host.len())
                && host.as_str().is_some_and(|host| {
                    host.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                }) =>
        {
            Ok(value.clone())
        }
        ("identityFile", _) => identity(value).map(|path| path.map_or(Value::Null, Value::string)),
        ("forwards", _) => forwards(value),
        _ => Err("VALUEERROR"),
    }
}

// pc_tunnel.py: def _apply(config, parsed)
pub fn apply(config: &mut Value, parsed: &Value) -> Result<(), &'static str> {
    const FIELDS: [&str; 4] = ["user", "host", "identityFile", "forwards"];
    let Value::Object(pairs) = parsed else {
        return Err("VALUEERROR");
    };
    if pairs
        .iter()
        .any(|(key, _)| !key.as_str().is_some_and(|s| FIELDS.contains(&s)))
    {
        return Err("VALUEERROR");
    }
    for key in FIELDS {
        if let Some(value) = parsed.get(key) {
            config.set(key, field(key, value)?);
        }
    }
    Ok(())
}

// pc_tunnel.py: def _config_file(path, env, use_home)
pub fn config_file(
    path: Option<&str>,
    env: &Value,
    use_home: bool,
    home_file: impl FnOnce() -> Option<String>,
) -> Option<PyStr> {
    select_file(
        path,
        env,
        use_home,
        || home_file().map(PyStr::from),
        |s| Ok(s.clone()),
    )
    .ok()
    .flatten()
}

// pc_tunnel.py: def _config_file(path, env, use_home)
fn select_file<P>(
    path: Option<&str>,
    env: &Value,
    use_home: bool,
    home_file: impl FnOnce() -> Option<P>,
    convert: impl FnOnce(&PyStr) -> Result<P, &'static str>,
) -> Result<Option<P>, &'static str> {
    if let Some(path) = path {
        return convert(&PyStr::from(path)).map(Some);
    }
    match env.get(CONFIG).filter(|v| v.truthy()) {
        Some(Value::String(path)) => convert(path).map(Some),
        Some(_) => Err("TYPEERROR"),
        None if use_home => Ok(home_file()),
        None => Ok(None),
    }
}

// pc_tunnel.py: def _config_file(path, env, use_home)
fn system_file() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(CONFIG).filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let mut path = PathBuf::from(
        std::env::var_os("HOME")
            .or_else(|| agiw_posix_sys::passwd_home(None))
            .expect("home directory"),
    );
    if path.as_os_str().is_empty() {
        path.push("/");
    }
    path.push(".config/agiw/pc-tunnel.json");
    path.is_file().then_some(path)
}

// pc_tunnel.py: def load_config(path=None, environ=None)
fn invalid(mut config: Value) -> Value {
    config.set("error", Value::string("config_invalid"));
    config
}

// pc_tunnel.py: def load_config(path=None, environ=None)
fn apply_file(config: &mut Value, bytes: &[u8]) -> Result<(), &'static str> {
    let raw = universal_newlines(&utf8_decode(bytes).map_err(|_| "UNICODEDECODEERROR")?);
    if raw.chars().count() > 8192 {
        return Err("VALUEERROR");
    }
    let Parsed::Value(parsed) = json::loads(&raw, json::LOADS) else {
        return Err("JSONDECODEERROR");
    };
    apply(config, &parsed)
}

// pc_tunnel.py: def load_config(path=None, environ=None)
pub fn config_from_bytes(raw: Option<&[u8]>, env: &Value) -> Value {
    let mut config = blank();
    if raw.is_some_and(|bytes| apply_file(&mut config, bytes).is_err()) {
        return invalid(config);
    }
    for (var, key) in OVERRIDES {
        if let Some(value) = env.get(var).filter(|v| v.truthy()) {
            config.set(key, value.clone());
        }
    }
    for key in ["user", "host", "identityFile", "forwards"] {
        let value = config.get(key).expect("blank field");
        if matches!(value, Value::Null) || (key == "forwards" && !value.truthy()) {
            continue;
        }
        match field(key, value) {
            Ok(valid) => config.set(key, valid),
            Err(_) => return invalid(config),
        }
    }
    config
}

// pc_tunnel.py: def load_config(path=None, environ=None)
pub fn load_config(path: Option<&str>, environ: Option<&Value>) -> Value {
    let mut system = Value::Object(Vec::new());
    let mut reject_identity = false;
    if environ.is_none() {
        for (var, key) in OVERRIDES {
            if let Some(bytes) = std::env::var_os(var) {
                if key == "identityFile"
                    && bytes.to_str().is_none()
                    && Path::new(&bytes).is_absolute()
                {
                    reject_identity = true;
                }
                system.set(var, Value::String(fsdecode(&bytes)));
            }
        }
    }
    let env = environ.unwrap_or(&system);
    let Ok(file) = select_file(path, env, environ.is_none(), system_file, |s| {
        fsencode(s).map(PathBuf::from)
    }) else {
        return invalid(blank());
    };
    let config = if let Some(path) = file.filter(|path| !path.as_os_str().is_empty()) {
        let path = match path.to_str() {
            Some(text) => PathBuf::from(posix_path::pure(text)),
            None => path.components().collect(),
        };
        let Ok(bytes) = std::fs::read(path) else {
            return invalid(blank());
        };
        config_from_bytes(Some(&bytes), env)
    } else {
        config_from_bytes(None, env)
    };
    if reject_identity {
        invalid(config)
    } else {
        config
    }
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
fn refusal(config: &Value) -> Option<(&'static str, &'static str)> {
    let present = |key| config.get(key).is_some_and(Value::truthy);
    if present("error")
        || matches!(config.get("user"), Some(Value::String(user)) if user.starts_with("-"))
    {
        Some(("config_invalid", "PC tunnel config is invalid."))
    } else if !present("user") || !present("host") {
        Some((
            "host_unconfigured",
            "PC SSH user and host are not configured.",
        ))
    } else if !present("forwards") {
        Some(("forwards_unconfigured", "No PC forwards are configured."))
    } else {
        None
    }
}

// pc_tunnel.py: def runnable(config)
pub fn runnable(config: &Value) -> bool {
    refusal(config).is_none() && config.get("identityFile").is_some_and(Value::truthy)
}

// pc_tunnel.py: def targets(config, accepts)
fn rows(value: &Value) -> &[Value] {
    match value.get("forwards") {
        Some(Value::Array(items)) => items,
        _ => panic!("expected a forward list"),
    }
}

// pc_tunnel.py: def ssh_command(config)
fn text(item: &Value, key: &str) -> PyStr {
    match item.get(key) {
        Some(Value::Integer(s)) => s.into(),
        Some(Value::String(s)) => s.clone(),
        _ => panic!("expected validated {key}"),
    }
}

// pc_tunnel.py: def ssh_command(config)
pub fn ssh_command(config: &Value) -> Result<Vec<PyStr>, &'static str> {
    if !runnable(config) {
        return Err("VALUEERROR");
    }
    let mut argv: Vec<PyStr> = [
        "ssh",
        "-N",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=2",
        "-o",
        "IdentitiesOnly=yes",
        "-i",
    ]
    .into_iter()
    .map(PyStr::from)
    .collect();
    argv.push(
        config
            .get("identityFile")
            .and_then(Value::as_pystr)
            .expect("identity")
            .clone(),
    );
    for row in rows(config) {
        let local = text(row, "localPort");
        let remote = text(row, "remotePort");
        argv.extend([
            "-L".into(),
            PyStr::from("127.0.0.1:") + &local + ":127.0.0.1:" + &remote,
        ]);
    }
    argv.push(text(config, "user") + "@" + &text(config, "host"));
    Ok(argv)
}

// pc_tunnel.py: def port_accepts(port, timeout=0.2)
pub fn port_accepts(port: u16, timeout: Duration) -> io::Result<bool> {
    connection_result(
        TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout).map(drop),
    )
}

// pc_tunnel.py: def port_accepts(port, timeout=0.2)
fn connection_result(result: io::Result<()>) -> io::Result<bool> {
    const ENFILE: i32 = 23;
    const EMFILE: i32 = 24;
    match result {
        Err(e) if matches!(e.raw_os_error(), Some(ENFILE | EMFILE)) => Err(e),
        other => Ok(other.is_ok()),
    }
}

// pc_tunnel.py: def describe(config, accepts)
pub fn describe(config: &Value, mut accepts: impl FnMut(u16) -> bool) -> Value {
    let Ok(status) = try_describe(config, |port| {
        Ok::<_, std::convert::Infallible>(accepts(port))
    });
    status
}

// pc_tunnel.py: def describe(config, accepts)
fn try_describe<E>(
    config: &Value,
    mut accepts: impl FnMut(u16) -> Result<bool, E>,
) -> Result<Value, E> {
    if let Some((reason, detail)) = refusal(config) {
        return Ok(Value::object(vec![
            ("state", Value::string("down")),
            ("reason", Value::string(reason)),
            ("detail", Value::string(detail)),
            ("forwards", Value::Array(Vec::new())),
        ]));
    }
    let mut reports = Vec::new();
    let mut closed = Vec::new();
    for row in rows(config) {
        let local = integer(row.get("localPort"), 1, 65535).expect("validated local port") as u16;
        let opened = accepts(local)?;
        let mut report = Value::Object(Vec::new());
        for key in ["name", "id", "localPort", "remotePort"] {
            report.set(key, row.get(key).expect("forward field").clone());
        }
        report.set("open", Value::Bool(opened));
        reports.push(report);
        if !opened {
            closed.push(local.to_string());
        }
    }
    let scope = "This is listener state on this Mac, not SSH or PC reachability.";
    let (state, reason, detail) = if closed.is_empty() {
        (
            "up",
            "forwarded",
            format!("Local forward listeners on 127.0.0.1 are accepting connections. {scope}"),
        )
    } else {
        let identity = if config.get("identityFile").is_some_and(Value::truthy) {
            ""
        } else {
            " An identity file is not configured."
        };
        let ports = closed.join(", ");
        (
            "down",
            "tunnel_down",
            format!(
                "Local forward listeners not accepting on 127.0.0.1: {ports}. {scope}{identity}"
            ),
        )
    };
    Ok(Value::object(vec![
        ("state", Value::string(state)),
        ("reason", Value::string(reason)),
        ("detail", Value::string(detail)),
        ("host", config.get("host").expect("host").clone()),
        ("user", config.get("user").expect("user").clone()),
        ("forwards", Value::Array(reports)),
    ]))
}

// pc_tunnel.py: def targets(config, accepts)
pub fn targets(config: &Value, accepts: impl FnMut(u16) -> bool) -> (Value, Value) {
    projected_targets(config, describe(config, accepts))
}

// pc_tunnel.py: def targets(config, accepts)
pub fn try_targets(
    config: &Value,
    accepts: impl FnMut(u16) -> io::Result<bool>,
) -> io::Result<(Value, Value)> {
    Ok(projected_targets(config, try_describe(config, accepts)?))
}

// pc_tunnel.py: def targets(config, accepts)
fn projected_targets(config: &Value, status: Value) -> (Value, Value) {
    let source = if config.get("forwards").is_some_and(Value::truthy)
        && !config.get("error").is_some_and(Value::truthy)
    {
        rows(config)
    } else {
        DEFAULT_FORWARDS
    };
    let opened: HashMap<_, _> = rows(&status)
        .iter()
        .map(|row| {
            (
                text(row, "name"),
                row.get("open") == Some(&Value::Bool(true)),
            )
        })
        .collect();
    let targets = source
        .iter()
        .map(|row| {
            let base = if opened.get(&text(row, "name")) == Some(&true) {
                Value::string(PyStr::from("http://127.0.0.1:") + &text(row, "localPort"))
            } else {
                Value::Null
            };
            Value::object(vec![
                ("id", row.get("id").expect("forward id").clone()),
                ("name", row.get("name").expect("forward name").clone()),
                (
                    "service",
                    Value::string(PyStr::from("127.0.0.1:") + &text(row, "remotePort")),
                ),
                ("base", base),
            ])
        })
        .collect();
    (status, Value::Array(targets))
}

#[derive(Default)]
pub struct Stop {
    stopped: Mutex<bool>,
    wake: Condvar,
}

impl Stop {
    // pc_tunnel.py: def _stop(_signum, _frame)
    pub fn stop(&self) {
        *self.stopped.lock().expect("stop event") = true;
        self.wake.notify_all();
    }

    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    pub fn wait(&self, timeout: Duration) -> bool {
        let stopped = self.stopped.lock().expect("stop event");
        if timeout.is_zero() || *stopped {
            return *stopped;
        }
        let (result, _) = self
            .wake
            .wait_timeout_while(stopped, timeout, |set| !*set)
            .expect("wait for stop");
        *result
    }
}

pub trait ForwardProcess {
    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn running(&mut self) -> bool;
    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn terminate(&mut self);
    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn wait_for_exit(&mut self, timeout: Duration) -> bool;
    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn force_kill(&mut self);
}

impl ForwardProcess for Child {
    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn running(&mut self) -> bool {
        self.try_wait().expect("poll ssh").is_none()
    }

    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn terminate(&mut self) {
        let pid = i32::try_from(self.id()).expect("ssh pid");
        if let Err(error) = agiw_posix_sys::kill(pid, agiw_posix_sys::SIGTERM) {
            assert!(!self.running(), "terminate ssh: {error}");
        }
    }

    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn wait_for_exit(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.running() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
        true
    }

    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn force_kill(&mut self) {
        self.kill().expect("kill unresponsive ssh");
        self.wait().expect("reap ssh");
    }
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
pub fn supervise_with<P: ForwardProcess>(
    config: &Value,
    wait: impl FnMut(Option<Duration>) -> bool,
    mut spawn: impl FnMut(&[PyStr]) -> P,
    pause: Duration,
) -> Value {
    let Ok(value) = supervise_loop(
        config,
        wait,
        |argv| Ok::<_, std::convert::Infallible>(spawn(argv)),
        pause,
    );
    value
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
fn supervise_loop<P: ForwardProcess, E>(
    config: &Value,
    mut wait: impl FnMut(Option<Duration>) -> bool,
    mut spawn: impl FnMut(&[PyStr]) -> Result<P, E>,
    pause: Duration,
) -> Result<Value, E> {
    let result = |state, reason| {
        Value::object(vec![
            ("state", Value::string(state)),
            ("reason", Value::string(reason)),
        ])
    };
    if let Some((reason, _)) = refusal(config) {
        return Ok(result("down", reason));
    }
    if !config.get("identityFile").is_some_and(Value::truthy) {
        return Ok(result("down", "identity_missing"));
    }
    let argv = ssh_command(config).expect("runnable");
    let mut delay = pause;
    while !wait(None) {
        let mut proc = spawn(&argv)?;
        let started = Instant::now();
        while !wait(None) && proc.running() {
            wait(Some(Duration::from_millis(500)));
        }
        if wait(None) {
            if proc.running() {
                proc.terminate();
                if !proc.wait_for_exit(Duration::from_secs(2)) {
                    proc.force_kill();
                }
            }
            break;
        }
        if started.elapsed() >= Duration::from_secs(60) {
            delay = pause;
        }
        wait(Some(delay));
        delay = delay.saturating_mul(2).min(Duration::from_secs(60));
    }
    Ok(result("stopped", "supervisor_stopped"))
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
pub fn supervise_os_with<P: ForwardProcess>(
    config: &Value,
    stop: &Stop,
    mut spawn: impl FnMut(&[OsString]) -> P,
) -> Outcome<Value> {
    try_supervise(config, stop, |argv| Ok(spawn(argv)))
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
pub fn try_supervise<P: ForwardProcess>(
    config: &Value,
    stop: &Stop,
    mut spawn: impl FnMut(&[OsString]) -> std::io::Result<P>,
) -> Outcome<Value> {
    supervise_loop(
        config,
        |duration| stop.wait(duration.unwrap_or_default()),
        |argv| {
            let args = argv
                .iter()
                .map(fsencode_with_message)
                .collect::<Result<Vec<_>, _>>()?;
            spawn(&args).map_err(|error| crate::pc_tunnel_spawn::exception(&args[0], &error))
        },
        Duration::from_secs(2),
    )
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
pub fn supervise(config: &Value, stop: &Stop) -> Outcome<Value> {
    try_supervise(config, stop, |argv| {
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        let paths = crate::process::executable_list(&command, true);
        agiw_posix_sys::subprocess::spawn(command, &paths, true)
    })
}

// pc_tunnel.py: def main(argv=None)
pub fn main_output(config: &Value, accepts: impl FnMut(u16) -> bool) -> Option<String> {
    (!runnable(config)).then(|| json::dumps(&describe(config, accepts), json::DUMPS_DEFAULT_SORTED))
}

// pc_tunnel.py: def main(argv=None)
pub fn main(stop: &Stop) -> Outcome<(i32, Option<String>)> {
    let config = load_config(None, None);
    if !runnable(&config) {
        let status = try_describe(&config, |port| {
            port_accepts(port, Duration::from_millis(200))
        })
        .map_err(|error| {
            (
                "OSError",
                crate::mem_guard_common::io_error_parts(&error, None).1,
            )
        })?;
        return Ok((1, Some(json::dumps(&status, json::DUMPS_DEFAULT_SORTED))));
    }
    supervise(&config, stop)?;
    Ok((0, None))
}

#[cfg(test)]
#[test]
// pc_tunnel.py: def targets(config, accepts)
fn socket_allocation_failure_stops_probes() {
    use std::io::Write;
    let raw = r#"{"user":"demo","host":"demo.invalid","forwards":[{"name":"a","localPort":50101,"remotePort":50001},{"name":"b","localPort":50102,"remotePort":50002}]}"#;
    let config = config_from_bytes(Some(raw.as_bytes()), &Value::Null);
    let mut python = Command::new("python3")
        .args([
            "-IB",
            "-c",
            include_str!("../tests/pc_tunnel_socket.pyfragment"),
        ])
        .arg(crate::checkout::fixture::root())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    python
        .stdin
        .take()
        .unwrap()
        .write_all(json::dumps(&config, json::DUMPS_COMPACT).as_bytes())
        .unwrap();
    let output = python.wait_with_output().unwrap();
    assert!(output.status.success());
    let mut actual = String::new();
    for error in [
        Some(24),
        Some(23),
        Some(if cfg!(target_os = "macos") { 61 } else { 111 }),
        None,
    ] {
        let mut calls = 0;
        let result = try_targets(&config, |_| {
            calls += 1;
            connection_result(
                error.map_or(Ok(()), |code| Err(std::io::Error::from_raw_os_error(code))),
            )
        });
        let status = match result {
            Err(e) => e.raw_os_error().unwrap().to_string(),
            Ok((doc, _)) => doc.get("reason").unwrap().as_str().unwrap().to_string(),
        };
        actual.push_str(&format!("{status} {calls}\n"));
    }
    assert_eq!(actual, String::from_utf8(output.stdout).unwrap());
}
