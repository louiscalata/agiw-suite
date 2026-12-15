use crate::json::{self, Parsed, Value};
use crate::posix_path;
use crate::process::{self, Outcome};
use crate::python_str::{universal_newlines, utf8_decode};
use crate::telemetry_records::integer;
use std::collections::HashMap;
use std::net::{Ipv4Addr, TcpStream};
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

// pc_tunnel.py: def _port(value)
pub fn port(value: &Value) -> bool {
    integer(Some(value), 1, 65535).is_some()
}

// pc_tunnel.py: def _identity(value)
pub fn identity(value: &Value) -> Result<Option<&str>, &'static str> {
    match value {
        Value::Null => Ok(None),
        Value::String(path) if path.is_empty() => Ok(None),
        Value::String(path)
            if path.starts_with('/')
                && !path.contains(['\n', '\0'])
                && path.chars().count() <= 400 =>
        {
            Ok(Some(path))
        }
        _ => Err("identity"),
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
        return Err("forwards");
    };
    if !(1..=8).contains(&items.len()) {
        return Err("forwards");
    }
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let Some(Value::String(label)) = item.get("name") else {
            return Err("forwards");
        };
        let local = item.get("localPort").ok_or("forwards")?;
        let remote = item.get("remotePort").ok_or("forwards")?;
        if !name(label) || !port(local) || !port(remote) {
            return Err("forwards");
        }
        let lane = match item.get("id") {
            None | Some(Value::Null) => format!("pc:{label}"),
            Some(Value::String(id)) if name(&id.replace(':', "")) => id.clone(),
            _ => return Err("forwards"),
        };
        rows.push(Value::object(vec![
            ("name", Value::string(label)),
            ("localPort", local.clone()),
            ("remotePort", remote.clone()),
            ("id", Value::String(lane)),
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
        ("user", Value::String(user)) if name(user) => Ok(value.clone()),
        ("host", Value::String(host))
            if (1..=253).contains(&host.len())
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')) =>
        {
            Ok(value.clone())
        }
        ("identityFile", _) => identity(value).map(|path| path.map_or(Value::Null, Value::string)),
        ("forwards", _) => forwards(value),
        _ => Err(key),
    }
}

// pc_tunnel.py: def _apply(config, parsed)
pub fn apply(config: &mut Value, parsed: &Value) -> Result<(), &'static str> {
    const FIELDS: [&str; 4] = ["user", "host", "identityFile", "forwards"];
    let Value::Object(pairs) = parsed else {
        return Err("config");
    };
    if pairs.iter().any(|(key, _)| !FIELDS.contains(&key.as_str())) {
        return Err("config");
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
) -> Option<String> {
    if let Some(path) = path {
        return Some(path.to_string());
    }
    if let Some(Value::String(path)) = env.get(CONFIG).filter(|v| v.truthy()) {
        return Some(path.clone());
    }
    if use_home {
        home_file()
    } else {
        None
    }
}

// pc_tunnel.py: def _config_file(path, env, use_home)
fn home_file() -> Option<String> {
    let home = std::env::var("HOME").expect("HOME is set");
    let path = posix_path::join(&home, ".config/agiw/pc-tunnel.json");
    path.is_file()
        .then(|| path.to_str().expect("UTF-8 home").to_string())
}

// pc_tunnel.py: def load_config(path=None, environ=None)
fn apply_file(config: &mut Value, bytes: &[u8]) -> Result<(), &'static str> {
    let raw = universal_newlines(&utf8_decode(bytes).map_err(|_| "config")?);
    if raw.chars().count() > 8192 {
        return Err("config");
    }
    let Parsed::Value(parsed) = json::loads(&raw, json::LOADS) else {
        return Err("config");
    };
    apply(config, &parsed)
}

// pc_tunnel.py: def load_config(path=None, environ=None)
pub fn config_from_bytes(raw: Option<&[u8]>, env: &Value) -> Value {
    let mut config = blank();
    if raw.is_some_and(|bytes| apply_file(&mut config, bytes).is_err()) {
        config.set("error", Value::string("config_invalid"));
        return config;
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
            Err(_) => {
                config.set("error", Value::string("config_invalid"));
                break;
            }
        }
    }
    config
}

// pc_tunnel.py: def load_config(path=None, environ=None)
pub fn load_config(path: Option<&str>, environ: Option<&Value>) -> Value {
    let mut system = Value::Object(Vec::new());
    if environ.is_none() {
        for var in OVERRIDES.iter().map(|&(var, _)| var).chain([CONFIG]) {
            match std::env::var(var) {
                Ok(value) => system.set(var, Value::String(value)),
                Err(std::env::VarError::NotPresent) => (),
                Err(std::env::VarError::NotUnicode(_)) => panic!("non-UTF-8 environment value"),
            }
        }
    }
    let env = environ.unwrap_or(&system);
    let file = config_file(path, env, environ.is_none(), home_file);
    let Some(path) = file.filter(|s| !s.is_empty()) else {
        return config_from_bytes(None, env);
    };
    match std::fs::read(posix_path::pure(&path)) {
        Ok(bytes) => config_from_bytes(Some(&bytes), env),
        Err(_) => {
            let mut config = blank();
            config.set("error", Value::string("config_invalid"));
            config
        }
    }
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
fn refusal(config: &Value) -> Option<(&'static str, &'static str)> {
    let present = |key| config.get(key).is_some_and(Value::truthy);
    if present("error") {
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
fn text<'a>(item: &'a Value, key: &str) -> &'a str {
    match item.get(key) {
        Some(Value::String(s) | Value::Integer(s)) => s,
        _ => panic!("expected validated {key}"),
    }
}

// pc_tunnel.py: def ssh_command(config)
pub fn ssh_command(config: &Value) -> Result<Vec<String>, &'static str> {
    if !runnable(config) {
        return Err("tunnel config is not runnable");
    }
    let mut argv: Vec<String> = [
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
        text(config, "identityFile"),
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for row in rows(config) {
        let local = text(row, "localPort");
        let remote = text(row, "remotePort");
        argv.extend([
            "-L".to_string(),
            format!("127.0.0.1:{local}:127.0.0.1:{remote}"),
        ]);
    }
    argv.push(format!("{}@{}", text(config, "user"), text(config, "host")));
    Ok(argv)
}

// pc_tunnel.py: def port_accepts(port, timeout=0.2)
pub fn port_accepts(port: u16, timeout: Duration) -> bool {
    TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout).is_ok()
}

// pc_tunnel.py: def describe(config, accepts)
pub fn describe(config: &Value, mut accepts: impl FnMut(u16) -> bool) -> Value {
    if let Some((reason, detail)) = refusal(config) {
        return Value::object(vec![
            ("state", Value::string("down")),
            ("reason", Value::string(reason)),
            ("detail", Value::string(detail)),
            ("forwards", Value::Array(Vec::new())),
        ]);
    }
    let mut reports = Vec::new();
    let mut closed = Vec::new();
    for row in rows(config) {
        let local = text(row, "localPort");
        let opened = accepts(local.parse().expect("local port"));
        let mut report = Value::Object(Vec::new());
        for key in ["name", "id", "localPort", "remotePort"] {
            report.set(key, row.get(key).expect("forward field").clone());
        }
        report.set("open", Value::Bool(opened));
        reports.push(report);
        if !opened {
            closed.push(local);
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
    Value::object(vec![
        ("state", Value::string(state)),
        ("reason", Value::string(reason)),
        ("detail", Value::String(detail)),
        ("host", config.get("host").expect("host").clone()),
        ("user", config.get("user").expect("user").clone()),
        ("forwards", Value::Array(reports)),
    ])
}

// pc_tunnel.py: def targets(config, accepts)
pub fn targets(config: &Value, accepts: impl FnMut(u16) -> bool) -> (Value, Value) {
    let status = describe(config, accepts);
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
            let base = if opened.get(text(row, "name")) == Some(&true) {
                Value::String(format!("http://127.0.0.1:{}", text(row, "localPort")))
            } else {
                Value::Null
            };
            Value::object(vec![
                ("id", row.get("id").expect("forward id").clone()),
                ("name", row.get("name").expect("forward name").clone()),
                (
                    "service",
                    Value::String(format!("127.0.0.1:{}", text(row, "remotePort"))),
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
        let argv = [
            "/bin/kill".to_string(),
            "-TERM".to_string(),
            self.id().to_string(),
        ];
        let outcome = process::run(&argv, None, &[], Duration::from_secs(2));
        assert!(
            matches!(outcome, Outcome::Exited { code: Some(0), .. }) || !self.running(),
            "terminate ssh: {outcome:?}"
        );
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
    mut wait: impl FnMut(Option<Duration>) -> bool,
    mut spawn: impl FnMut(&[String]) -> P,
    pause: Duration,
) -> Value {
    let result = |state, reason| {
        Value::object(vec![
            ("state", Value::string(state)),
            ("reason", Value::string(reason)),
        ])
    };
    if let Some((reason, _)) = refusal(config) {
        return result("down", reason);
    }
    if !config.get("identityFile").is_some_and(Value::truthy) {
        return result("down", "identity_missing");
    }
    let argv = ssh_command(config).expect("runnable");
    while !wait(None) {
        let mut proc = spawn(&argv);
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
        wait(Some(pause));
    }
    result("stopped", "supervisor_stopped")
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
pub fn supervise(config: &Value, stop: &Stop) -> Value {
    supervise_with(
        config,
        |duration| stop.wait(duration.unwrap_or_default()),
        |argv| {
            Command::new(&argv[0])
                .args(&argv[1..])
                .spawn()
                .expect("spawn ssh")
        },
        Duration::from_secs(2),
    )
}

// pc_tunnel.py: def main(argv=None)
pub fn main_output(config: &Value, accepts: impl FnMut(u16) -> bool) -> Option<String> {
    (!runnable(config)).then(|| json::dumps(&describe(config, accepts), json::DUMPS_DEFAULT_SORTED))
}

// pc_tunnel.py: def main(argv=None)
pub fn main(stop: &Stop) -> i32 {
    let config = load_config(None, None);
    if let Some(status) = main_output(&config, |port| {
        port_accepts(port, Duration::from_millis(200))
    }) {
        println!("{status}");
        return 1;
    }
    supervise(&config, stop);
    0
}
