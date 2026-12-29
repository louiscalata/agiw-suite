use crate::ip_address::{ip_address, IpAddress};
use crate::json::{PyStr, Value, INT_MAX_STR_DIGITS};
use crate::mem_guard_common::os_error;
use crate::process::BoundedChild;
use crate::py_int::PyInt;
use crate::python_str::{isprintable, repr, splitlines, strip};
use crate::telemetry_records::integer;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const LSOF: &str = "/usr/sbin/lsof";
const MIN_INTERVAL: f64 = 2.0;
const PROBE_BUDGET: f64 = 0.5;
const MAX_OUTPUT: usize = 1 << 20;

pub type Endpoint = (String, u16);
pub type Sample = (Option<Vec<Value>>, Value);

#[derive(Debug, PartialEq, Eq)]
pub struct CallerError(pub &'static str, pub String);

// local_callers.py: def _endpoint(value: str) -> tuple[str, int] | None
fn address(text: &str) -> Option<IpAddress> {
    match text.split_once('%').unwrap_or((text, "")) {
        ("::", scope) if text == "::" || (!scope.is_empty() && !scope.contains(['%', '/'])) => {
            Some(IpAddress::V6(0))
        }
        _ => ip_address(text),
    }
}

// local_callers.py: def _endpoint(value: str) -> tuple[str, int] | None
pub fn endpoint(value: &str) -> Option<Endpoint> {
    let (host, port) = value.rsplit_once(':')?;
    if port.len() > INT_MAX_STR_DIGITS || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = port.parse::<u16>().ok().filter(|&n| n != 0)?;
    let host = host.trim_matches(['[', ']']);
    let mut canonical = match address(host)? {
        IpAddress::V4(bits) => Ipv4Addr::from(bits).to_string(),
        IpAddress::V6(bits) => Ipv6Addr::from(bits).to_string(),
    };
    if let Some((_, scope)) = host.split_once('%') {
        canonical.push('%');
        canonical.push_str(scope);
    }
    Some((canonical, port))
}

// local_callers.py: def _listeners(output: str, port: int) -> set[int]
fn positive_pid(text: &str) -> Result<Option<String>, CallerError> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    if text.len() > INT_MAX_STR_DIGITS {
        return Err(CallerError("VALUEERROR", format!(
            "Exceeds the limit ({INT_MAX_STR_DIGITS} digits) for integer string conversion: value has {} digits; use sys.set_int_max_str_digits() to increase the limit",
            text.len()
        )));
    }
    let pid = PyInt::from_digits(false, text).lexeme();
    Ok((pid != "0").then_some(pid))
}

// local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) -> list[dict[str, Any]] | None
pub fn parse(
    output: &str,
    server_pids: &BTreeSet<String>,
    port: u16,
    wildcard: bool,
) -> Result<Option<Vec<Value>>, CallerError> {
    let mut accepted = BTreeSet::new();
    let mut clients = BTreeMap::new();
    let mut local_addresses = BTreeSet::new();
    let mut pid = None;
    let mut name = "unknown";
    for line in output.split('\n') {
        if let Some(value) = line.strip_prefix('p') {
            pid = positive_pid(value)?;
            if pid.is_none() {
                return Ok(None);
            }
            name = "unknown";
        } else if let Some(value) = line.strip_prefix('c') {
            name = if (1..=64).contains(&value.chars().count())
                && value.chars().all(isprintable)
                && !strip(value).is_empty()
            {
                value
            } else {
                "unknown"
            };
        } else if let Some(value) = line.strip_prefix('n') {
            let Some(pid) = &pid else { return Ok(None) };
            let mut ends = value.split("->");
            let (Some(local), Some(peer), None) = (
                ends.next().and_then(endpoint),
                ends.next().and_then(endpoint),
                ends.next(),
            ) else {
                return Ok(None);
            };
            local_addresses.insert(local.0.clone());
            if server_pids.contains(pid) {
                if local.1 == port {
                    accepted.insert((peer, local));
                }
            } else if peer.1 == port {
                clients
                    .entry((local, peer))
                    .or_insert_with(BTreeMap::new)
                    .insert(pid.clone(), name);
            }
        }
    }
    for key @ (_, (host, _)) in clients.keys() {
        if !accepted.contains(key)
            && (wildcard
                || address(host).expect("parsed endpoint").is_loopback()
                || local_addresses.contains(host))
        {
            return Ok(None);
        }
    }
    let mut callers = BTreeMap::new();
    for key in accepted {
        let Some(owners) = clients.get(&key).filter(|owners| owners.len() == 1) else {
            return Ok(None);
        };
        let (pid, &name) = owners.first_key_value().expect("one socket owner");
        let entry = callers.entry(pid).or_insert((name, 0_i128));
        entry.1 += 1;
    }
    let mut rows: Vec<_> = callers.into_iter().collect();
    rows.sort_by_cached_key(|(pid, (name, _))| (name.to_lowercase(), pid.len(), *pid));
    Ok(Some(
        rows.into_iter()
            .map(|(pid, (name, connections))| {
                Value::object(vec![
                    ("pid", Value::Integer(pid.clone())),
                    ("name", Value::string(name)),
                    ("connections", Value::integer(connections)),
                ])
            })
            .collect(),
    ))
}

// local_callers.py: def _listeners(output: str, port: int) -> set[int]
pub fn listeners(output: &str, port: u16) -> Result<BTreeSet<String>, CallerError> {
    let mut pids = BTreeSet::new();
    let mut pid = None;
    let wildcard = format!("*:{port}");
    for line in splitlines(output) {
        if let Some(value) = line.strip_prefix('p') {
            pid = positive_pid(value)?;
        } else if let (Some(value), Some(pid)) = (line.strip_prefix('n'), &pid) {
            let matches = value == wildcard
                || endpoint(value).is_some_and(|(host, number)| {
                    let ip = address(&host).expect("parsed endpoint");
                    number == port
                        && (ip.is_loopback()
                            || matches!(ip, IpAddress::V4(0) | IpAddress::V6(0 | 0xffff_0000_0000)))
                });
            if matches {
                pids.insert(pid.clone());
            }
        }
    }
    Ok(pids)
}

pub struct CommandOutput {
    pub returncode: i32,
    pub stdout: String,
    pub stderr: String,
}

// local_callers.py: def _pids(self, state: str, port: int, deadline: float) -> str
pub fn runner_output(result: CommandOutput) -> Result<String, CallerError> {
    if !matches!(result.returncode, 0 | 1)
        || !strip(&result.stderr).is_empty()
        || (result.returncode == 1 && !strip(&result.stdout).is_empty())
        || result.stdout.chars().count() > MAX_OUTPUT
    {
        return Err(CallerError("VALUEERROR", "lsof unavailable".into()));
    }
    Ok(result.stdout)
}

// local_callers.py: def _pids(self, state: str, port: int, deadline: float) -> str
pub fn validate_output(output: &str, state: &str, port: u16) -> Result<(), CallerError> {
    let invalid = |detail: &str| CallerError("VALUEERROR", detail.into());
    let diagnostic =
        |line: &str| !strip(line).is_empty() && !line.starts_with(['p', 'c', 'n', 'f']);
    if output.split('\n').any(diagnostic) {
        return Err(invalid("lsof diagnostic or partial output"));
    }
    let lines = splitlines(output);
    if !strip(output).is_empty()
        && (!output.ends_with('\n') || lines.iter().copied().any(diagnostic))
    {
        return Err(invalid("lsof output incomplete"));
    }
    let mut process = false;
    let mut named = false;
    let mut socket_complete = None;
    let wildcard = format!("*:{port}");
    for line in lines {
        if strip(line).is_empty() {
            continue;
        }
        if let Some(value) = line.strip_prefix('p') {
            if process && socket_complete != Some(true) {
                return Err(invalid("lsof process incomplete"));
            }
            if !(1..=10).contains(&value.len())
                || !value.bytes().all(|b| b.is_ascii_digit())
                || !matches!(value.parse::<i32>(), Ok(1..))
            {
                return Err(invalid("lsof PID invalid"));
            }
            process = true;
            named = false;
            socket_complete = None;
        } else if let Some(value) = line.strip_prefix('c') {
            if !process || named || value.is_empty() {
                return Err(invalid("lsof command without process"));
            }
            named = true;
        } else if let Some(value) = line.strip_prefix('f') {
            if !named || value.is_empty() || socket_complete == Some(false) {
                return Err(invalid("lsof file incomplete"));
            }
            socket_complete = Some(false);
        } else if let Some(value) = line.strip_prefix('n') {
            if !named || value.is_empty() {
                return Err(invalid("lsof socket without process"));
            }
            if state == "LISTEN" && value != wildcard && endpoint(value).is_none() {
                return Err(invalid("lsof listener endpoint malformed"));
            }
            socket_complete = Some(true);
        }
    }
    if process && socket_complete != Some(true) {
        return Err(invalid("lsof process incomplete"));
    }
    Ok(())
}

fn unavailable(stage: &'static str) -> impl Fn(std::io::Error) -> CallerError {
    move |err| CallerError("OSERROR", format!("{stage}: {err}"))
}

// telemetry.py: def _bounded_command(arguments: list[str], *, limit: int = 8192, timeout: float = 0.5, cancel: threading.Event | None = None, ok_codes: tuple[int, ...] = (0,), merge_stderr: bool = False, env: dict[str, str] | None = None) -> str
fn bounded_command(
    args: &[String],
    timeout: f64,
    limit: usize,
    ok_codes: &[i32],
) -> Result<String, CallerError> {
    let (reader, writer) = UnixStream::pair().map_err(unavailable("pair"))?;
    reader
        .set_nonblocking(true)
        .map_err(unavailable("nonblocking"))?;
    let stderr = writer.try_clone().map_err(unavailable("dup"))?;
    let mut child = BoundedChild::spawn(|| {
        agiw_posix_sys::subprocess::spawn_closed(
            Command::new(&args[0])
                .args(&args[1..])
                .stdin(Stdio::null())
                .stdout(OwnedFd::from(writer))
                .stderr(OwnedFd::from(stderr))
                .process_group(0),
        )
    })
    .map_err(|err| match err.raw_os_error() {
        Some(_) => {
            let error = os_error(&err, Some(repr(&args[0])), None);
            CallerError(error.code(), error.text())
        }
        None => unavailable("spawn")(err),
    })?;
    let result = read_metadata(
        &child,
        reader,
        Duration::from_secs_f64(timeout),
        limit,
        ok_codes,
    );
    if result.is_err() {
        drop(agiw_posix_sys::kill(
            -(child.id() as i32),
            agiw_posix_sys::SIGKILL,
        ));
    } else {
        child.wait().map_err(unavailable("wait"))?;
    }
    result
}

fn read_metadata(
    child: &std::process::Child,
    mut reader: UnixStream,
    timeout: Duration,
    limit: usize,
    ok_codes: &[i32],
) -> Result<String, CallerError> {
    let timed_out = || CallerError("TIMEOUTERROR", "process metadata timed out".into());
    let started = Instant::now();
    let remaining = || {
        timeout
            .checked_sub(started.elapsed())
            .filter(|time| !time.is_zero())
            .ok_or_else(timed_out)
    };
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let wait = remaining()?;
        let available = chunk.len().min(limit + 1 - bytes.len());
        let size = match reader.read(&mut chunk[..available]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(wait.min(Duration::from_millis(1)));
                continue;
            }
            Err(err) => return Err(unavailable("read")(err)),
        };
        bytes.extend_from_slice(&chunk[..size]);
        if bytes.len() > limit {
            return Err(CallerError(
                "VALUEERROR",
                "process metadata too large".into(),
            ));
        }
    }
    loop {
        let wait = remaining()?;
        if let Some(status) = agiw_posix_sys::peek_exit_code(child).map_err(unavailable("poll"))? {
            if !ok_codes.contains(&status) {
                return Err(CallerError(
                    "OSERROR",
                    "process metadata unavailable".into(),
                ));
            }
            break;
        }
        std::thread::sleep(wait.min(Duration::from_millis(1)));
    }
    crate::python_str::utf8_decode(&bytes)
        .map_err(|detail| CallerError("UNICODEDECODEERROR", detail))
}

pub type Runner<'a> = dyn FnMut(&[String], f64) -> Result<CommandOutput, CallerError> + 'a;

#[derive(PartialEq, Eq)]
struct Identity {
    port: u16,
    pid: String,
    executable: PyStr,
}

// local_callers.py: def sample(self, models: list[dict[str, Any]], *, port: int | None = None, listener: tuple[int, str] | None = None, activity_known: bool = False) -> tuple[list[dict[str, Any]] | None, dict[str, Any]]
fn identity(port: &Value, listener: Option<&[Value]>) -> Option<Identity> {
    let port = integer(Some(port), 1, 65535)? as u16;
    let [Value::Integer(pid), Value::String(executable)] = listener? else {
        return None;
    };
    if pid.starts_with('-') || pid == "0" || executable.is_empty() {
        return None;
    }
    Some(Identity {
        port,
        pid: pid.clone(),
        executable: executable.clone(),
    })
}

pub struct LocalCallers<'a> {
    runner: Option<Box<Runner<'a>>>,
    clock: Box<dyn FnMut() -> f64 + 'a>,
    executable: Box<dyn FnMut(i32) -> Option<PyStr> + 'a>,
    last_run: Option<(Identity, f64)>,
    last: Sample,
}

impl Default for LocalCallers<'_> {
    // local_callers.py: def __init__(self, runner=None, clock=time.monotonic, executable=None)
    fn default() -> Self {
        Self::new(None, None, None)
    }
}

// telemetry.py: def _listener_executable(pid: int) -> str | None
fn listener_executable(pid: i32) -> Option<PyStr> {
    Some(crate::python_str::fsdecode(&agiw_posix_sys::process_path(
        pid,
    )?))
}

impl<'a> LocalCallers<'a> {
    // local_callers.py: def __init__(self, runner=None, clock=time.monotonic, executable=None)
    pub fn new(
        runner: Option<Box<Runner<'a>>>,
        clock: Option<Box<dyn FnMut() -> f64 + 'a>>,
        executable: Option<Box<dyn FnMut(i32) -> Option<PyStr> + 'a>>,
    ) -> Self {
        let start = Instant::now();
        Self {
            runner,
            clock: clock.unwrap_or_else(|| Box::new(move || start.elapsed().as_secs_f64())),
            executable: executable.unwrap_or_else(|| Box::new(listener_executable)),
            last_run: None,
            last: (
                None,
                Self::source("unavailable", "Local callers not checked yet"),
            ),
        }
    }

    // local_callers.py: def _source(state: str, detail: str) -> dict[str, Any]
    pub fn source(state: &str, detail: &str) -> Value {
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

    // local_callers.py: def _pids(self, state: str, port: int, deadline: float) -> str
    pub fn pids(&mut self, state: &str, port: u16, deadline: f64) -> Result<String, CallerError> {
        let remaining = deadline - (self.clock)();
        if remaining <= 0.0 {
            return Err(CallerError(
                "TIMEOUTERROR",
                "local caller budget exhausted".into(),
            ));
        }
        let args = [
            LSOF.into(),
            "-nP".into(),
            "-b".into(),
            "-w".into(),
            format!("-iTCP:{port}"),
            format!("-sTCP:{state}"),
            "-a".into(),
            "-F".into(),
            "pcn".into(),
        ];
        let output = match &mut self.runner {
            Some(run) => runner_output(run(&args, remaining)?)?,
            None => bounded_command(&args, remaining, MAX_OUTPUT, &[0, 1])?,
        };
        validate_output(&output, state, port)?;
        Ok(output)
    }

    // local_callers.py: def sample(self, models: list[dict[str, Any]], *, port: int | None = None, listener: tuple[int, str] | None = None, activity_known: bool = False) -> tuple[list[dict[str, Any]] | None, dict[str, Any]]
    fn probe(&mut self, owner: &Identity, deadline: f64) -> Result<Sample, CallerError> {
        let port = owner.port;
        let output = self.pids("LISTEN", port, deadline)?;
        let pids = listeners(&output, port)?;
        let unavailable = |detail| (None, Self::source("unavailable", detail));
        let pid = pids
            .first()
            .filter(|pid| pids.len() == 1 && *pid == &owner.pid)
            .map(|pid| pid.parse().expect("validated lsof PID"))
            .filter(|&pid| (self.executable)(pid).as_ref() == Some(&owner.executable));
        let Some(pid) = pid else {
            return Ok(unavailable(
                "Model-server listener changed or is ambiguous; local callers unknown",
            ));
        };
        let wildcards = [
            format!("n*:{port}"),
            format!("n0.0.0.0:{port}"),
            format!("n[::]:{port}"),
        ];
        let wildcard = splitlines(&output)
            .iter()
            .any(|line| wildcards.iter().any(|w| w == line));
        let connections = self.pids("ESTABLISHED", port, deadline)?;
        let callers = parse(&connections, &pids, port, wildcard)?;
        if (self.executable)(pid).as_ref() != Some(&owner.executable) {
            return Ok(unavailable(
                "Model-server executable changed; local callers unknown",
            ));
        }
        let Some(callers) = callers else {
            return Ok(unavailable(
                "Some caller socket ends are not visible; local callers unknown",
            ));
        };
        let detail = format!(
            "{} local process(es) connected to the model server",
            callers.len()
        );
        Ok((Some(callers), Self::source("live", &detail)))
    }

    // local_callers.py: def sample(self, models: list[dict[str, Any]], *, port: int | None = None, listener: tuple[int, str] | None = None, activity_known: bool = False) -> tuple[list[dict[str, Any]] | None, dict[str, Any]]
    pub fn sample(
        &mut self,
        models: &[Value],
        port: &Value,
        listener: Option<&[Value]>,
        activity_known: &Value,
    ) -> Sample {
        let Some(owner) = identity(port, listener) else {
            self.last_run = None;
            self.last = (
                None,
                Self::source(
                    "unavailable",
                    "Direct model-server port and listener identity are not verified",
                ),
            );
            return self.last.clone();
        };
        let mut local = models
            .iter()
            .filter(|row| matches!(row.get("host"), Some(Value::String(host)) if host == "mac"));
        let busy = local.clone().any(|row| {
            matches!(row.get("state"), Some(Value::String(s)) if s == "busy" || s == "generating")
                || matches!(row.get("queued"), Some(Value::Integer(n)) if n != "0" && !n.starts_with('-'))
        });
        if !busy {
            self.last_run = None;
            let complete = local.all(|row| matches!(row.get("loaded"), Some(Value::Bool(_))));
            let source = if activity_known == &Value::Bool(true) && complete {
                Self::source(
                    "not-checked",
                    "Not sampled; no local model requests observed",
                )
            } else {
                Self::source(
                    "unavailable",
                    "Not checked while local model activity is unknown",
                )
            };
            self.last = (None, source);
            return self.last.clone();
        }
        let now = (self.clock)();
        if let Some((previous, time)) = &self.last_run {
            let age = now - time;
            if previous == &owner && age < MIN_INTERVAL {
                let (callers, mut source) = self.last.clone();
                if callers.is_some() {
                    source.set("ageSeconds", Value::Float(0.0_f64.max(age)));
                }
                return (callers, source);
            }
        }
        self.last = self.probe(&owner, now + PROBE_BUDGET).unwrap_or_else(|_| {
            (
                None,
                Self::source(
                    "unavailable",
                    "Could not list local callers or verify listener",
                ),
            )
        });
        self.last_run = Some((owner, now));
        self.last.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // local_callers.py: def _pids(self, state: str, port: int, deadline: float) -> str
    fn bounded_metadata_preserves_bytes_and_checks_exit_status() {
        let args = ["/usr/bin/printf".into(), "cCafé\r\n".into()];
        assert_eq!(
            bounded_command(&args, 5.0, 8, &[0, 1]).as_deref(),
            Ok("cCafé\r\n")
        );
        assert_eq!(
            bounded_command(&args, 5.0, 7, &[0, 1]),
            Err(CallerError(
                "VALUEERROR",
                "process metadata too large".into()
            ))
        );
        let args = ["/usr/bin/false".into()];
        assert_eq!(bounded_command(&args, 5.0, 8, &[0, 1]).as_deref(), Ok(""));
        assert_eq!(
            bounded_command(&args, 5.0, 8, &[0]),
            Err(CallerError(
                "OSERROR",
                "process metadata unavailable".into()
            ))
        );
        let args = ["/bin/sleep".into(), "5".into()];
        assert_eq!(
            bounded_command(&args, 0.1, 8, &[0]),
            Err(CallerError(
                "TIMEOUTERROR",
                "process metadata timed out".into()
            ))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    // telemetry.py: def _listener_executable(pid: int) -> str | None
    fn executable_lookup_ignores_the_fixture_command_name() {
        let child = crate::process::ChildGuard(
            Command::new("/bin/sleep")
                .arg0("fixture")
                .arg("5")
                .spawn()
                .expect("start fixture"),
        );
        let path = listener_executable(i32::try_from(child.0.id()).expect("fixture PID"));
        assert_eq!(path, Some(PyStr::from("/bin/sleep")));
    }
}
