use crate::json::{self, Parsed, Value};
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forward {
    pub name: String,
    pub local_port: u16,
    pub remote_port: u16,
    pub id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub user: Option<String>,
    pub host: Option<String>,
    pub identity_file: Option<String>,
    pub forwards: Vec<Forward>,
    pub error: Option<String>,
}

pub struct StopSignal {
    stopped: Mutex<bool>,
    changed: Condvar,
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
impl StopSignal {
    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    pub fn new() -> Self {
        Self {
            stopped: Mutex::new(false),
            changed: Condvar::new(),
        }
    }
    // pc_tunnel.py: def _stop(_signum, _frame)
    pub fn stop(&self) {
        *self.stopped.lock().expect("stop lock") = true;
        self.changed.notify_all();
    }
    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn is_stopped(&self) -> bool {
        *self.stopped.lock().expect("stop lock")
    }
    // pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
    fn wait(&self, duration: Duration) -> bool {
        let guard = self.stopped.lock().expect("stop lock");
        if *guard {
            return true;
        }
        *self
            .changed
            .wait_timeout_while(guard, duration, |stopped| !*stopped)
            .expect("stop wait")
            .0
    }
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
impl Default for StopSignal {
    fn default() -> Self {
        Self::new()
    }
}

// pc_tunnel.py: def _port(value)
pub fn port(value: &Value) -> bool {
    matches!(value, Value::Integer(number) if number.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n)))
}

// pc_tunnel.py: def _identity(value)
pub fn identity(value: &Value) -> Result<Option<String>, &'static str> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) if s.is_empty() => Ok(None),
        Value::String(s)
            if !s.contains('\n')
                && !s.contains('\0')
                && s.starts_with('/')
                && s.chars().count() <= 400 =>
        {
            Ok(Some(s.clone()))
        }
        _ => Err("identity"),
    }
}

// pc_tunnel.py: def _forwards(value)
pub fn forwards(value: &Value) -> Result<Vec<Forward>, &'static str> {
    let Value::Array(items) = value else {
        return Err("forwards");
    };
    if items.is_empty() || items.len() > 8 {
        return Err("forwards");
    }
    items
        .iter()
        .map(|item| {
            let Value::Object(_) = item else {
                return Err("forwards");
            };
            let name = item.get("name").and_then(as_str).ok_or("forwards")?;
            if !valid_name(name) {
                return Err("forwards");
            }
            let local = item
                .get("localPort")
                .filter(|v| port(v))
                .and_then(as_port)
                .ok_or("forwards")?;
            let remote = item
                .get("remotePort")
                .filter(|v| port(v))
                .and_then(as_port)
                .ok_or("forwards")?;
            let lane = item.get("id");
            let id = match lane {
                None | Some(Value::Null) => format!("pc:{name}"),
                Some(Value::String(s)) if valid_name(&s.replace(':', "")) => s.clone(),
                _ => return Err("forwards"),
            };
            Ok(Forward {
                name: name.to_string(),
                local_port: local,
                remote_port: remote,
                id,
            })
        })
        .collect()
}

// pc_tunnel.py: def _blank()
pub fn blank() -> Config {
    Config::default()
}

// pc_tunnel.py: def _apply(config, parsed)
pub fn apply(config: &mut Config, parsed: &Value) -> Result<(), &'static str> {
    let Value::Object(pairs) = parsed else {
        return Err("config");
    };
    if pairs
        .iter()
        .any(|(key, _)| !["user", "host", "identityFile", "forwards"].contains(&key.as_str()))
    {
        return Err("config");
    }
    if let Some(value) = parsed.get("user") {
        let s = as_str(value).ok_or("user")?;
        if !valid_name(s) {
            return Err("user");
        }
        config.user = Some(s.to_string());
    }
    if let Some(value) = parsed.get("host") {
        let s = as_str(value).ok_or("host")?;
        if !valid_host(s) {
            return Err("host");
        }
        config.host = Some(s.to_string());
    }
    if let Some(value) = parsed.get("identityFile") {
        config.identity_file = identity(value)?;
    }
    if let Some(value) = parsed.get("forwards") {
        config.forwards = forwards(value)?;
    }
    Ok(())
}

// pc_tunnel.py: def _config_file(path, env, use_home)
pub fn config_file(path: Option<&str>, env: &[(String, String)], use_home: bool) -> Option<String> {
    if let Some(path) = path {
        return Some(path.to_string());
    }
    if let Some(value) = env_value(env, "AGIW_PC_SSH_CONFIG").filter(|s| !s.is_empty()) {
        return Some(value.to_string());
    }
    if !use_home {
        return None;
    }
    let home = home_directory();
    let path = crate::posix_path::join(
        &crate::posix_path::join(&home?, ".config/agiw").to_string_lossy(),
        "pc-tunnel.json",
    )
    .to_string_lossy()
    .into_owned();
    std::path::Path::new(&path).is_file().then_some(path)
}

// pc_tunnel.py: def load_config(path=None, environ=None)
pub fn load_config(path: Option<&str>, environ: Option<&[(String, String)]>) -> Config {
    let env = environ.map_or_else(process_env, |pairs| pairs.to_vec());
    let mut config = blank();
    if let Some(file) = config_file(path, &env, environ.is_none()).filter(|path| !path.is_empty()) {
        let mut raw = String::new();
        let result = std::fs::File::open(file).and_then(|mut f| f.read_to_string(&mut raw));
        if result.is_err() || raw.chars().count() > 8192 {
            config.error = Some("config_invalid".into());
            return config;
        }
        let raw = raw.replace("\r\n", "\n").replace('\r', "\n");
        match json::loads(&raw, json::LOADS) {
            Parsed::Value(value) if apply(&mut config, &value).is_ok() => {}
            _ => {
                config.error = Some("config_invalid".into());
                return config;
            }
        }
    }
    for (key, env_key) in [
        ("user", "AGIW_PC_SSH_USER"),
        ("host", "AGIW_PC_SSH_HOST"),
        ("identity", "AGIW_PC_SSH_IDENTITY"),
    ] {
        if let Some(value) = env_value(&env, env_key).filter(|s| !s.is_empty()) {
            match key {
                "user" => config.user = Some(value.into()),
                "host" => config.host = Some(value.into()),
                _ => config.identity_file = Some(value.into()),
            }
        }
    }
    if config.user.as_deref().is_some_and(|s| !valid_name(s))
        || config.host.as_deref().is_some_and(|s| !valid_host(s))
    {
        config.error = Some("config_invalid".into());
    }
    if let Some(value) = config.identity_file.clone() {
        match identity(&Value::string(&value)) {
            Ok(v) => config.identity_file = v,
            Err(_) => config.error = Some("config_invalid".into()),
        }
    }
    if config
        .forwards
        .iter()
        .any(|forward| !valid_name(&forward.id.replace(':', "")))
    {
        config.error = Some("config_invalid".into());
    }
    config
}

// pc_tunnel.py: def runnable(config)
pub fn runnable(config: &Config) -> bool {
    config.error.as_deref().unwrap_or("").is_empty()
        && config.user.as_ref().is_some_and(|s| !s.is_empty())
        && config.host.as_ref().is_some_and(|s| !s.is_empty())
        && config
            .identity_file
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        && !config.forwards.is_empty()
}

// pc_tunnel.py: def ssh_command(config)
pub fn ssh_command(config: &Config) -> Result<Vec<String>, &'static str> {
    if !runnable(config) {
        return Err("tunnel config is not runnable");
    }
    let mut argv = vec![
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
    .map(str::to_string)
    .collect::<Vec<_>>();
    argv.push(config.identity_file.clone().expect("runnable identity"));
    for row in &config.forwards {
        argv.extend([
            "-L".into(),
            format!("127.0.0.1:{}:127.0.0.1:{}", row.local_port, row.remote_port),
        ]);
    }
    argv.push(format!(
        "{}@{}",
        config.user.as_deref().expect("runnable user"),
        config.host.as_deref().expect("runnable host")
    ));
    Ok(argv)
}

// pc_tunnel.py: def port_accepts(port, timeout=0.2)
pub fn port_accepts(port: u16, timeout: Duration) -> bool {
    let address: SocketAddr = format!("127.0.0.1:{port}")
        .parse()
        .expect("loopback socket address");
    TcpStream::connect_timeout(&address, timeout).is_ok()
}

// pc_tunnel.py: def describe(config, accepts)
pub fn describe(config: &Config, accepts: impl Fn(u16) -> bool) -> Value {
    if !config.error.as_deref().unwrap_or("").is_empty() {
        return state(
            "down",
            "config_invalid",
            "PC tunnel config is invalid.",
            vec![],
        );
    }
    if config.user.as_deref().unwrap_or("").is_empty()
        || config.host.as_deref().unwrap_or("").is_empty()
    {
        return state(
            "down",
            "host_unconfigured",
            "PC SSH user and host are not configured.",
            vec![],
        );
    }
    if config.forwards.is_empty() {
        return state(
            "down",
            "forwards_unconfigured",
            "No PC forwards are configured.",
            vec![],
        );
    }
    let opened: Vec<bool> = config
        .forwards
        .iter()
        .map(|forward| accepts(forward.local_port))
        .collect();
    let rows: Vec<Value> = config
        .forwards
        .iter()
        .zip(opened.iter())
        .map(|(f, is_open)| {
            Value::object(vec![
                ("name", Value::string(&f.name)),
                ("id", Value::string(&f.id)),
                ("localPort", Value::integer(f.local_port.into())),
                ("remotePort", Value::integer(f.remote_port.into())),
                ("open", Value::Bool(*is_open)),
            ])
        })
        .collect();
    let closed: Vec<String> = config
        .forwards
        .iter()
        .zip(opened.iter())
        .filter(|(_, is_open)| !**is_open)
        .map(|(f, _)| f.local_port.to_string())
        .collect();
    if closed.is_empty() {
        state_host_user("up", "forwarded", "Local forward listeners on 127.0.0.1 are accepting connections. This is listener state on this Mac, not SSH or PC reachability.", config, rows)
    } else {
        let identity = if config.identity_file.as_deref().unwrap_or("").is_empty() {
            " An identity file is not configured."
        } else {
            ""
        };
        state_host_user("down", "tunnel_down", &format!("Local forward listeners not accepting on 127.0.0.1: {}. This is listener state on this Mac, not SSH or PC reachability.{identity}", closed.join(", ")), config, rows)
    }
}

// pc_tunnel.py: def targets(config, accepts)
pub fn targets(config: &Config, accepts: impl Fn(u16) -> bool) -> (Value, Vec<Value>) {
    let status = describe(config, &accepts);
    let targets = if !config.error.as_deref().unwrap_or("").is_empty() {
        vec![]
    } else {
        let open_by_name = match &status {
            Value::Object(_) => status
                .get("forwards")
                .and_then(|v| {
                    if let Value::Array(rows) = v {
                        Some(rows)
                    } else {
                        None
                    }
                })
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| {
                            Some((as_str(row.get("name")?)?, row.get("open")?.truthy()))
                        })
                        .collect::<std::collections::HashMap<_, _>>()
                })
                .unwrap_or_default(),
            _ => std::collections::HashMap::new(),
        };
        config
            .forwards
            .iter()
            .map(|f| {
                Value::object(vec![
                    ("id", Value::string(&f.id)),
                    ("name", Value::string(&f.name)),
                    (
                        "service",
                        Value::string(&format!("127.0.0.1:{}", f.remote_port)),
                    ),
                    (
                        "base",
                        if open_by_name.get(f.name.as_str()).copied().unwrap_or(false) {
                            Value::string(&format!("http://127.0.0.1:{}", f.local_port))
                        } else {
                            Value::Null
                        },
                    ),
                ])
            })
            .collect()
    };
    (status, targets)
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
pub fn supervise(config: &Config, stop: &StopSignal, pause: Duration) -> Value {
    supervise_with(
        config,
        stop,
        |argv| {
            Command::new(&argv[0])
                .args(&argv[1..])
                .spawn()
                .expect("spawn ssh")
        },
        pause,
    )
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
pub fn supervise_with(
    config: &Config,
    stop: &StopSignal,
    spawn: impl Fn(&[String]) -> Child,
    pause: Duration,
) -> Value {
    if !config.error.as_deref().unwrap_or("").is_empty() {
        return small_state("down", "config_invalid");
    }
    if config.user.as_deref().unwrap_or("").is_empty()
        || config.host.as_deref().unwrap_or("").is_empty()
    {
        return small_state("down", "host_unconfigured");
    }
    if config.forwards.is_empty() {
        return small_state("down", "forwards_unconfigured");
    }
    if config.identity_file.as_deref().unwrap_or("").is_empty() {
        return small_state("down", "identity_missing");
    }
    let argv = ssh_command(config).expect("validated config");
    while !stop.is_stopped() {
        let mut child = spawn(&argv);
        monitor(&mut child, stop);
        if stop.is_stopped() {
            terminate(&mut child);
            break;
        }
        stop.wait(pause);
    }
    small_state("stopped", "supervisor_stopped")
}

// pc_tunnel.py: def main(argv=None)
pub fn main() -> i32 {
    let config = load_config(None, None);
    if !runnable(&config) {
        println!(
            "{}",
            json::dumps(
                &describe(&config, |port| port_accepts(
                    port,
                    Duration::from_millis(200)
                )),
                json::DUMPS_DEFAULT_SORTED
            )
        );
        return 1;
    }
    let stop = StopSignal::new();
    let _ = supervise(&config, &stop, Duration::from_secs(2));
    0
}

// pc_tunnel.py: def _stop(_signum, _frame)
pub fn stop(stop: &StopSignal) {
    stop.stop();
}

// pc_tunnel.py: def _NAME.fullmatch(value)
fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
// pc_tunnel.py: def _HOST.fullmatch(value)
fn valid_host(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}
// pc_tunnel.py: def _forwards(value)
fn as_str(value: &Value) -> Option<&str> {
    if let Value::String(s) = value {
        Some(s)
    } else {
        None
    }
}
// pc_tunnel.py: def _forwards(value)
fn as_port(value: &Value) -> Option<u16> {
    if let Value::Integer(s) = value {
        s.parse().ok()
    } else {
        None
    }
}
// pc_tunnel.py: def _config_file(path, env, use_home)
fn env_value<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}
// pc_tunnel.py: def load_config(path=None, environ=None)
fn process_env() -> Vec<(String, String)> {
    [
        "AGIW_PC_SSH_CONFIG",
        "AGIW_PC_SSH_USER",
        "AGIW_PC_SSH_HOST",
        "AGIW_PC_SSH_IDENTITY",
    ]
    .into_iter()
    .filter_map(|key| {
        std::env::var_os(key).map(|value| (key.to_string(), value.to_string_lossy().into_owned()))
    })
    .collect()
}
// pc_tunnel.py: def _config_file(path, env, use_home)
fn home_directory() -> Option<String> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(home.to_string_lossy().into_owned());
    }
    let output = Command::new("id").arg("-P").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let passwd = String::from_utf8(output.stdout).ok()?;
    passwd
        .lines()
        .next()?
        .split(':')
        .nth(8)
        .map(str::to_string)
        .filter(|home| !home.is_empty())
}
// pc_tunnel.py: def describe(config, accepts)
fn state(state_name: &str, reason: &str, detail: &str, rows: Vec<Value>) -> Value {
    Value::object(vec![
        ("state", Value::string(state_name)),
        ("reason", Value::string(reason)),
        ("detail", Value::string(detail)),
        ("forwards", Value::Array(rows)),
    ])
}
// pc_tunnel.py: def describe(config, accepts)
fn state_host_user(
    state_name: &str,
    reason: &str,
    detail: &str,
    config: &Config,
    rows: Vec<Value>,
) -> Value {
    Value::object(vec![
        ("state", Value::string(state_name)),
        ("reason", Value::string(reason)),
        ("detail", Value::string(detail)),
        (
            "host",
            Value::string(config.host.as_deref().expect("configured host")),
        ),
        (
            "user",
            Value::string(config.user.as_deref().expect("configured user")),
        ),
        ("forwards", Value::Array(rows)),
    ])
}
// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
fn small_state(state_name: &str, reason: &str) -> Value {
    Value::object(vec![
        ("state", Value::string(state_name)),
        ("reason", Value::string(reason)),
    ])
}
// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
fn monitor(child: &mut Child, stop: &StopSignal) {
    while !stop.is_stopped() && child.try_wait().expect("poll ssh").is_none() {
        stop.wait(Duration::from_millis(500));
    }
}
// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
fn terminate(child: &mut Child) {
    if child.try_wait().expect("poll child").is_none() {
        let status = Command::new("/bin/kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .expect("send SIGTERM");
        assert!(status.success(), "SIGTERM child");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while child.try_wait().expect("wait for SIGTERM").is_none()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        if child.try_wait().expect("check terminated child").is_none() {
            let status = Command::new("/bin/kill")
                .args(["-KILL", &child.id().to_string()])
                .status()
                .expect("send SIGKILL");
            assert!(status.success(), "SIGKILL child");
        }
    }
    child.wait().expect("reap ssh child");
}
