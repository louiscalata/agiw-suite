use super::*;
use crate::http_client::{int_from_hex_bytes, parse_headers, parse_status, MAX_HEADERS, MAX_LINE};
use crate::inference_collect::TimedStream;
use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub trait Transport {
    // eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
    fn send(&self, port: u16, timeout: Duration, request: &[u8]) -> AdapterResult<Box<dyn Read>>;

    // eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
    fn monotonic(&self) -> f64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_secs_f64()
    }

    // eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
    fn created_at(&self) -> Value {
        fast::utc_now()
    }
}

pub struct Loopback;

impl Transport for Loopback {
    // eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
    fn send(&self, port: u16, timeout: Duration, request: &[u8]) -> AdapterResult<Box<dyn Read>> {
        if agiw_posix_sys::interrupted() {
            return Err(AdapterError::new("KeyboardInterrupt", ""));
        }
        if PROTECTED_PORTS.contains(&port) || port == 0 {
            return Err(AdapterError::validation("protected server port"));
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(AdapterError::expired)?;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&address, timeout)?;
        let mut timed = TimedStream { stream, deadline };
        timed.write_all(request)?;
        Ok(Box::new(interrupt::Reader(timed)))
    }
}

impl AdapterError {
    // eci_fast_check_adapter.py: def expire()
    fn expired() -> Self {
        Self::new("TimeoutError", "HTTP deadline")
    }

    // eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
    pub(super) fn retryable(&self) -> bool {
        matches!(
            self.class,
            "RetryableResponseError"
                | "TimeoutError"
                | "OSError"
                | "ConnectionRefusedError"
                | "ConnectionResetError"
                | "ConnectionAbortedError"
                | "BrokenPipeError"
                | "PermissionError"
                | "RemoteDisconnected"
                | "BadStatusLine"
                | "UnknownProtocol"
                | "IncompleteRead"
                | "LineTooLong"
                | "HTTPException"
                | "InvalidURL"
        )
    }
}

impl From<io::Error> for AdapterError {
    // eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
    fn from(error: io::Error) -> Self {
        let class = match error.kind() {
            ErrorKind::WouldBlock | ErrorKind::TimedOut => return Self::expired(),
            ErrorKind::ConnectionRefused => "ConnectionRefusedError",
            ErrorKind::ConnectionReset => "ConnectionResetError",
            ErrorKind::ConnectionAborted => "ConnectionAbortedError",
            ErrorKind::BrokenPipe => "BrokenPipeError",
            ErrorKind::PermissionDenied => "PermissionError",
            _ => "OSError",
        };
        let message = if error.raw_os_error().is_some() {
            crate::mem_guard_common::os_error(&error, None, None).text()
        } else {
            error.to_string()
        };
        Self::new(class, message)
    }
}

// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
fn line(reader: &mut impl BufRead, kind: &str) -> AdapterResult<Vec<u8>> {
    let mut raw = vec![];
    reader
        .take((MAX_LINE + 1) as u64)
        .read_until(b'\n', &mut raw)?;
    if raw.len() > MAX_LINE {
        return Err(AdapterError::new(
            "LineTooLong",
            format!("got more than {MAX_LINE} bytes when reading {kind}"),
        ));
    }
    Ok(raw)
}

// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
fn headers(reader: &mut impl BufRead) -> AdapterResult<(i128, Vec<(String, String)>)> {
    const MAX_INTERIM_RESPONSES: usize = 100;
    for _ in 0..MAX_INTERIM_RESPONSES {
        let raw = line(reader, "status line")?;
        if raw.is_empty() {
            return Err(AdapterError::new(
                "RemoteDisconnected",
                "Remote end closed connection without response",
            ));
        }
        let (version, status) = parse_status(&raw).ok_or_else(|| {
            AdapterError::new(
                "BadStatusLine",
                raw.into_iter().map(char::from).collect::<String>(),
            )
        })?;
        if status != 100 && version != "HTTP/0.9" && !version.starts_with("HTTP/1.") {
            return Err(AdapterError::new("UnknownProtocol", version));
        }
        let mut lines = vec![];
        for n in 1.. {
            let raw = line(reader, "header line")?;
            if n > MAX_HEADERS {
                return Err(AdapterError::new(
                    "HTTPException",
                    format!("got more than {MAX_HEADERS} headers"),
                ));
            }
            if matches!(&raw[..], b"\r\n" | b"\n" | b"") {
                break;
            }
            lines.extend(raw);
        }
        if status != 100 {
            return Ok((status, parse_headers(&lines)));
        }
    }
    Err(AdapterError::new(
        "HTTPException",
        format!("got more than {MAX_INTERIM_RESPONSES} interim responses"),
    ))
}

// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
fn chunked(reader: &mut impl BufRead) -> AdapterResult<Vec<u8>> {
    let mut body = vec![];
    let incomplete = || AdapterError::new("IncompleteRead", "IncompleteRead(0 bytes read)");
    loop {
        let size_line = line(reader, "chunk size")?;
        let size = int_from_hex_bytes(size_line.split(|&b| b == b';').next().unwrap())
            .ok_or_else(incomplete)?;
        if size == 0 {
            for n in 1.. {
                let raw = line(reader, "trailer line")?;
                if matches!(&raw[..], b"\r\n" | b"\n" | b"") {
                    return Ok(body);
                }
                if n > MAX_HEADERS {
                    return Err(AdapterError::new(
                        "HTTPException",
                        format!("got more than {MAX_HEADERS} trailers"),
                    ));
                }
            }
        }
        let space = MAX_RESPONSE_BYTES + 1 - body.len();
        let amount = usize::try_from(size).unwrap_or(usize::MAX).min(space);
        let read = reader.take(amount as u64).read_to_end(&mut body)?;
        if read != amount || size < 0 {
            return Err(incomplete());
        }
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(AdapterError::response("HTTP response too large"));
        }
        let n = reader.take(2).read_to_end(&mut Vec::new())?;
        if n != 2 {
            return Err(AdapterError::new(
                "IncompleteRead",
                format!("IncompleteRead({n} bytes read, {} more expected)", 2 - n),
            ));
        }
    }
}

// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
fn response(stream: impl Read, optional: bool, array: bool, head: bool) -> AdapterResult<Value> {
    let mut reader = BufReader::new(stream);
    let (status, fields) = headers(&mut reader)?;
    match status {
        200 => (),
        404 | 405 if optional => return Ok(Null),
        408 | 429 | 500 | 502 | 503 | 504 => {
            return Err(AdapterError::new(
                "RetryableResponseError",
                "unexpected HTTP status",
            ))
        }
        _ => return Err(AdapterError::response("unexpected HTTP status")),
    }
    let header = |name: &str| {
        fields
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let body = if head {
        vec![]
    } else if header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        chunked(&mut reader)?
    } else {
        let limit = MAX_RESPONSE_BYTES + 1;
        let declared = header("content-length")
            .and_then(python_str::int_from_str)
            .filter(|&n| n >= 0);
        let size = declared
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(limit)
            .min(limit);
        let mut bytes = vec![];
        reader.take(size as u64).read_to_end(&mut bytes)?;
        if declared.is_some() && bytes.len() < size {
            return Err(AdapterError::response("incomplete HTTP response"));
        }
        bytes
    };
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(AdapterError::response("HTTP response too large"));
    }
    let invalid = || AdapterError::response("invalid JSON response");
    const REQUEST_FRAMES: usize = 8;
    if !within_depth(&body, 1000 - REQUEST_FRAMES) {
        return Err(invalid());
    }
    let text = std::str::from_utf8(&body).map_err(|_| invalid())?;
    let value = json::decode(text, json::LOADS_UNIQUE).map_err(|_| invalid())?;
    fast::json_value_at(&value, REQUEST_FRAMES).map_err(|_| invalid())?;
    if !matches!((array, &value), (true, Array(_)) | (false, Object(_))) {
        return Err(invalid());
    }
    Ok(value)
}

impl OpenAIAdapter<'_> {
    // eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
    pub fn request(
        &self,
        method: &str,
        path: &str,
        payload: Option<&Value>,
        optional: bool,
        array: bool,
    ) -> AdapterResult<Value> {
        let timeout = number(&self.timeout).expect("validated timeout");
        if timeout >= i64::MAX as f64 * 1e-9 {
            return Err(AdapterError::new(
                "OverflowError",
                "timestamp out of range for C PyTime_t",
            ));
        }
        let timeout = Duration::from_secs_f64(timeout);
        let deadline = Instant::now() + timeout;
        let path = if path.is_empty() { "/" } else { path };
        if let Some(c) = method.chars().find(|&c| c < ' ') {
            return Err(AdapterError::new(
                "ValueError",
                format!(
                    "method can't contain control characters. {} (found at least {})",
                    python_str::repr(method),
                    python_str::repr(&c.to_string())
                ),
            ));
        }
        if let Some(c) = path.chars().find(|&c| c <= ' ' || c == '\x7f') {
            return Err(AdapterError::new(
                "InvalidURL",
                format!(
                    "URL can't contain control characters. {} (found at least {})",
                    python_str::repr(path),
                    python_str::repr(&c.to_string())
                ),
            ));
        }
        let suffix = if self.port == 80 {
            String::new()
        } else {
            format!(":{}", self.port)
        };
        let mut request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1{suffix}\r\n");
        crate::inference_collect::check_request_ascii(&request, 0).map_err(|error| {
            AdapterError::new(
                "UnicodeEncodeError",
                error.message.into_string().expect("ASCII codec diagnostic"),
            )
        })?;
        let body = payload.filter(|v| **v != Null).map(fast::canonical);
        if body.is_some()
            || matches!(
                method.to_ascii_uppercase().as_str(),
                "POST" | "PUT" | "PATCH"
            )
        {
            let length = body.as_ref().map_or(0, String::len);
            request.push_str(&format!("Content-Length: {length}\r\n"));
        }
        request.push_str("Content-Type: application/json\r\nAccept: application/json\r\nAccept-Encoding: identity\r\n\r\n");
        if let Some(body) = body {
            request.push_str(&body);
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(AdapterError::expired)?;
        let stream = self
            .transport
            .send(self.port, remaining, request.as_bytes())?;
        let result = response(stream, optional, array, method == "HEAD");
        if agiw_posix_sys::interrupted() {
            Err(AdapterError::new("KeyboardInterrupt", ""))
        } else if Instant::now() >= deadline {
            Err(AdapterError::expired())
        } else {
            result
        }
    }
}
