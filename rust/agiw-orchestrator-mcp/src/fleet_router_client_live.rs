use crate::argparse::{self, ArgumentParser, Kind, Parsed};
use crate::fleet_jev::{self, Judge};
use crate::fleet_router_client::{FleetRouterClient, RequestError, RunError, Transport};
use crate::fleet_state::FleetError;
use crate::json::{self, PyStr, Value};
use crate::windows_worker_receipt_check::{parse_receipt, RECEIPT_BODY_LIMIT};
use crate::{
    fleet, fleet_local_pilot as pilot, http_client, inference_collect, posix_path, python_str,
    url_split,
};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

const DESCRIPTION: &str =
    "Probe forwarded workers, pre-analyze the fixed program task, dispatch one local job.

Worker credentials are never sent to Jev. Every worker keeps its bearer token over the
tunnel; readiness and dispatch are both authenticated and bounded.
";

pub struct Workers {
    rows: Value,
    tokens: HashMap<String, Vec<u8>>,
}

impl Workers {
    // agiw/fleet_router_client.py: def load_workers(path)
    pub fn rows(&self) -> &Value {
        &self.rows
    }
}

// agiw/fleet_router_client.py: def load_workers(path)
fn refused(reason: &str) -> FleetError {
    FleetError {
        code: fleet::REFUSED,
        message: reason.into(),
    }
}

// agiw/fleet_router_client.py: def load_workers(path)
fn raised(code: &'static str) -> FleetError {
    FleetError {
        code,
        message: String::new(),
    }
}

// agiw/windows_worker.py: def load_token(path)
fn token(
    path: &PyStr,
    mut run: impl FnMut(&[std::ffi::OsString], Duration) -> crate::process::Output<Vec<u8>>,
) -> Result<Vec<u8>, FleetError> {
    if path.starts_with(fleet::KEYCHAIN_PREFIX) {
        if !cfg!(target_os = "macos") {
            return Err(refused("KEYCHAIN_UNAVAILABLE"));
        }
        let service = path
            .as_str()
            .and_then(|text| text.strip_prefix(fleet::KEYCHAIN_PREFIX))
            .ok_or_else(|| refused("KEYCHAIN_SERVICE_INVALID"))?;
        let mut status = None;
        let raw = fleet::find_generic_password(service, |args, timeout| {
            let result = run(args, timeout);
            if let crate::process::Output::Exited { code, .. } = &result {
                status = *code;
            }
            result
        })
        .map_err(|code| match code {
            fleet::REFUSED => refused("KEYCHAIN_SERVICE_INVALID"),
            "CALLEDPROCESSERROR" => FleetError {
                code,
                message: status.map_or_else(String::new, |n| format!(": {n}")),
            },
            _ => raised(code),
        })?;
        return crate::windows_worker::load_token_bytes(true, None, &raw).map(Vec::from);
    }
    match fleet::load_token(path) {
        Ok(bytes) => return Ok(bytes),
        Err(fleet::REFUSED) => {}
        Err(code) => return Err(raised(code)),
    }
    let file = python_str::fsencode(&posix_path::pure_text(path)).map_err(raised)?;
    let info = fs::symlink_metadata(file).map_err(|_| raised("OSERROR"))?;
    Err(refused(if !info.is_file() {
        "TOKEN_FILE_UNSAFE"
    } else if info.permissions().mode() & 0o7777 != 0o600 {
        "TOKEN_MODE_UNSAFE"
    } else if info.len() > fleet::TOKEN_LIMIT as u64 {
        "TOKEN_TOO_LARGE"
    } else {
        "TOKEN_TOO_SHORT"
    }))
}

// agiw/fleet_router_client.py: def worker_url(value, allow_lan=False)
fn worker_url(row: &Value) -> Result<PyStr, FleetError> {
    let url = row.get("url");
    let lan = row.get("allow_lan") == Some(&Value::Bool(true));
    match fleet::worker_url(url, lan) {
        Ok(value) => Ok(value),
        Err(fleet::REFUSED) => Err(refused(
            if url.and_then(Value::as_pystr).is_none_or(PyStr::is_empty) {
                "URL_REQUIRED"
            } else if !lan && fleet::worker_url(url, true).is_ok() {
                "NON_LOOPBACK_URL_REQUIRES_ALLOW_LAN"
            } else {
                "URL_REFUSED"
            },
        )),
        Err(code) => Err(raised(code)),
    }
}

// agiw/fleet_router_client.py: def job_timeout(name, value=None)
fn job_timeout(root: &Path, name: &str, value: Option<&Value>) -> Result<Value, FleetError> {
    let chosen = match value {
        Some(v) if v != &Value::Null => v.clone(),
        _ => {
            let lane = pilot::lane_defaults(root, name, None)?;
            if let Some(v) = lane.get("job_timeout_s") {
                v.clone()
            } else {
                match lane.get("model_timeout_s") {
                    None => Value::integer(90),
                    Some(Value::Integer(n)) => Value::integer(
                        python_str::int_from_str(n)
                            .ok_or_else(|| raised("TYPEERROR"))?
                            .saturating_add(60),
                    ),
                    Some(Value::Float(n)) => Value::Float(n + 60.0),
                    Some(Value::Bool(b)) => Value::integer(60 + i128::from(*b)),
                    _ => return Err(raised("TYPEERROR")),
                }
            }
        }
    };
    if chosen == Value::Null || fleet::job_timeout(root, name, Some(&chosen)).is_err() {
        return Err(refused("JOB_TIMEOUT_INVALID"));
    }
    Ok(chosen)
}

// agiw/fleet_router_client.py: def _jev_mode(mode)
fn jev_mode(config: &Value) -> Result<&str, FleetError> {
    match config.get("jev_preanalysis") {
        None => Ok("required"),
        Some(v) => v
            .as_str()
            .filter(|m| matches!(*m, "required" | "off"))
            .ok_or_else(|| refused("JEV_PREANALYSIS_INVALID")),
    }
}

// agiw/fleet_router_client.py: def load_workers(path)
pub fn load_workers(root: &Path, path: &Path) -> Result<(Workers, Value), FleetError> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(refused("CONFIG_INVALID"));
    }
    let raw =
        fs::read(path).map_err(|e| raised(fleet::io_error_code(e.kind()).unwrap_or("OSERROR")))?;
    let config = parse_receipt(&raw).map_err(|_| refused("CONFIG_INVALID"))?;
    if !matches!(config, Value::Object(_)) {
        return Err(refused("CONFIG_INVALID"));
    }
    jev_mode(&config)?;
    let Some(Value::Object(rows)) = config.get("workers").filter(|v| v.truthy()) else {
        return Err(refused("WORKERS_REQUIRED"));
    };
    let mut workers = Workers {
        rows: Value::object(vec![]),
        tokens: HashMap::new(),
    };
    for (name, row) in rows {
        if name.is_empty() || !matches!(row, Value::Object(_)) {
            return Err(refused("WORKER_CONFIG_INVALID"));
        }
        let name = name
            .as_str()
            .filter(|n| fleet::WORKERS.contains(n))
            .ok_or_else(|| refused("UNKNOWN_WORKER_ID"))?;
        let file = row
            .get("token_file")
            .and_then(Value::as_pystr)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| refused("TOKEN_REQUIRED"))?;
        workers.tokens.insert(
            name.into(),
            token(file, crate::process::run_inherited_bytes)?,
        );
        let field = |key: &str| row.get(key).cloned().unwrap_or(Value::Null);
        let mut worker = Value::object(vec![
            ("url", Value::String(worker_url(row)?)),
            ("model", field("model")),
            (
                "job_timeout_s",
                job_timeout(root, name, row.get("job_timeout_s"))?,
            ),
            ("model_timeout_s", field("model_timeout_s")),
            (
                "disable_thinking",
                Value::Bool(row.get("disable_thinking") == Some(&Value::Bool(true))),
            ),
            ("max_tokens", field("max_tokens")),
            (
                "response_format",
                pilot::response_format(root, name, row.get("response_format"))?,
            ),
            (
                "request_mode",
                pilot::request_mode(root, name, row.get("request_mode"))?,
            ),
            (
                "request_mode_explicit",
                Value::Bool(!matches!(row.get("request_mode"), None | Some(Value::Null))),
            ),
        ]);
        if matches!(row.get("job_timeout_s"), None | Some(Value::Null)) {
            let lane = pilot::lane_defaults(root, name, None)?;
            worker.set(
                "lane_model_timeout_s",
                lane.get("model_timeout_s").cloned().unwrap_or(Value::Null),
            );
        }
        workers.rows.set(name, worker);
    }
    Ok((workers, config))
}

pub struct LiveTransport<'a> {
    pub workers: &'a Workers,
    pub worker_timeouts: HashMap<String, Value>,
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn request_bytes(
    host: &str,
    token: &[u8],
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Option<Vec<u8>> {
    if [host, path, method]
        .iter()
        .any(|s| !s.is_ascii() || s.bytes().any(|c| c <= 32 || c == 127))
    {
        return None;
    }
    let authorization = std::str::from_utf8(token)
        .ok()?
        .chars()
        .map(|c| u8::try_from(c).ok())
        .collect::<Option<Vec<_>>>()?;
    if http_client::illegal_header_value(&authorization) {
        return None;
    }
    let data = body
        .filter(|v| **v != Value::Null)
        .map(|v| json::dumps(v, fleet_jev::DUMPS));
    let mut head = format!("{method} {path} HTTP/1.1\r\nAccept-Encoding: identity\r\n");
    if let Some(text) = &data {
        head.push_str(&format!("Content-Length: {}\r\n", text.len()));
    } else if matches!(method, "POST" | "PUT" | "PATCH") {
        head.push_str("Content-Length: 0\r\n");
    }
    head.push_str(&format!(
        "Host: {host}\r\nUser-Agent: Python-urllib/3.13\r\nAuthorization: Bearer "
    ));
    let mut raw = head.into_bytes();
    raw.extend_from_slice(&authorization);
    if data.is_some() {
        raw.extend_from_slice(b"\r\nContent-Type: application/json");
    }
    raw.extend_from_slice(b"\r\nConnection: close\r\n\r\n");
    if let Some(text) = data {
        raw.extend_from_slice(text.as_bytes());
    }
    Some(raw)
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn line(reader: &mut impl BufRead) -> Option<Vec<u8>> {
    let mut raw = Vec::new();
    reader
        .take(http_client::MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut raw)
        .ok()?;
    (raw.len() <= http_client::MAX_LINE).then_some(raw)
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn chunked(reader: &mut impl BufRead, limit: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let raw = line(reader)?;
        let size = http_client::int_from_hex_bytes(raw.split(|b| *b == b';').next()?)?;
        if size == 0 {
            for _ in 0..=http_client::MAX_HEADERS {
                if matches!(line(reader)?.as_slice(), b"" | b"\r\n" | b"\n") {
                    return Some(body);
                }
            }
            return None;
        }
        let remaining = limit - body.len();
        let take = usize::try_from(size.min(remaining as i128)).ok()?;
        if reader.take(take as u64).read_to_end(&mut body).ok()? != take {
            return None;
        }
        if take == remaining {
            return Some(body);
        }
        reader.read_exact(&mut [0; 2]).ok()?;
    }
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn response(mut reader: impl BufRead, method: &str) -> Result<(i64, Value), FleetError> {
    let invalid = || raised("HTTPEXCEPTION");
    let mut remaining = http_client::MAX_INTERIM_RESPONSES;
    let (status, headers) = loop {
        let raw = line(&mut reader).ok_or_else(invalid)?;
        let (version, status) = http_client::parse_status(&raw).ok_or_else(invalid)?;
        if status != 100 && version != "HTTP/0.9" && !version.starts_with("HTTP/1.") {
            return Err(invalid());
        }
        let raw = inference_collect::read_headers(&mut reader).map_err(|_| invalid())?;
        if status != 100 {
            break (status as i32, http_client::parse_headers(&raw));
        }
        remaining -= 1;
        if remaining == 0 {
            return Err(invalid());
        }
    };
    let header = |key: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    };
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        if let Some(target) = header("location").or_else(|| header("uri")) {
            let parts = url_split::urlsplit(target).map_err(raised)?;
            if matches!(parts.scheme.as_str(), "" | "http" | "https" | "ftp") {
                return Err(pilot::redirect_request());
            }
        }
    }
    if !(200..300).contains(&status) {
        return Err(raised("HTTPERROR"));
    }
    // agiw/fleet_router_client.py: def _read_capped(response, limit=RECEIPT_BODY_LIMIT)
    // Only a POST reads one extra byte. A ready probe still parses its original prefix.
    let post = method == "POST";
    let limit = if post {
        RECEIPT_BODY_LIMIT + 1
    } else {
        fleet::READ_LIMIT
    };
    let unread = || {
        if post {
            raised("RECEIPT_INCOMPLETE")
        } else {
            invalid()
        }
    };
    let is_chunked = header("transfer-encoding").is_some_and(|s| s.eq_ignore_ascii_case("chunked"));
    let length = if is_chunked {
        None
    } else if status == 204 {
        Some(0)
    } else {
        header("content-length")
            .and_then(python_str::int_from_str)
            .filter(|n| *n >= 0)
    };
    let raw = if is_chunked {
        chunked(&mut reader, limit).ok_or_else(unread)?
    } else {
        let amount = length.unwrap_or(limit as i128).min(limit as i128);
        let mut body = Vec::new();
        reader
            .take(amount as u64)
            .read_to_end(&mut body)
            .map_err(|_| unread())?;
        body
    };
    if post && raw.len() > RECEIPT_BODY_LIMIT {
        return Err(raised("RECEIPT_TOO_LARGE"));
    }
    if post && length.is_some_and(|size| size > raw.len() as i128) {
        return Err(unread());
    }
    let value = parse_receipt(&raw).map_err(|error| {
        // Without a length, broken JSON or text may be the only evidence of a cut-off receipt.
        if post
            && status == 200
            && length.is_none()
            && matches!(error.code, "JSONDECODEERROR" | "UNICODEDECODEERROR")
        {
            unread()
        } else {
            error
        }
    })?;
    Ok((i64::from(status), value))
}

fn post_timeout(row: &Value, body: Option<&Value>, advertised: Option<&Value>) -> f64 {
    use crate::mem_guard_common::number;
    let wait = number(row.get("job_timeout_s")).unwrap_or(45.);
    let (Some(lane), Some(job @ Value::Object(_))) = (row.get("lane_model_timeout_s"), body) else {
        return wait;
    };
    let timeout = job
        .get("model_timeout_s")
        .filter(|v| **v != Value::Null)
        .or_else(|| {
            advertised.filter(|v| {
                matches!(v, Value::Integer(_))
                    && number(Some(v))
                        .is_some_and(|n| (1.0..=pilot::MAX_MODEL_TIMEOUT_S as f64).contains(&n))
            })
        })
        .unwrap_or(lane);
    let seconds = if timeout != &Value::Null {
        number(Some(timeout))
    } else if job.get("program").and_then(Value::as_str) == Some(crate::fleet_repo_patch::PROGRAM) {
        match job.get("payload").and_then(|p| p.get("timeout_seconds")) {
            Some(v) => number(Some(v)),
            None => Some(600.),
        }
    } else {
        Some(pilot::DEFAULT_MODEL_TIMEOUT_S as f64)
    };
    match seconds {
        Some(n) if (1.0..=pilot::MAX_MODEL_TIMEOUT_S as f64).contains(&n) => {
            wait.max(n.trunc() + 60.)
        }
        _ => wait,
    }
}

impl Transport for LiveTransport<'_> {
    // agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
    fn request(
        &mut self,
        name: &str,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(i64, Value), RequestError> {
        let row = self
            .workers
            .rows
            .get(name)
            .ok_or(RequestError::Other("KeyError"))?;
        let token = self
            .workers
            .tokens
            .get(name)
            .ok_or(RequestError::Other("KeyError"))?;
        let url = row
            .get("url")
            .and_then(Value::as_str)
            .ok_or(RequestError::Probe)?;
        let parts = url_split::urlsplit(url).map_err(|_| RequestError::Probe)?;
        let port = parts.port().ok().flatten().ok_or(RequestError::Probe)?;
        let host = parts.hostname().ok_or(RequestError::Probe)?;
        let raw =
            request_bytes(&parts.netloc, token, method, path, body).ok_or(RequestError::Probe)?;
        let timeout = if method == "POST" {
            let seconds = post_timeout(row, body, self.worker_timeouts.get(name));
            Duration::try_from_secs_f64(seconds).map_err(|_| RequestError::Probe)?
        } else {
            fleet::TIMEOUT
        };
        let network = |_| RequestError::Probe;
        let mut stream = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(network)?
            .find_map(|addr| TcpStream::connect_timeout(&addr, timeout).ok())
            .ok_or(RequestError::Probe)?;
        stream.set_read_timeout(Some(timeout)).map_err(network)?;
        stream.set_write_timeout(Some(timeout)).map_err(network)?;
        stream.write_all(&raw).map_err(network)?;
        let result =
            response(BufReader::new(stream), method).map_err(|error| match error.code {
                "HTTPERROR" => RequestError::Http,
                "RECEIPT_INCOMPLETE" | "RECEIPT_TOO_LARGE" => {
                    RequestError::ReceiptUnread(error.code)
                }
                _ => RequestError::Probe,
            })?;
        if method == "GET" && path == "/v1/ready" {
            self.worker_timeouts.remove(name);
            if result.0 == 200 && result.1.get("worker_id").and_then(Value::as_str) == Some(name) {
                if let Some(timeout) = result.1.get("model_timeout_s") {
                    self.worker_timeouts
                        .insert(name.to_owned(), timeout.clone());
                }
            }
        }
        Ok(result)
    }
}

// agiw/fleet_router_client.py: def main(argv=None), FleetRouterClient: def __init__(self, workers, opener=None, now_fn=None, *, judge=None, jev_preanalysis="required")
pub fn main<N: std::fmt::Display>(
    argv: &[String],
    columns: Option<&str>,
    root: &Path,
    mut judge: Option<&mut Judge<'_>>,
    now_fn: &mut dyn FnMut() -> f64,
    time_ns: impl FnOnce() -> N,
) -> (u8, String, String) {
    let mut parser = ArgumentParser::new("fleet_router_client.py", Some(DESCRIPTION));
    parser.add_argument(&["--config"], Kind::Store).required = true;
    parser.add_argument(&["--program"], Kind::Store).default =
        Some(argparse::Value::Str("nisi-smoke.mjs".into()));
    parser.add_argument(&["--job-id"], Kind::Store);
    let workload = parser.add_argument(&["--workload"], Kind::Store);
    workload.choices = Some(vec!["routine".into(), "gpu-heavy".into()]);
    workload.default = Some(argparse::Value::Str("routine".into()));
    let args = match parser.parse_args(argv, columns) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => return (code, stdout, stderr),
        Parsed::Namespace(args) => args,
    };
    let arg = |key: &str| {
        args.get(key)
            .and_then(argparse::Value::as_str)
            .unwrap_or_default()
    };
    let job_id = match arg("job_id") {
        "" => format!("agiw-route-{}", time_ns()),
        id => id.to_owned(),
    };
    let result = (|| {
        let path = posix_path::pure(arg("config"));
        let (workers, config) = load_workers(root, Path::new(&path))?;
        let workload = match config.get("workload") {
            None => arg("workload"),
            Some(v) => v.as_str().unwrap_or_default(),
        };
        let mut client = FleetRouterClient {
            workers: workers.rows(),
            transport: LiveTransport {
                workers: &workers,
                worker_timeouts: HashMap::new(),
            },
            now_fn,
            judge: judge.as_mut().map(|f| f as &mut Judge<'_>),
            jev_preanalysis: jev_mode(&config)?.into(),
            root,
        };
        client
            .run(&job_id, arg("program"), workload, None)
            .map_err(|error| match error {
                RunError::Refused(reason) => refused(reason),
                RunError::Raised(code) => raised(code),
            })
    })();
    finish(result, &job_id)
}

// agiw/fleet_router_client.py: def main(argv=None)
fn finish(result: Result<Value, FleetError>, job_id: &str) -> (u8, String, String) {
    let result = result.unwrap_or_else(|error| {
        let reason = if error.code == fleet::REFUSED {
            error.message.as_str()
        } else {
            "ROUTER_INPUT_INVALID"
        };
        Value::object(vec![
            ("outcome", Value::string("BLOCKED")),
            ("reason", Value::string(reason)),
            ("job_id", Value::string(job_id)),
        ])
    });
    let code = if result.get("outcome").and_then(Value::as_str) == Some("BLOCKED") {
        2
    } else {
        0
    };
    (
        code,
        pilot::emit(&json::dumps(&result, json::DUMPS_DEFAULT_SORTED)),
        String::new(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_repo_patch_live::suite_oracle::Oracle;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn startup_timeout_only_affects_automatic_waits() {
        let mut row = Value::object(vec![("job_timeout_s", Value::integer(90))]);
        let mut job = Value::object(vec![("program", Value::string("tiny-arithmetic.mjs"))]);
        let advertised = Value::integer(300);
        assert_eq!(post_timeout(&row, Some(&job), Some(&advertised)), 90.);
        row.set("lane_model_timeout_s", Value::Null);
        assert_eq!(post_timeout(&row, Some(&job), Some(&advertised)), 360.);
        assert_eq!(
            post_timeout(&row, Some(&job), Some(&Value::integer(901))),
            90.
        );
        job.set("program", Value::string("repo-patch"));
        job.set(
            "payload",
            Value::object(vec![("timeout_seconds", Value::integer(1))]),
        );
        assert_eq!(post_timeout(&row, Some(&job), Some(&advertised)), 360.);
        job.set("model_timeout_s", Value::integer(120));
        assert_eq!(post_timeout(&row, Some(&job), Some(&advertised)), 180.);
    }

    #[test]
    fn post_wait_matches_worker_deadline() {
        let mut oracle = Oracle::new(include_str!("../tests/fleet_router_client_live.pyfragment"));
        for (wait, lane, model, payload, expected) in [
            (90, None, None, None, 660),
            (90, None, None, Some(900), 960),
            (90, None, None, Some(1), 90),
            (90, None, Some(180), None, 240),
            (900, Some(840), None, Some(900), 900),
            (900, Some(840), Some(10), None, 900),
        ] {
            let mut row = Value::object(vec![("job_timeout_s", Value::integer(wait))]);
            let mut job =
                Value::object(vec![
                    ("program", Value::string("repo-patch")),
                    (
                        "payload",
                        Value::object(payload.map_or_else(Vec::new, |n| {
                            vec![("timeout_seconds", Value::integer(n))]
                        })),
                    ),
                ]);
            if let Some(n) = model {
                job.set("model_timeout_s", Value::integer(n));
            }
            for explicit in [true, false] {
                if !explicit {
                    row.set(
                        "lane_model_timeout_s",
                        lane.map_or(Value::Null, Value::integer),
                    );
                }
                let seconds = post_timeout(&row, Some(&job), None);
                assert_eq!(seconds, if explicit { wait } else { expected } as f64);
                assert_eq!(
                    oracle.ask(&Value::object(vec![
                        ("timeout_row", row.clone()),
                        ("job", job.clone())
                    ])),
                    Value::integer(seconds as i128)
                );
            }
        }
    }

    #[cfg(target_os = "macos")]
    // agiw/fleet_router_client.py: def main(argv=None)
    fn compare_lookup(cases: &[Value]) {
        let mut oracle = Oracle::new(include_str!("../tests/fleet_router_client_live.pyfragment"));
        for case in cases {
            let error = token(&"keychain:demo".into(), |args, _| {
                assert_eq!(args[5], "demo");
                let (code, stdout) = match case {
                    Value::Integer(n) => (0, vec![b'x'; n.parse().unwrap()]),
                    _ => (44, vec![]),
                };
                crate::process::Output::Exited {
                    code: Some(code),
                    stdout,
                    stderr: vec![],
                }
            })
            .unwrap_err();
            let (code, out, err) = finish(Err(error), "j");
            assert_eq!(
                Value::Array(vec![
                    Value::integer(code.into()),
                    Value::string(out),
                    Value::string(err)
                ]),
                oracle.ask(&Value::object(vec![("lookup", case.clone())]))
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    // agiw/windows_worker.py: def load_token(path)
    fn keychain_lengths() {
        compare_lookup(&[Value::integer(0), Value::integer(4097)]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    // agiw/fleet_router_client.py: def main(argv=None)
    fn keychain_process() {
        compare_lookup(&[Value::string("CALLEDPROCESSERROR")]);
    }

    // agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
    fn compare_responses(wires: [String; 2]) {
        let mut oracle = Oracle::new(include_str!("../tests/fleet_router_client_live.pyfragment"));
        for wire in wires {
            let expected = oracle.ask(&Value::object(vec![("wire", Value::string(wire.as_str()))]));
            let (mut writer, reader) = UnixStream::pair().unwrap();
            writer.write_all(wire.as_bytes()).unwrap();
            drop(writer);
            let probe =
                http_client::read_response(OwnedFd::from(reader).into(), fleet::READ_LIMIT, None);
            let live = response(wire.as_bytes(), "GET");
            assert_eq!(
                [Value::Bool(probe.is_ok()), Value::Bool(live.is_ok())],
                [expected.clone(), expected]
            );
        }
    }

    #[test]
    // CPython 3.13, Lib/http/client.py: def begin(self)
    fn response_interim() {
        compare_responses(
            [99, 100]
                .map(|n| "HTTP/1.1 100 Continue\r\n\r\n".repeat(n) + "HTTP/1.1 200 OK\r\n\r\n{}"),
        );
    }

    #[test]
    // CPython 3.13, Lib/http/client.py: def _read_and_discard_trailer(self)
    fn response_trailers() {
        compare_responses([100, 101].map(|n| {
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n".to_owned()
                + &"X: y\r\n".repeat(n)
                + "\r\n"
        }));
    }
}

#[test]
// agiw/fleet_router_client.py: def main(argv=None)
fn router_keychain_subprocess_failures() {
    for code in ["CALLEDPROCESSERROR", "TIMEOUTEXPIRED"] {
        let (exit, out, err) = finish(Err(raised(code)), "job");
        assert_eq!((exit, err.as_str()), (2, ""));
        assert_eq!(out, "{\"job_id\": \"job\", \"outcome\": \"BLOCKED\", \"reason\": \"ROUTER_INPUT_INVALID\"}\n");
    }
}
