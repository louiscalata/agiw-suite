use crate::inference_collect::{self as transport, ProbeError};
use crate::json::{self, PyStr, Value};
use crate::mem_guard_common::py_str;
use crate::python_str::{decimal_value, is_word, isspace, splitlines};
use crate::{http_client, python_sum, url_split};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

pub const TIMEOUT: f64 = 1.5;
const LIMIT: usize = 1024 * 1024;
const FAILED: &str = "probe failed or timed out";

struct Local {
    id: &'static str,
    label: &'static str,
    machine: &'static str,
    base: &'static str,
    model: Option<&'static str>,
}

const LANES: [Local; 5] = [
    Local {
        id: "linux-5080",
        label: "Linux RTX 5080",
        machine: "linux",
        base: "http://127.0.0.1:18888",
        model: None,
    },
    Local {
        id: "mbp-muse",
        label: "MacBook Pro Muse",
        machine: "mac",
        base: "http://127.0.0.1:18901",
        model: Some("muse-glimmer-30b"),
    },
    Local {
        id: "mini-ollama",
        label: "Mini Ollama",
        machine: "mac",
        base: "http://127.0.0.1:11434",
        model: None,
    },
    Local {
        id: "macpro-router",
        label: "Mac Pro Router",
        machine: "mac",
        base: "http://127.0.0.1:18950",
        model: None,
    },
    Local {
        id: "winpc-gptoss",
        label: "Windows GPT-OSS",
        machine: "windows",
        base: "",
        model: Some("gpt-oss-120b"),
    },
];

// suite_lanes_local.py: def _clean(value)
fn ascii_fold(c: char) -> char {
    match c {
        'İ' | 'ı' => 'i',
        'ſ' => 's',
        'K' => 'k',
        _ => c.to_ascii_lowercase(),
    }
}

// suite_lanes_local.py: def _clean(value)
fn credential(chars: &[char], frontier: bool) -> Option<usize> {
    let prefix = |word: &str| {
        chars.len() >= word.len()
            && chars
                .iter()
                .copied()
                .map(ascii_fold)
                .zip(word.chars())
                .all(|(a, b)| a == b)
    };
    if frontier && prefix("sk-") {
        let len = chars[3..]
            .iter()
            .take_while(|&&c| ascii_fold(c).is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .count();
        if len >= 8 {
            return Some(3 + len);
        }
    }
    let bearer = prefix("bearer");
    let offset = if bearer {
        6
    } else if frontier {
        return None;
    } else {
        ["key", "token", "password", "secret"]
            .into_iter()
            .find(|name| prefix(name))?
            .len()
    };
    let separators = chars[offset..]
        .iter()
        .take_while(|&&c| {
            if bearer {
                isspace(c)
            } else {
                matches!(c, '=' | ':' | ' ')
            }
        })
        .count();
    if separators == 0 {
        return None;
    }
    let start = offset + separators;
    let count = chars[start..].iter().take_while(|&&c| !isspace(c)).count();
    if count > 0 {
        return Some(start + count);
    }
    if bearer {
        return None;
    }
    chars[offset + 1..start]
        .iter()
        .rposition(|&c| !isspace(c))
        .map(|n| offset + 2 + n)
}

// suite_lanes_local.py: def _clean(value)
fn email(chars: &[char], frontier: bool) -> Option<usize> {
    let word = |c| {
        if frontier {
            ascii_fold(c).is_ascii_alphanumeric()
        } else {
            is_word(c)
        }
    };
    let len = chars
        .iter()
        .take_while(|&&c| {
            word(c) || matches!(c, '.' | '+' | '-') || (frontier && matches!(c, '_' | '%'))
        })
        .count();
    if len == 0 || chars.get(len) != Some(&'@') {
        return None;
    }
    let start = len + 1;
    let end = start
        + chars[start..]
            .iter()
            .take_while(|&&c| word(c) || matches!(c, '.' | '-'))
            .count();
    for dot in (start + 1..end).rev().filter(|&i| chars[i] == '.') {
        let letters = chars[dot + 1..]
            .iter()
            .take_while(|&&c| ascii_fold(c).is_ascii_alphabetic())
            .count();
        if letters >= 2 {
            return Some(dot + 1 + letters);
        }
    }
    None
}

// suite_lanes_local.py: def _clean(value)
fn address(chars: &[char], previous: Option<char>, frontier: bool) -> Option<usize> {
    let boundary = |c: Option<char>| !c.is_some_and(|x| is_word(x) || (frontier && x == '.'));
    if !boundary(previous) {
        return None;
    }
    let mut offset = 0;
    for i in 0..4 {
        let width = chars[offset..]
            .iter()
            .take(3)
            .take_while(|&&c| decimal_value(c).is_some())
            .count();
        if width == 0 {
            break;
        }
        offset += width;
        if i == 3 && boundary(chars.get(offset).copied()) {
            return Some(offset);
        }
        if chars.get(offset) != Some(&'.') {
            break;
        }
        offset += 1;
    }
    if frontier {
        return None;
    }
    offset = 0;
    for _ in 0..2 {
        let width = chars[offset..]
            .iter()
            .take(4)
            .take_while(|c| c.is_ascii_hexdigit())
            .count();
        if width == 0 || chars.get(offset + width) != Some(&':') {
            return None;
        }
        offset += width + 1;
    }
    let end = offset
        + chars[offset..]
            .iter()
            .take_while(|&&c| c.is_ascii_hexdigit() || c == ':')
            .count();
    (offset..=end)
        .rev()
        .find(|&i| is_word(chars[i - 1]) != chars.get(i).is_some_and(|&c| is_word(c)))
}

// suite_lanes_local.py: def _clean(value)
pub(crate) fn redact(text: &(impl json::text::Text + ?Sized), frontier: bool) -> PyStr {
    let mut points = json::text::codepoints(text);
    let chars: Vec<_> = json::text::codepoints(text)
        .map(|code| char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    let mut result = PyStr::new();
    let mut i = 0;
    let mut email_start = true;
    while i < chars.len() {
        let rest = &chars[i..];
        let width = credential(rest, frontier)
            .or_else(|| {
                if email_start {
                    email(rest, frontier)
                } else {
                    None
                }
            })
            .or_else(|| address(rest, i.checked_sub(1).map(|j| chars[j]), frontier));
        if let Some(width) = width {
            result.push_str("[redacted]");
            points.nth(width - 1).expect("redacted text");
            i += width;
            email_start = true;
        } else {
            let c = chars[i];
            result.push_codepoint(points.next().expect("character"));
            email_start = !(matches!(c, '.' | '+' | '-')
                || if frontier {
                    ascii_fold(c).is_ascii_alphanumeric() || matches!(c, '_' | '%')
                } else {
                    is_word(c)
                });
            i += 1;
        }
    }
    result
}

// suite_lanes_local.py: def _clean(value)
pub fn clean(text: &(impl json::text::Text + ?Sized)) -> PyStr {
    json::text::take(&redact(text, false), 160)
}

// suite_lanes_local.py: def _clean(value)
pub fn clean_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(clean(text)),
        _ => Value::Null,
    }
}

// suite_lanes_local.py: def _number(value)
fn nonnegative(value: Option<&Value>) -> Result<Option<f64>, ProbeError> {
    crate::mem_guard_common::finite_number(value)
        .map(|n| n.filter(|&n| n >= 0.))
        .map_err(|_| refusal("OVERFLOWERROR", "int too large to convert to float"))
}

// suite_lanes_local.py: def _number(value)
pub fn number(value: &Value) -> Result<Value, ProbeError> {
    Ok(if nonnegative(Some(value))?.is_some() {
        value.clone()
    } else {
        Value::Null
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ProbeContext(usize);

impl ProbeContext {
    pub const DIRECT: Self = Self(0);

    // server.py: def do_GET(self) calling suite_monitor.cached_suite()
    pub(crate) fn json_frames(self) -> usize {
        self.0
    }

    // server.py: def do_GET(self) calling suite_monitor.cached_suite() and suite_lanes_local.collect_local_lanes(now, config)
    pub(crate) fn suite_handler() -> Self {
        const HANDLER_FRAMES: usize = 2;
        Self(HANDLER_FRAMES)
    }
}

pub type Reply = Result<(Value, u16), ProbeError>;

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn refusal(code: &'static str, message: &str) -> ProbeError {
    ProbeError {
        code,
        message: message.into(),
    }
}

struct ResponseReader<R> {
    stream: R,
    failure: Option<ProbeError>,
}

impl<R: Read> Read for ResponseReader<R> {
    // CPython 3.13, Lib/socket.py: def readinto(self, b)
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buffer).inspect_err(|error| {
            if error.kind() != io::ErrorKind::Interrupted {
                self.failure = Some(socket_error(error));
            }
        })
    }
}

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
pub fn get_with<S: Read + Write>(
    url: &str,
    timeout: f64,
    connect: impl FnOnce(u16, Duration) -> io::Result<S>,
) -> Reply {
    get_with_context(url, timeout, ProbeContext::DIRECT, connect)
}

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
pub fn get_with_context<S: Read + Write>(
    url: &str,
    timeout: f64,
    context: ProbeContext,
    connect: impl FnOnce(u16, Duration) -> io::Result<S>,
) -> Reply {
    let invalid = || refusal("VALUEERROR", "refused_url");
    let (port, path) = match transport::loopback_port(url, true)? {
        Some((1234, _)) => return Err(invalid()),
        Some(pair) => pair,
        None => {
            let parts = url_split::urlsplit(url).expect("already checked");
            if parts.scheme != "http"
                || parts.hostname().as_deref() != Some("127.0.0.1")
                || parts.username().is_some_and(|s| !s.is_empty())
                || parts.password().is_some_and(|s| !s.is_empty())
                || !parts.query.is_empty()
                || !parts.fragment.is_empty()
            {
                return Err(invalid());
            }
            (80, parts.path)
        }
    };
    if let Some(c) = path.chars().find(|&c| c <= ' ' || c == '\x7f') {
        return Err(refusal(
            "INVALIDURL",
            &format!(
                "URL can't contain control characters. {} (found at least {})",
                crate::python_str::repr(&path),
                crate::python_str::repr(&c.to_string())
            ),
        ));
    }
    let request = transport::request_text(port, &path)?;
    if timeout.is_nan() {
        return Err(refusal("VALUEERROR", "Invalid value NaN (not a number)"));
    }
    if timeout < 0. {
        return Err(refusal("VALUEERROR", "Timeout value out of range"));
    }
    let mut stream =
        connect(port, Duration::from_secs_f64(timeout.min(2.))).map_err(|e| socket_error(&e))?;
    stream
        .write_all(request.as_bytes())
        .map_err(|e| socket_error(&e))?;
    let mut reader = BufReader::new(ResponseReader {
        stream,
        failure: None,
    });
    let mut read_line = |kind| {
        let mut line = Vec::new();
        reader
            .by_ref()
            .take(http_client::MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| socket_error(&e))?;
        if line.len() > http_client::MAX_LINE {
            return Err(refusal(
                "LINETOOLONG",
                &format!("got more than 65536 bytes when reading {kind} line"),
            ));
        }
        Ok(line)
    };
    let mut remaining = http_client::MAX_INTERIM_RESPONSES;
    let (status, headers) = loop {
        let line = read_line("status")?;
        if line.is_empty() {
            return Err(refusal(
                "REMOTEDISCONNECTED",
                "Remote end closed connection without response",
            ));
        }
        let (version, status) = http_client::parse_status(&line).ok_or_else(|| {
            refusal(
                "BADSTATUSLINE",
                &line.iter().copied().map(char::from).collect::<String>(),
            )
        })?;
        let mut headers = Vec::new();
        for index in 0..=http_client::MAX_HEADERS {
            let raw = read_line("header")?;
            if index == http_client::MAX_HEADERS {
                return Err(refusal("HTTPEXCEPTION", "got more than 100 headers"));
            }
            if matches!(raw.as_slice(), b"\r\n" | b"\n" | b"") {
                break;
            }
            headers.extend(raw);
        }
        if status == 100 {
            remaining -= 1;
            if remaining == 0 {
                return Err(refusal(
                    "HTTPEXCEPTION",
                    "got more than 100 interim responses",
                ));
            }
            continue;
        }
        if version != "HTTP/0.9" && !version.starts_with("HTTP/1.") {
            return Err(refusal("UNKNOWNPROTOCOL", &version));
        }
        break (status as i32, http_client::parse_headers(&headers));
    };
    match status {
        501 => return Ok((Value::Null, 501)),
        200..=299 => {}
        _ => return Err(refusal("OSERROR", "http_error")),
    }
    let body = transport::read_body(&mut reader, status, &headers, LIMIT, false)
        .map_err(|e| read_error(reader.get_mut(), e))?;
    if let Ok(text) = std::str::from_utf8(&body) {
        match json::decode_with_hooks(text, json::LOADS, context.0) {
            Ok(value) => return Ok((value, 200)),
            Err(("JSONDECODEERROR" | "VALUEERROR", _)) => {}
            Err((code, message)) => return Err(refusal(code, &message)),
        }
    }
    Ok((
        Value::string(String::from_utf8_lossy(&body).into_owned()),
        200,
    ))
}

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn socket_error(error: &io::Error) -> ProbeError {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ) {
        return refusal("TIMEOUTERROR", "timed out");
    }
    let message = if error.raw_os_error().is_some() {
        crate::mem_guard_common::os_error(error, None, None).text()
    } else {
        error.to_string()
    };
    refusal(crate::http::socket_code(error), &message)
}

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn read_error<R>(reader: &mut ResponseReader<R>, error: ProbeError) -> ProbeError {
    if let Some(failure) = reader.failure.take() {
        return failure;
    }
    match error.message.as_str() {
        Some("oversize") => refusal("VALUEERROR", "response_too_large"),
        Some("timeout") => refusal("TIMEOUTERROR", "timed out"),
        Some("incomplete_body") => refusal("INCOMPLETEREAD", "IncompleteRead(0 bytes read)"),
        Some("unavailable") => refusal("OSERROR", "http_error"),
        _ => error,
    }
}

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
pub fn get(url: &str, timeout: f64) -> Reply {
    get_in(url, timeout, ProbeContext::DIRECT)
}

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn get_in(url: &str, timeout: f64, context: ProbeContext) -> Reply {
    get_with_context(url, timeout, context, |port, duration| {
        let stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), duration)?;
        stream
            .set_read_timeout(Some(duration))
            .map_err(|e| crate::http::timeout_error(&stream, e))?;
        stream
            .set_write_timeout(Some(duration))
            .map_err(|e| crate::http::timeout_error(&stream, e))?;
        Ok(stream)
    })
}

// suite_lanes_local.py: def _lane(lane_id, now, state="unknown", reason="not observed", model=None, metrics=None)
pub(crate) fn empty_metrics() -> Value {
    Value::object(
        [
            "tok_s",
            "prompt_tok_s",
            "slots_busy",
            "slots_total",
            "queue",
            "requests",
            "errors",
            "p95_latency_s",
            "latency_ms",
        ]
        .map(|name| (name, Value::Null))
        .into(),
    )
}

// suite_lanes_local.py: def _lane(lane_id, now, state="unknown", reason="not observed", model=None, metrics=None)
pub(crate) fn empty_rate() -> Value {
    Value::object(
        ["limited", "retry_after_s", "resets_at", "source"]
            .map(|name| (name, Value::Null))
            .into(),
    )
}

// suite_lanes_local.py: def _lane(lane_id, now, state="unknown", reason="not observed", model=None, metrics=None)
pub fn lane(
    id: &str,
    now: &str,
    state: &str,
    reason: &(impl json::text::Text + ?Sized),
    model: Option<PyStr>,
    metrics: Option<Value>,
) -> Value {
    let item = LANES
        .iter()
        .find(|row| row.id == id)
        .expect("known local lane");
    Value::object(vec![
        ("id", Value::string(item.id)),
        ("kind", Value::string("local")),
        ("tier", Value::integer(1)),
        ("label", Value::string(item.label)),
        ("machine", Value::string(item.machine)),
        ("model", model.map_or(Value::Null, Value::String)),
        ("state", Value::string(state)),
        ("reason", Value::String(clean(reason))),
        ("observed_at", Value::string(now)),
        ("age_s", Value::Float(0.)),
        (
            "metrics",
            metrics.filter(Value::truthy).unwrap_or_else(empty_metrics),
        ),
        ("rate_limit", empty_rate()),
        ("usage", Value::Null),
        ("recent", Value::Array(vec![])),
    ])
}

// suite_lanes_local.py: def _llama(lane_id, base, now, model)
fn metric(row: &Value, key: &str) -> Result<Value, ProbeError> {
    number(row.get(key).unwrap_or(&Value::Null))
}

// suite_lanes_local.py: def _llama(lane_id, base, now, model)
fn rates(raw: &str, metrics: &mut Value) -> Result<(), ProbeError> {
    let mut predicted = None;
    let mut seconds = None;
    for line in splitlines(raw) {
        let Some((name, rest)) = line.split_once(isspace) else {
            continue;
        };
        if !matches!(
            name,
            "llamacpp:tokens_predicted_total"
                | "llamacpp:tokens_predicted_seconds_total"
                | "llamacpp:requests_processing"
                | "llamacpp:n_busy_slots"
        ) {
            continue;
        }
        let raw = rest.trim_start_matches(isspace);
        let length = raw
            .bytes()
            .take_while(|c| matches!(c, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'))
            .count();
        if length == 0 {
            continue;
        }
        let n = raw[..length]
            .parse::<f64>()
            .map_err(|_| refusal("VALUEERROR", "invalid metric"))?;
        let n = (n.is_finite() && n >= 0.).then_some(n);
        match name {
            "llamacpp:tokens_predicted_total" => predicted = n,
            "llamacpp:tokens_predicted_seconds_total" => seconds = n,
            "llamacpp:requests_processing" if metrics.get("queue") == Some(&Value::Null) => {
                metrics.set("queue", n.map_or(Value::Null, Value::Float))
            }
            _ => {}
        }
    }
    if let (Some(n), Some(t)) = (predicted, seconds.filter(|&n| n > 0.)) {
        metrics.set("tok_s", Value::Float(n / t));
    }
    Ok(())
}

// suite_lanes_local.py: def _llama(lane_id, base, now, model)
fn slot_rate(slots: &Value) -> Result<Value, ProbeError> {
    let rows = match slots {
        Value::Array(rows) => rows,
        _ => match slots.get("slots") {
            Some(Value::Array(rows)) => rows,
            None | Some(Value::String(_) | Value::Object(_)) => return Ok(Value::Null),
            Some(value) => {
                return Err(refusal(
                    "TYPEERROR",
                    &format!(
                        "'{}' object is not iterable",
                        crate::inference_stats::type_name(value)
                    ),
                ))
            }
        },
    };
    let mut values = Vec::new();
    for row in rows {
        let direct = metric(row, "predicted_per_second")?;
        if direct != Value::Null {
            values.push(direct);
            continue;
        }
        let count = row.get("n_decoded");
        let seconds = row.get("t_token_generation");
        let (Some(n), Some(t)) = (nonnegative(count)?, nonnegative(seconds)?) else {
            continue;
        };
        if t > 0. {
            let rate = match (count, seconds) {
                (Some(Value::Integer(a)), Some(Value::Integer(b))) => {
                    use crate::py_int::PyInt;
                    PyInt::from_digits(false, a)
                        .true_divide(&PyInt::from_digits(false, b))
                        .ok_or_else(|| {
                            refusal(
                                "OVERFLOWERROR",
                                "integer division result too large for a float",
                            )
                        })?
                }
                _ => n / t,
            };
            values.push(Value::Float(rate));
        }
    }
    if values.is_empty() {
        Ok(Value::Null)
    } else {
        python_sum::sum(&values).map_err(|e| refusal(e.code, e.message))
    }
}

// suite_lanes_local.py: def _llama(lane_id, base, now, model)
fn unavailable(error: &ProbeError) -> bool {
    matches!(
        error.code,
        "OSERROR"
            | "URLERROR"
            | "VALUEERROR"
            | "UNICODEENCODEERROR"
            | "TIMEOUTERROR"
            | "REMOTEDISCONNECTED"
            | "CONNECTIONREFUSEDERROR"
            | "CONNECTIONABORTEDERROR"
            | "CONNECTIONRESETERROR"
            | "BROKENPIPEERROR"
            | "PERMISSIONERROR"
            | "BLOCKINGIOERROR"
            | "INTERRUPTEDERROR"
            | "FILENOTFOUNDERROR"
    )
}

pub type Fetch = dyn Fn(&PyStr) -> Reply + Send + Sync;

// suite_lanes_local.py: def _llama(lane_id, base, now, model)
pub fn llama(
    id: &str,
    base: impl Into<PyStr>,
    now: &str,
    model: Option<&str>,
    fetch: &Fetch,
) -> Result<Value, ProbeError> {
    let base = base.into();
    let mut metrics = empty_metrics();
    let mut probe = || -> Result<Value, ProbeError> {
        fetch(&(base.clone() + "/health"))?;
        let (props, _) = fetch(&(base.clone() + "/props"))?;
        let (slots, status) = fetch(&(base.clone() + "/slots"))?;
        let (raw, metrics_code) = match fetch(&(base.clone() + "/metrics")) {
            Ok(reply) => reply,
            Err(e) if unavailable(&e) => (Value::Null, 0),
            Err(e) => return Err(e),
        };
        let (busy, total) = match (&slots, status) {
            (Value::Array(rows), 200) => (
                Value::integer(
                    rows.iter()
                        .filter(|r| r.get("is_processing") == Some(&Value::Bool(true)))
                        .count() as i128,
                ),
                Value::integer(rows.len() as i128),
            ),
            (Value::Object(_), 200) => (metric(&slots, "busy")?, metric(&slots, "total")?),
            _ => (Value::Null, Value::Null),
        };
        let mut reason = "health ok".to_owned();
        if busy != Value::Null && total != Value::Null {
            reason += &format!(
                "; {}/{} slots busy",
                py_str(Some(&busy)),
                py_str(Some(&total))
            );
        }
        metrics.set("slots_busy", busy);
        metrics.set("slots_total", total);
        if let Value::String(raw) = &raw {
            rates(
                &crate::python_str::fs_text(raw, Some(char::REPLACEMENT_CHARACTER)),
                &mut metrics,
            )?;
        }
        if metrics.get("tok_s") == Some(&Value::Null) && metrics_code != 200 && status == 200 {
            metrics.set("tok_s", slot_rate(&slots)?);
        }
        if nonnegative(metrics.get("tok_s"))?.is_none() {
            metrics.set("tok_s", Value::Null);
        }
        let alias = props
            .get("model_alias")
            .filter(|v| v.truthy())
            .or_else(|| props.get("model"));
        let actual = if let Some(Value::String(name)) = alias {
            Some(clean(name))
        } else {
            None
        };
        Ok(lane(
            id,
            now,
            "up",
            &reason,
            actual.or_else(|| model.map(PyStr::from)),
            Some(std::mem::replace(&mut metrics, Value::Null)),
        ))
    };
    match probe() {
        Err(e) if unavailable(&e) => Ok(lane(
            id,
            now,
            "unknown",
            FAILED,
            model.map(PyStr::from),
            Some(metrics),
        )),
        other => other,
    }
}

// suite_lanes_local.py: def _ollama(base, now)
pub fn ollama(base: impl Into<PyStr>, now: &str, fetch: &Fetch) -> Result<Value, ProbeError> {
    let base = base.into();
    let id = "mini-ollama";
    let reply = fetch(&(base.clone() + "/api/ps"))
        .and_then(|(payload, _)| fetch(&(base.clone() + "/api/version")).map(|_| payload));
    let payload = match reply {
        Ok(value) => value,
        Err(e) if unavailable(&e) => return Ok(lane(id, now, "unknown", FAILED, None, None)),
        Err(e) => return Err(e),
    };
    let Some(Value::Array(rows)) = payload.get("models") else {
        return Ok(lane(
            id,
            now,
            "unknown",
            "loaded models unavailable",
            None,
            None,
        ));
    };
    let names: Vec<_> = rows
        .iter()
        .filter_map(|row| match row.get("name") {
            Some(Value::String(name)) => Some(name.clone()),
            _ => None,
        })
        .collect();
    Ok(if names.is_empty() {
        lane(id, now, "idle", "no models loaded", None, None)
    } else {
        lane(
            id,
            now,
            "up",
            "loaded model observed",
            Some(PyStr::join(&names, ", ")),
            None,
        )
    })
}

// suite_lanes_local.py: def mapped(backend)
fn mapped(stats: &Value, backend: &str) -> Result<Option<Value>, ProbeError> {
    let Some(data @ Value::Object(_)) = stats.get(backend) else {
        return Ok(None);
    };
    let mut metrics = empty_metrics();
    metrics.set("tok_s", metric(data, "gen_tok_s")?);
    metrics.set("requests", metric(data, "requests")?);
    metrics.set("p95_latency_s", metric(data, "p95_latency_s")?);
    Ok(Some(metrics))
}

// suite_lanes_local.py: def collect_local_lanes(now, config)
pub fn collect_local_lanes_with(
    now: &str,
    config: &Value,
    fetch: Arc<Fetch>,
) -> Result<Vec<Value>, ProbeError> {
    collect_local_lanes_in(now, config, ProbeContext::DIRECT, move |url, _| fetch(url))
}

// suite_lanes_local.py: def collect_local_lanes(now, config)
pub fn collect_local_lanes_in(
    now: &str,
    config: &Value,
    router: ProbeContext,
    fetch: impl Fn(&PyStr, ProbeContext) -> Reply + Send + Sync + 'static,
) -> Result<Vec<Value>, ProbeError> {
    let fetch = Arc::new(fetch);
    let base = |item: &Local| match config.get("local_urls").and_then(|row| row.get(item.id)) {
        Some(Value::String(url)) => Ok(url.clone()),
        None => Ok(PyStr::from(item.base)),
        Some(value) => {
            let class = crate::inference_stats::type_name(value);
            let message = if class == "list" {
                r#"can only concatenate list (not "str") to list"#.into()
            } else {
                format!("unsupported operand type(s) for +: '{class}' and 'str'")
            };
            Err(refusal("TYPEERROR", &message))
        }
    };
    let mut pending = Vec::new();
    for item in &LANES[..3] {
        let (send, receive) = mpsc::channel();
        pending.push(receive);
        let url = base(item);
        let now = now.to_owned();
        let fetch = Arc::clone(&fetch);
        std::thread::Builder::new()
            .spawn(move || {
                let fetch = move |url: &PyStr| fetch(url, ProbeContext::DIRECT);
                let row = url.and_then(|url| {
                    if item.id == "mini-ollama" {
                        ollama(&url, &now, &fetch)
                    } else {
                        llama(item.id, &url, &now, item.model, &fetch)
                    }
                });
                let _ = send.send(row);
            })
            .map_err(|_| refusal("RUNTIMEERROR", "can't start new thread"))?;
    }
    let router = fetch(&(base(&LANES[3])? + "/stats"), router);
    if let Err(e) = &router {
        if !unavailable(e) {
            return Err(e.clone());
        }
    }
    let failed = router.is_err();
    let (stats, _) = router.unwrap_or((Value::Null, 0));
    let mac = mapped(&stats, "macpro")?;
    let win = mapped(&stats, "winpc")?;
    let error = "router probe failed or timed out";
    let mac_lane = lane(
        "macpro-router",
        now,
        if failed { "unknown" } else { "up" },
        if mac.is_some() {
            "router active; macpro backend observed"
        } else if failed {
            error
        } else {
            "router active; no macpro backend"
        },
        None,
        mac,
    );
    let win_lane = lane(
        "winpc-gptoss",
        now,
        if win.is_some() { "up" } else { "unknown" },
        if win.is_some() {
            "router backend observed"
        } else if failed {
            error
        } else {
            "router backend unavailable"
        },
        LANES[4].model.map(PyStr::from),
        win,
    );
    let deadline = Instant::now() + Duration::from_millis(2100);
    let mut result = Vec::with_capacity(5);
    for (item, receive) in LANES.iter().zip(pending) {
        result.push(
            match receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(row) => row?,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    lane(item.id, now, "unknown", FAILED, None, None)
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(refusal("RUNTIMEERROR", "local worker failed"))
                }
            },
        );
    }
    result.extend([mac_lane, win_lane]);
    Ok(result)
}

// suite_lanes_local.py: def collect_local_lanes(now, config)
pub fn collect_local_lanes(now: &str, config: &Value) -> Result<Vec<Value>, ProbeError> {
    collect_local_lanes_for(now, config, ProbeContext::DIRECT)
}

// suite_lanes_local.py: def collect_local_lanes(now, config)
pub(crate) fn collect_local_lanes_for(
    now: &str,
    config: &Value,
    router: ProbeContext,
) -> Result<Vec<Value>, ProbeError> {
    collect_local_lanes_in(now, config, router, |url, context| {
        let url = json::text::utf8_with_message(url)
            .map_err(|(code, message)| refusal(code, &message))?;
        get_in(url, TIMEOUT, context)
    })
}
