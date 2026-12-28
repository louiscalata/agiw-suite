use crate::http_client::{int_from_hex_bytes, parse_headers, parse_status, MAX_HEADERS, MAX_LINE};
use crate::json::PyStr;
use crate::python_str::{int_from_str, repr, strip};
use crate::url_split::{urlsplit, urlsplit_text, SplitResult, VALUE_ERROR};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeError {
    pub code: &'static str,
    pub message: PyStr,
}

impl ProbeError {
    // inference_collect.py: def __init__(self, reason)
    pub fn new(reason: impl Into<PyStr>) -> Self {
        Self {
            code: "PROBEERROR",
            message: reason.into(),
        }
    }

    // inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
    fn value(message: impl Into<PyStr>) -> Self {
        Self {
            code: VALUE_ERROR,
            message: message.into(),
        }
    }
}

impl From<io::Error> for ProbeError {
    // inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
    fn from(error: io::Error) -> Self {
        Self::new(match error.kind() {
            io::ErrorKind::ConnectionRefused => "refused",
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => "timeout",
            io::ErrorKind::UnexpectedEof => "incomplete_body",
            _ => "unavailable",
        })
    }
}

type Probe<T> = Result<T, ProbeError>;

// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
fn netloc_text(url: &PyStr) -> PyStr {
    let normalized: PyStr = url
        .codepoints()
        .filter(|c| !matches!(c, 9 | 10 | 13))
        .collect();
    let (_, rest) = normalized.split_once("//").expect("URL authority");
    rest.codepoints()
        .take_while(|c| !matches!(c, 47 | 35 | 63))
        .collect()
}

// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
fn url_error(url: &PyStr) -> ProbeError {
    let netloc = netloc_text(url);
    if netloc.contains("[") != netloc.contains("]") {
        return ProbeError::value("Invalid IPv6 URL");
    }
    if netloc.contains("[") {
        let address = netloc.split('@').next_back().expect("host");
        let host = match address.split_once("[") {
            Some((prefix, rest)) if prefix.is_empty() => {
                let (host, tail) = rest.split_once("]").unwrap_or_else(|| (rest, PyStr::new()));
                if !tail.is_empty() && !tail.starts_with(":") {
                    return ProbeError::value("Invalid IPv6 URL");
                }
                host
            }
            Some(_) => return ProbeError::value("Invalid IPv6 URL"),
            None => address.split(':').next().expect("host"),
        };
        if host.starts_with("v") || host.starts_with("V") {
            return ProbeError::value("IPvFuture address is invalid");
        }
        if host
            .as_str()
            .and_then(crate::ip_address::ipv4_from_string)
            .is_some()
        {
            return ProbeError::value("An IPv4 address cannot be in brackets");
        }
        if host
            .as_str()
            .and_then(crate::ip_address::ip_address)
            .is_none()
        {
            return ProbeError::value(format!(
                "{} does not appear to be an IPv4 or IPv6 address",
                repr(&host)
            ));
        }
    }
    ProbeError::value(
        PyStr::from("netloc '")
            + &netloc
            + "' contains invalid characters under NFKC normalization",
    )
}

// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
pub(crate) fn loopback_port(url: &str, check_password: bool) -> Probe<Option<(u16, String)>> {
    let parts = urlsplit(url).map_err(|_| url_error(&PyStr::from(url)))?;
    loopback_parts(parts, check_password, None)
}

// inference_collect.py: def _read_veritas(fetch, observed, url)
pub(super) fn veritas_port(url: &PyStr) -> Probe<Option<u16>> {
    let parts = urlsplit_text(url).map_err(|_| url_error(url))?;
    Ok(loopback_parts(parts, true, Some(url))?.map(|(port, _)| port))
}

// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
fn loopback_parts(
    parts: SplitResult,
    check_password: bool,
    original: Option<&PyStr>,
) -> Probe<Option<(u16, String)>> {
    if parts.scheme != "http" || parts.hostname().as_deref() != Some("127.0.0.1") {
        return Ok(None);
    }
    let port_text = parts
        .netloc
        .rsplit('@')
        .next()
        .expect("netloc")
        .split_once(':')
        .map_or("", |(_, text)| text);
    if port_text.len() > crate::json::INT_MAX_STR_DIGITS
        && port_text.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(ProbeError::value(format!(
            "Exceeds the limit ({} digits) for integer string conversion: value has {} digits; use sys.set_int_max_str_digits() to increase the limit",
            crate::json::INT_MAX_STR_DIGITS, port_text.len()
        )));
    }
    let Some(port) = parts.port().map_err(|_| {
        if port_text.bytes().all(|b| b.is_ascii_digit()) {
            ProbeError::value("Port out of range 0-65535")
        } else {
            let port = original.map(|url| {
                let netloc = netloc_text(url);
                netloc.slice(netloc.len() - port_text.chars().count(), netloc.len())
            });
            ProbeError::value(format!(
                "Port could not be cast to integer value as {}",
                port.as_ref().map_or_else(|| repr(port_text), repr)
            ))
        }
    })?
    else {
        return Ok(None);
    };
    if parts.username().is_some()
        || (check_password && parts.password().is_some())
        || !parts.query.is_empty()
        || !parts.fragment.is_empty()
    {
        return Ok(None);
    }
    Ok(Some((port, parts.path)))
}

// inference_collect.py: def _strict_chunked_read(response, limit)
fn line(reader: &mut impl BufRead, strict: bool) -> Probe<Vec<u8>> {
    let limit = if strict { 8192 } else { MAX_LINE };
    let mut raw = Vec::new();
    reader
        .take((limit + 1) as u64)
        .read_until(b'\n', &mut raw)?;
    if strict && (raw.len() > limit || !raw.ends_with(b"\r\n")) {
        return Err(ProbeError::new("incomplete_body"));
    }
    if raw.len() > limit {
        return Err(ProbeError::new("unavailable"));
    }
    Ok(raw)
}

// inference_collect.py: def _strict_chunked_read(response, limit)
fn trailers(reader: &mut impl BufRead, strict: bool) -> Probe<()> {
    let mut total = 0;
    let mut count = 0;
    loop {
        let trailer = line(reader, strict)?;
        total += trailer.len();
        if strict && (total > 65536 || (trailer != b"\r\n" && !trailer.contains(&b':'))) {
            return Err(ProbeError::new("incomplete_body"));
        }
        if matches!(trailer.as_slice(), b"" | b"\r\n" | b"\n") {
            return Ok(());
        }
        count += 1;
        if !strict && count > MAX_HEADERS {
            return Err(ProbeError::new("unavailable"));
        }
    }
}

// inference_collect.py: def _strict_chunked_read(response, limit)
fn chunked(reader: &mut impl BufRead, limit: usize, strict: bool) -> Probe<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let raw = line(reader, strict)?;
        let fields = raw.strip_suffix(b"\r\n").unwrap_or(&raw);
        let digits = fields.split(|&b| b == b';').next().expect("first field");
        if strict
            && (!(1..=16).contains(&digits.len())
                || !digits.iter().all(u8::is_ascii_hexdigit)
                || fields.iter().any(|b| !(32..=126).contains(b)))
        {
            return Err(ProbeError::new("incomplete_body"));
        }
        let size = int_from_hex_bytes(digits).ok_or_else(|| ProbeError::new("incomplete_body"))?;
        if size == 0 {
            trailers(reader, strict)?;
            return Ok(body);
        }
        if size < isize::MIN as i128 {
            return Err(ProbeError {
                code: "OVERFLOWERROR",
                message: "cannot fit 'int' into an index-sized integer".into(),
            });
        }
        if size < -1 {
            return Err(ProbeError::value("read length must be non-negative or -1"));
        }
        if size < 0 {
            return Err(ProbeError::new("incomplete_body"));
        }
        let space = limit - body.len();
        if strict && size > space as i128 {
            return Err(ProbeError::new("oversize"));
        }
        let take = size.min(space.saturating_add(1) as i128) as u64;
        if reader.take(take).read_to_end(&mut body)? != take as usize {
            return Err(ProbeError::new("incomplete_body"));
        }
        if body.len() > limit {
            return Err(ProbeError::new("oversize"));
        }
        let mut end = [0; 2];
        reader.read_exact(&mut end)?;
        if strict && &end != b"\r\n" {
            return Err(ProbeError::new("incomplete_body"));
        }
    }
}

// inference_collect.py: def _strict_chunked_read(response, limit)
pub fn strict_chunked_read(reader: &mut impl BufRead, limit: usize) -> Probe<Vec<u8>> {
    chunked(reader, limit, true)
}

// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
pub(crate) fn read_headers(reader: &mut impl BufRead) -> Probe<Vec<u8>> {
    let mut headers = Vec::new();
    for _ in 0..MAX_HEADERS {
        let raw = line(reader, false)?;
        if matches!(raw.as_slice(), b"\r\n" | b"\n" | b"") {
            return Ok(headers);
        }
        headers.extend_from_slice(&raw);
    }
    Err(ProbeError::new("unavailable"))
}

// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
pub(crate) fn read_body(
    reader: &mut impl BufRead,
    status: i32,
    headers: &[(String, String)],
    limit: usize,
    strict: bool,
) -> Probe<Vec<u8>> {
    let values = |name: &str| {
        headers
            .iter()
            .filter_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value.as_str()))
            .collect::<Vec<_>>()
    };
    let lengths = values("content-length");
    let transfers = values("transfer-encoding");
    let length = lengths
        .first()
        .and_then(|s| int_from_str(s))
        .and_then(|n| usize::try_from(n).ok());
    let expected = if strict {
        if lengths.len() + transfers.len() > 1 {
            return Err(ProbeError::new("ambiguous_framing"));
        }
        if let Some(transfer) = transfers.first() {
            if !strip(transfer).eq_ignore_ascii_case("chunked") {
                return Err(ProbeError::new("ambiguous_framing"));
            }
            return strict_chunked_read(reader, limit);
        }
        let Some(text) = lengths.first().map(|s| strip(s)) else {
            return Err(ProbeError::new("missing_length"));
        };
        if text.is_empty() || text.len() > 20 || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ProbeError::new("invalid_length"));
        }
        let size = text.parse::<u128>().expect("at most 20 decimal digits");
        if size > limit as u128 {
            return Err(ProbeError::new("oversize"));
        }
        Some(size as usize)
    } else if transfers
        .first()
        .is_some_and(|s| s.eq_ignore_ascii_case("chunked"))
    {
        return chunked(reader, limit, false);
    } else {
        None
    };
    let amount = if matches!(status, 100..=199 | 204 | 304) {
        0
    } else {
        limit.saturating_add(1).min(length.unwrap_or(usize::MAX))
    };
    let mut body = Vec::new();
    reader.take(amount as u64).read_to_end(&mut body)?;
    if body.len() > limit {
        return Err(ProbeError::new("oversize"));
    }
    if expected.is_some_and(|n| n != body.len()) {
        return Err(ProbeError::new("incomplete_body"));
    }
    Ok(body)
}

// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
fn response(stream: impl Read, limit: usize, strict: bool) -> Probe<(i32, String)> {
    let mut reader = BufReader::new(stream);
    for _ in 0..100 {
        let (version, status) = parse_status(&line(&mut reader, false)?)
            .ok_or_else(|| ProbeError::new("unavailable"))?;
        if status == 100 {
            read_headers(&mut reader)?;
            continue;
        }
        if version != "HTTP/0.9" && !version.starts_with("HTTP/1.") {
            return Err(ProbeError::new("unavailable"));
        }
        let headers = parse_headers(&read_headers(&mut reader)?);
        let status = status as i32;
        let bytes = read_body(&mut reader, status, &headers, limit, strict)?;
        let text = if strict {
            String::from_utf8(bytes).map_err(|_| ProbeError::new("invalid_utf8"))?
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        return Ok((status, text));
    }
    Err(ProbeError::new("unavailable"))
}

// CPython 3.13, Lib/http/client.py: def _encode_request(self, request)
pub fn check_request_ascii(
    path: &(impl crate::json::text::Text + ?Sized),
    offset: usize,
) -> Probe<()> {
    let mut points = crate::json::text::codepoints(path).enumerate();
    if let Some((at, code)) = points.find(|&(_, c)| c > 127) {
        let count = 1 + points.take_while(|&(_, c)| c > 127).count();
        let index = at + offset;
        let which = if count > 1 {
            format!("characters in position {index}-{}", index + count - 1)
        } else {
            let escape = match code {
                0..=255 => format!("\\x{code:02x}"),
                256..=65535 => format!("\\u{code:04x}"),
                _ => format!("\\U{code:08x}"),
            };
            format!("character '{escape}' in position {index}")
        };
        return Err(ProbeError {
            code: "UNICODEENCODEERROR",
            message: format!("'ascii' codec can't encode {which}: ordinal not in range(128)")
                .into(),
        });
    }
    Ok(())
}

// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
pub(crate) fn request_text(port: u16, path: &str) -> Probe<String> {
    if path.bytes().any(|b| b <= 32 || b == 127) {
        return Err(ProbeError::new("unavailable"));
    }
    check_request_ascii(path, 4)?;
    let path = if path.is_empty() { "/" } else { path };
    let suffix = if port == 80 {
        String::new()
    } else {
        format!(":{port}")
    };
    Ok(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1{suffix}\r\nAccept-Encoding: identity\r\nAccept: application/json, text/plain\r\n\r\n"))
}

// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
pub fn loopback_get_with<S: Read + Write>(
    url: &str,
    timeout: f64,
    limit: usize,
    strict: bool,
    connect: impl FnOnce(u16, Duration) -> io::Result<S>,
    clock: impl Fn() -> f64,
) -> Probe<(i32, String, f64)> {
    let (port, path) = loopback_port(url, true)?.ok_or_else(|| ProbeError::new("refused"))?;
    let start = clock();
    if timeout.is_nan() {
        return Err(ProbeError::value("Invalid value NaN (not a number)"));
    }
    if timeout.abs() >= (i64::MAX as f64) * 1e-9 {
        return Err(ProbeError {
            code: "OVERFLOWERROR",
            message: "timestamp out of range for C PyTime_t".into(),
        });
    }
    if timeout < 0.0 {
        return Err(ProbeError::value("Timeout value out of range"));
    }
    let duration = Duration::from_secs_f64(timeout);
    if duration.is_zero() {
        return Err(ProbeError::new("timeout"));
    }
    let result = (|| {
        let mut stream = connect(port, duration)?;
        if clock() >= start + timeout {
            return Err(ProbeError::new("timeout"));
        }
        let request = request_text(port, &path).map_err(|error| {
            if error.code == "UNICODEENCODEERROR" {
                ProbeError::new("unavailable")
            } else {
                error
            }
        })?;
        stream.write_all(request.as_bytes())?;
        response(stream, limit, strict)
    })();
    if clock() >= start + timeout
        && !matches!(&result, Err(e) if e.code != "PROBEERROR" || e.message == "refused")
    {
        return Err(ProbeError::new("timeout"));
    }
    result.map(|(status, text)| (status, text, (clock() - start) * 1000.0))
}

pub(crate) struct TimedStream {
    pub(crate) stream: TcpStream,
    pub(crate) deadline: Instant,
}

impl TimedStream {
    // inference_collect.py: def expire()
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(io::ErrorKind::TimedOut.into())
    }
}

impl Read for TimedStream {
    // inference_collect.py: def expire()
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream
            .set_read_timeout(Some(self.remaining()?))
            .map_err(|e| crate::http::timeout_error(&self.stream, e))?;
        self.stream.read(buffer)
    }
}

impl Write for TimedStream {
    // inference_collect.py: def expire()
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream
            .set_write_timeout(Some(self.remaining()?))
            .map_err(|e| crate::http::timeout_error(&self.stream, e))?;
        self.stream.write(buffer)
    }

    // inference_collect.py: def expire()
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
pub fn loopback_get(
    url: &str,
    timeout: f64,
    limit: usize,
    strict: bool,
) -> Probe<(i32, String, f64)> {
    let started = Instant::now();
    loopback_get_with(
        url,
        timeout,
        limit,
        strict,
        |port, timeout| {
            let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            let deadline = Instant::now() + timeout;
            Ok(TimedStream {
                stream: TcpStream::connect_timeout(&address, timeout)?,
                deadline,
            })
        },
        || started.elapsed().as_secs_f64(),
    )
}
