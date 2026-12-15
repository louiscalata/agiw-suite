use crate::ip_address::{ip_address, IpAddress};
use crate::json::Value;
use crate::py_int::PyInt;
use std::collections::{BTreeMap, BTreeSet};

pub const LSOF: &str = "/usr/sbin/lsof";
pub const MIN_INTERVAL: f64 = 2.0;
pub const PROBE_BUDGET: f64 = 0.5;
pub const MAX_OUTPUT: usize = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Endpoint {
    pub address: IpAddressKey,
    pub scope: Option<String>,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IpAddressKey {
    V4(u32),
    V6(u128),
}

// local_callers.py: def _endpoint(value: str) -> tuple[str, int] | None
pub fn endpoint(value: &str) -> Option<Endpoint> {
    let (address, port) = value.rsplit_once(':')?;
    if !port.is_ascii() || port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if port.len() > crate::json::INT_MAX_STR_DIGITS {
        return None;
    }
    let port_integer = PyInt::from_digits(false, port);
    let port_text = port_integer.lexeme();
    if port_text.len() > 5 {
        return None;
    }
    let port = port_text.parse::<u32>().ok()?;
    if !(1..=65535).contains(&port) {
        return None;
    }
    let address = address.trim_matches(['[', ']']);
    let scope = address.split_once('%').map(|(_, scope)| scope.to_string());
    let address = ip_address(address)?;
    Some(Endpoint {
        address: match address {
            IpAddress::V4(value) => IpAddressKey::V4(value),
            IpAddress::V6(value) => IpAddressKey::V6(value),
        },
        scope,
        port: port as u16,
    })
}

// local_callers.py: def parse(...) (ip_address(...).is_loopback)
fn ip_loopback(address: IpAddressKey) -> bool {
    match address {
        IpAddressKey::V4(value) => value >> 24 == 127,
        IpAddressKey::V6(value) if value >> 32 == 0xffff => (value as u32) >> 24 == 127,
        IpAddressKey::V6(value) => value == 1,
    }
}

// local_callers.py: def _listeners(output: str, port: int) -> set[int] (ip_address(...).is_unspecified)
fn ip_unspecified(address: IpAddressKey) -> bool {
    match address {
        IpAddressKey::V4(value) => value == 0,
        IpAddressKey::V6(value) if value >> 32 == 0xffff => value as u32 == 0,
        IpAddressKey::V6(value) => value == 0,
    }
}

// local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) PID conversion
fn decimal_pid(value: &str, allow_zero: bool) -> Option<String> {
    if !value.is_ascii() || value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let pid = PyInt::from_digits(false, value).lexeme();
    (allow_zero || pid != "0").then_some(pid)
}

// local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) PID sort
fn compare_decimal(left: &str, right: &str) -> std::cmp::Ordering {
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

// local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) -> list[dict[str, Any]] | None
pub fn parse(
    output: &str,
    server_pids: &BTreeSet<String>,
    port: u16,
    wildcard: bool,
) -> Option<Vec<Value>> {
    let mut accepted = BTreeSet::new();
    let mut clients: BTreeMap<(Endpoint, Endpoint), BTreeMap<String, String>> = BTreeMap::new();
    let mut local_addresses = BTreeSet::new();
    let mut pid = None;
    let mut name: Option<String> = None;
    for line in output.split('\n').filter(|line| !line.is_empty()) {
        let Some(tag) = line.chars().next() else {
            continue;
        };
        let value = &line[tag.len_utf8()..];
        match tag {
            'p' => {
                pid = decimal_pid(value, false);
                pid.as_ref()?;
                name = None;
            }
            'c' => {
                name = Some(
                    if (1..=64).contains(&value.chars().count())
                        && value.chars().all(crate::python_str::isprintable)
                        && !crate::python_str::strip(value).is_empty()
                    {
                        value.to_string()
                    } else {
                        "unknown".to_string()
                    },
                );
            }
            'n' => {
                let process = pid.as_ref()?;
                let mut ends = value.split("->");
                let local = endpoint(ends.next()?)?;
                let peer = endpoint(ends.next()?)?;
                if ends.next().is_some() {
                    return None;
                }
                local_addresses.insert((local.address, local.scope.clone()));
                if server_pids.contains(process) && local.port == port {
                    accepted.insert((peer, local));
                } else if !server_pids.contains(process) && peer.port == port {
                    clients.entry((local, peer)).or_default().insert(
                        process.clone(),
                        name.clone().unwrap_or_else(|| "unknown".to_string()),
                    );
                }
            }
            _ => {}
        }
    }
    let local_clients: BTreeSet<_> = clients
        .keys()
        .filter(|(_, peer)| {
            wildcard
                || ip_loopback(peer.address)
                || local_addresses.contains(&(peer.address, peer.scope.clone()))
        })
        .cloned()
        .collect();
    if accepted
        .iter()
        .any(|key| clients.get(key).map_or(0, BTreeMap::len) != 1)
        || !local_clients.is_subset(&accepted)
    {
        return None;
    }
    let mut callers: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for key in accepted {
        let (process, name) = clients.get(&key)?.iter().next()?;
        let entry = callers.entry(process.clone()).or_insert((name.clone(), 0));
        entry.1 += 1;
    }
    let mut entries: Vec<_> = callers.into_iter().collect();
    entries.sort_by(|(left_pid, (left_name, _)), (right_pid, (right_name, _))| {
        left_name
            .to_lowercase()
            .cmp(&right_name.to_lowercase())
            .then_with(|| compare_decimal(left_pid, right_pid))
    });
    let rows = entries
        .into_iter()
        .map(|(pid, (name, connections))| {
            Value::object(vec![
                ("pid", Value::Integer(pid)),
                ("name", Value::string(&name)),
                (
                    "connections",
                    Value::integer(
                        i128::try_from(connections).expect("connection count fits i128"),
                    ),
                ),
            ])
        })
        .collect();
    Some(rows)
}

// local_callers.py: def _listeners(output: str, port: int) -> set[int]
pub fn listeners(output: &str, port: u16) -> BTreeSet<String> {
    let mut pids = BTreeSet::new();
    let mut pid = None;
    for line in crate::python_str::splitlines(output) {
        if let Some(value) = line.strip_prefix('p') {
            pid = decimal_pid(value, true);
        } else if let Some(value) = line.strip_prefix('n') {
            let endpoint = endpoint(value);
            let matches = value == format!("*:{port}")
                || endpoint.is_some_and(|item| {
                    item.port == port && {
                        let address = item.address;
                        ip_loopback(address) || ip_unspecified(address)
                    }
                });
            if matches {
                if let Some(process) = pid.as_ref().filter(|process| *process != "0") {
                    pids.insert(process.clone());
                }
            }
        }
    }
    pids
}

pub trait LocalCallersIo {
    // local_callers.py: def __init__(self, runner=None, clock=time.monotonic, executable=None)
    fn clock(&mut self) -> f64;
    // local_callers.py: def _pids(self, state: str, port: int, deadline: float)
    fn run(
        &mut self,
        args: &[String],
        timeout: f64,
    ) -> Result<(i32, String, String), LocalCallerIoError>;
    // local_callers.py: def sample(...)
    fn executable(&mut self, pid: i64) -> Option<String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalCallerIoError;

pub struct SystemLocalCallersIo;

impl LocalCallersIo for SystemLocalCallersIo {
    // local_callers.py: def __init__(self, runner=None, clock=time.monotonic, executable=None)
    fn clock(&mut self) -> f64 {
        {
            static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            START
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_secs_f64()
        }
    }

    // local_callers.py: def _pids(self, state: str, port: int, deadline: float)
    fn run(
        &mut self,
        args: &[String],
        timeout: f64,
    ) -> Result<(i32, String, String), LocalCallerIoError> {
        let env = Vec::new();
        match crate::process::run(
            args,
            None,
            &env,
            std::time::Duration::from_secs_f64(timeout.max(0.001)),
        ) {
            crate::process::Outcome::Exited {
                code: Some(code),
                stdout,
            } => Ok((code, stdout, String::new())),
            _ => Err(LocalCallerIoError),
        }
    }

    // telemetry.py: def _listener_executable(pid: int) -> str | None
    fn executable(&mut self, pid: i64) -> Option<String> {
        let args = vec![
            LSOF.to_string(),
            "-a".to_string(),
            "-p".to_string(),
            pid.to_string(),
            "-d".to_string(),
            "txt".to_string(),
            "-Fn".to_string(),
        ];
        match crate::process::run(&args, None, &[], std::time::Duration::from_millis(500)) {
            crate::process::Outcome::Exited {
                code: Some(0),
                stdout,
            } => stdout.lines().find_map(|line| {
                line.strip_prefix('n')
                    .filter(|value| value.starts_with('/'))
                    .map(str::to_string)
            }),
            _ => None,
        }
    }
}

impl Default for LocalCallers {
    // local_callers.py: def __init__(self, runner=None, clock=time.monotonic, executable=None)
    fn default() -> Self {
        Self::new()
    }
}

pub struct LocalCallers {
    io: Box<dyn LocalCallersIo>,
    last_run: Option<f64>,
    last_identity: Option<(u16, i64, String)>,
    last: (Option<Vec<Value>>, Value),
}

impl LocalCallers {
    // local_callers.py: def __init__(self, runner=None, clock=time.monotonic, executable=None)
    pub fn new() -> LocalCallers {
        let mut caller = LocalCallers {
            io: Box::new(SystemLocalCallersIo),
            last_run: None,
            last_identity: None,
            last: (None, Value::Null),
        };
        caller.last.1 = caller.source("unavailable", "Local callers not checked yet");
        caller
    }

    // local_callers.py: def __init__(self, runner=None, clock=time.monotonic, executable=None)
    pub fn with_io(io: Box<dyn LocalCallersIo>) -> LocalCallers {
        let mut caller = LocalCallers {
            io,
            last_run: None,
            last_identity: None,
            last: (None, Value::Null),
        };
        caller.last.1 = caller.source("unavailable", "Local callers not checked yet");
        caller
    }

    // local_callers.py: def _source(state: str, detail: str) -> dict[str, Any]
    pub fn source(&self, state: &str, detail: &str) -> Value {
        Value::object(vec![
            ("id", Value::string("local-callers")),
            ("label", Value::string("Local callers")),
            ("state", Value::string(state)),
            (
                "ageSeconds",
                if state == "live" {
                    Value::Float(0.0)
                } else {
                    Value::Null
                },
            ),
            ("detail", Value::string(detail)),
        ])
    }

    // local_callers.py: def _pids(self, state: str, port: int, deadline: float)
    pub fn pids(&mut self, state: &str, port: u16, deadline: f64) -> Result<String, &'static str> {
        let remaining = deadline - self.io.clock();
        if remaining <= 0.0 {
            return Err("TIMEOUTERROR");
        }
        let args = vec![
            LSOF.to_string(),
            "-nP".into(),
            "-b".into(),
            "-w".into(),
            format!("-iTCP:{port}"),
            format!("-sTCP:{state}"),
            "-a".into(),
            "-F".into(),
            "pcn".into(),
        ];
        let (code, output, stderr) = self.io.run(&args, remaining).map_err(|_| "OSERROR")?;
        if !matches!(code, 0 | 1)
            || !stderr.trim().is_empty()
            || (code == 1 && !output.trim().is_empty())
            || output.chars().count() > MAX_OUTPUT
        {
            return Err("VALUEERROR");
        }
        if output.split('\n').any(|line| {
            !line.trim().is_empty() && !"pcnf".contains(line.chars().next().unwrap_or('\0'))
        }) {
            return Err("VALUEERROR");
        }
        if !output.trim().is_empty()
            && (!output.ends_with('\n')
                || output.lines().any(|line| {
                    !line.trim().is_empty() && !"pcnf".contains(line.chars().next().unwrap_or('\0'))
                }))
        {
            return Err("VALUEERROR");
        }
        let mut pid: Option<i64> = None;
        let mut named = false;
        for line in output.lines().filter(|line| !line.trim().is_empty()) {
            let tag = line.chars().next().unwrap_or('\0');
            let value = &line[tag.len_utf8()..];
            match tag {
                'p' => {
                    if pid.is_some() && !named {
                        return Err("VALUEERROR");
                    }
                    if value.is_empty()
                        || value.len() > 10
                        || !value.is_ascii()
                        || !value.bytes().all(|byte| byte.is_ascii_digit())
                    {
                        return Err("VALUEERROR");
                    }
                    let number = value.parse::<i64>().map_err(|_| "VALUEERROR")?;
                    if number <= 0 || number >= 2_i64.pow(31) {
                        return Err("VALUEERROR");
                    }
                    pid = Some(number);
                    named = false;
                }
                'c' => {
                    if pid.is_none() || named || value.is_empty() {
                        return Err("VALUEERROR");
                    }
                    named = true;
                }
                'n' => {
                    if pid.is_none() || !named || value.is_empty() {
                        return Err("VALUEERROR");
                    }
                    if state == "LISTEN"
                        && value != format!("*:{port}")
                        && endpoint(value).is_none()
                    {
                        return Err("VALUEERROR");
                    }
                }
                _ => {}
            }
        }
        if pid.is_some() && !named {
            return Err("VALUEERROR");
        }
        Ok(output)
    }

    // local_callers.py: def sample(self, models: list[dict[str, Any]], *, port: int | None = None, listener: tuple[int, str] | None = None, activity_known: bool = False)
    pub fn sample(
        &mut self,
        models: &[Value],
        port: Option<i64>,
        listener: Option<(i64, String)>,
        activity_known: bool,
    ) -> (Option<Vec<Value>>, Value) {
        let valid = port.is_some_and(|port| (1..=65535).contains(&port))
            && listener
                .as_ref()
                .is_some_and(|(pid, name)| *pid > 0 && !name.is_empty());
        if !valid {
            self.last_run = None;
            self.last_identity = None;
            self.last = (
                None,
                self.source(
                    "unavailable",
                    "Direct model-server port and listener identity are not verified",
                ),
            );
            return self.last.clone();
        }
        let port = port.expect("validated port") as u16;
        let (listener_pid, listener_name) = listener.expect("validated listener");
        let busy = models.iter().any(|row| row.get("host").is_some_and(|v| *v == Value::string("mac")) && (row.get("state").is_some_and(|v| matches!(v, Value::String(state) if state == "busy" || state == "generating")) || row.get("queued").and_then(json_int).is_some_and(|value| value > 0)));
        if !busy {
            self.last_run = None;
            self.last_identity = None;
            let complete = models
                .iter()
                .filter(|row| row.get("host").is_some_and(|v| *v == Value::string("mac")))
                .all(|row| matches!(row.get("loaded"), Some(Value::Bool(_))));
            let (state, detail) = if activity_known && complete {
                (
                    "not-checked",
                    "Not sampled; no local model requests observed",
                )
            } else {
                (
                    "unavailable",
                    "Not checked while local model activity is unknown",
                )
            };
            self.last = (None, self.source(state, detail));
            return self.last.clone();
        }
        let now = self.io.clock();
        let identity = (port, listener_pid, listener_name.clone());
        if self.last_identity.as_ref() == Some(&identity)
            && self.last_run.is_some_and(|last| now - last < MIN_INTERVAL)
        {
            let mut cached = self.last.clone();
            if cached
                .1
                .get("state")
                .is_some_and(|v| *v == Value::string("live"))
            {
                cached.1.set(
                    "ageSeconds",
                    Value::Float((now - self.last_run.expect("cached run")).max(0.0)),
                );
            }
            return cached;
        }
        self.last_run = Some(now);
        self.last_identity = Some(identity);
        let result = (|| -> Result<(), ()> {
            let listener_output = self
                .pids("LISTEN", port, now + PROBE_BUDGET)
                .map_err(|_| ())?;
            let listener_pids = listeners(&listener_output, port);
            if listener_pids != BTreeSet::from([listener_pid.to_string()])
                || self.io.executable(listener_pid) != Some(listener_name.clone())
            {
                self.last = (
                    None,
                    self.source(
                        "unavailable",
                        "Model-server listener changed or is ambiguous; local callers unknown",
                    ),
                );
                return Ok(());
            }
            let wildcard = listener_output.lines().any(|line| {
                [
                    format!("n*:{port}"),
                    format!("n0.0.0.0:{port}"),
                    format!("n[::]:{port}"),
                ]
                .iter()
                .any(|candidate| candidate == line)
            });
            let callers_output = self
                .pids("ESTABLISHED", port, now + PROBE_BUDGET)
                .map_err(|_| ())?;
            let server_pids = BTreeSet::from([listener_pid.to_string()]);
            let callers = parse(&callers_output, &server_pids, port, wildcard).ok_or(())?;
            if self.io.executable(listener_pid) != Some(listener_name) {
                self.last = (
                    None,
                    self.source(
                        "unavailable",
                        "Model-server executable changed; local callers unknown",
                    ),
                );
            } else {
                let count = callers.len();
                self.last = (
                    Some(callers),
                    self.source(
                        "live",
                        &format!("{count} local process(es) connected to the model server"),
                    ),
                );
            }
            Ok(())
        })();
        if result.is_err() {
            self.last = (
                None,
                self.source(
                    "unavailable",
                    "Could not list local callers or verify listener",
                ),
            );
        }
        self.last.clone()
    }
}

// local_callers.py: def sample(...) helper for exact Python int values
fn json_int(value: &Value) -> Option<i128> {
    match value {
        Value::Integer(text) => text.parse().ok(),
        _ => None,
    }
}
