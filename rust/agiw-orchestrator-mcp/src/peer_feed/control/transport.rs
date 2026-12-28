use super::*;
use crate::http_client::{int_from_hex_bytes, parse_headers, parse_status, MAX_HEADERS, MAX_LINE};
use crate::inference_collect::TimedStream;
use crate::python_str::int_from_str;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline=FETCH_DEADLINE, *, connection=None, keep_alive=False)
fn network_error(error: io::Error) -> FeedError {
    match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => FeedError::new(
            "TimeoutError",
            crate::peer_link::client::timeout_message(&error),
        ),
        ErrorKind::UnexpectedEof => incomplete_read(0),
        _ if error.raw_os_error().is_none() => {
            FeedError::new(crate::http::socket_class(&error), error.to_string())
        }
        _ => FeedError::io(error, None),
    }
}

// CPython 3.13, Lib/http/client.py: def _read_headers(fp)
fn line(input: &mut impl BufRead, kind: &str) -> FeedResult<Vec<u8>> {
    let mut line = Vec::new();
    input
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut line)
        .map_err(network_error)?;
    if line.len() > MAX_LINE {
        return Err(FeedError::new(
            "LineTooLong",
            format!("got more than {MAX_LINE} bytes when reading {kind}"),
        ));
    }
    Ok(line)
}

// CPython 3.13, Lib/http/client.py: def _read_headers(fp)
fn headers(input: &mut impl BufRead) -> FeedResult<Vec<u8>> {
    let mut raw = Vec::new();
    for _ in 0..MAX_HEADERS {
        let next = line(input, "header line")?;
        if matches!(next.as_slice(), b"" | b"\r\n" | b"\n") {
            return Ok(raw);
        }
        raw.extend_from_slice(&next);
    }
    line(input, "header line")?;
    Err(FeedError::new(
        "HTTPException",
        format!("got more than {MAX_HEADERS} headers"),
    ))
}

// CPython 3.13, Lib/http/client.py: def _read_chunked(self, amt=None)
fn incomplete_read(used: usize) -> FeedError {
    FeedError::new(
        "IncompleteRead",
        format!("IncompleteRead({used} bytes read)"),
    )
}

// CPython 3.13, Lib/http/client.py: def _read_and_discard_trailer(self)
fn discard_trailer(input: &mut impl BufRead) -> FeedResult<()> {
    for _ in 0..=MAX_HEADERS {
        if matches!(
            line(input, "trailer line")?.as_slice(),
            b"" | b"\r\n" | b"\n"
        ) {
            return Ok(());
        }
    }
    Err(FeedError::new(
        "HTTPException",
        format!("got more than {MAX_HEADERS} trailers"),
    ))
}

// CPython 3.13, Lib/http/client.py: def _read_chunked(self, amt=None)
fn chunked(input: &mut impl BufRead, limit: usize) -> FeedResult<Vec<u8>> {
    let mut result = Vec::new();
    let mut block = [0; 8192];
    let mut left = 0;
    loop {
        let mut used = 0;
        while used < block.len() {
            let read_error = |error: io::Error| match error.kind() {
                ErrorKind::UnexpectedEof => incomplete_read(used),
                _ => network_error(error),
            };
            if left == 0 {
                if used != 0 || !result.is_empty() {
                    input.read_exact(&mut [0; 2]).map_err(read_error)?;
                }
                let raw = line(input, "chunk size")?;
                left = raw
                    .split(|b| *b == b';')
                    .next()
                    .and_then(int_from_hex_bytes)
                    .ok_or_else(|| incomplete_read(used))?;
                if left < isize::MIN as i128 {
                    return Err(FeedError::new(
                        "OverflowError",
                        "cannot fit 'int' into an index-sized integer",
                    ));
                }
                if left < -1 {
                    return Err(FeedError::new(
                        "ValueError",
                        "read length must be non-negative or -1",
                    ));
                }
                if left == -1 {
                    let tail = io::copy(input, &mut io::sink()).map_err(network_error)?;
                    return Err(incomplete_read(used.saturating_add(tail as usize)));
                }
                if left == 0 {
                    discard_trailer(input)?;
                    break;
                }
            }
            let amount = left.min((block.len() - used) as i128) as usize;
            input
                .read_exact(&mut block[used..used + amount])
                .map_err(read_error)?;
            used += amount;
            left -= amount as i128;
        }
        if used > limit - result.len() {
            return Err(FeedError::new("ValueError", "peer reply too large"));
        }
        result.extend_from_slice(&block[..used]);
        if used < block.len() {
            return Ok(result);
        }
    }
}

// CPython 3.13, Lib/http/client.py: def begin(self)
pub fn control_response(stream: impl Read, limit: usize) -> FeedResult<(u16, Vec<u8>)> {
    let mut reader = BufReader::new(stream);
    let mut interim = 0;
    let status = loop {
        let raw = line(&mut reader, "status line")?;
        if raw.is_empty() {
            return Err(FeedError::new(
                "RemoteDisconnected",
                "Remote end closed connection without response",
            ));
        }
        let (version, status) = parse_status(&raw).ok_or_else(|| {
            FeedError::new(
                "BadStatusLine",
                raw.iter().map(|b| char::from(*b)).collect::<String>(),
            )
        })?;
        if status == 100 {
            headers(&mut reader)?;
            interim += 1;
            if interim == 100 {
                return Err(FeedError::new(
                    "HTTPException",
                    "got more than 100 interim responses",
                ));
            }
            continue;
        }
        if version != "HTTP/0.9" && !version.starts_with("HTTP/1.") {
            return Err(FeedError::new("UnknownProtocol", version));
        }
        break status as u16;
    };
    let fields = parse_headers(&headers(&mut reader)?);
    let header = |name: &str| {
        fields
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    if header("transfer-encoding").is_some_and(|s| s.eq_ignore_ascii_case("chunked")) {
        return Ok((status, chunked(&mut reader, limit)?));
    }
    let length = if matches!(status, 100..=199 | 204 | 304) {
        Some(0)
    } else {
        header("content-length")
            .and_then(int_from_str)
            .and_then(|n| usize::try_from(n).ok())
    };
    let amount = crate::peer_link::client::body_amount(length.unwrap_or(usize::MAX), limit);
    let mut body = Vec::new();
    reader
        .take(amount)
        .read_to_end(&mut body)
        .map_err(network_error)?;
    if body.len() > limit {
        return Err(FeedError::new("ValueError", "peer reply too large"));
    }
    if length.is_some_and(|n| body.len() < n) {
        return Err(incomplete_read(body.len()));
    }
    Ok((status, body))
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline=FETCH_DEADLINE, *, connection=None, keep_alive=False)
pub(super) fn get(request: ControlRequest<'_>) -> FeedResult<(u16, Vec<u8>)> {
    let path = request.path;
    if !path.is_ascii() || path.bytes().any(|b| b <= 32 || b == 127) {
        return Err(FeedError::new("InvalidURL", "invalid control path"));
    }
    let timeout = Duration::try_from_secs_f64(request.deadline)
        .map_err(|_| FeedError::new("ValueError", "Timeout value out of range"))?;
    if timeout.is_zero() {
        return Err(network_error(ErrorKind::TimedOut.into()));
    }
    let deadline = crate::peer_link::client::socket_deadline(timeout)
        .map_err(|e| FeedError::new("OverflowError", e.message))?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, request.port));
    let mut conn = TimedStream {
        stream: TcpStream::connect_timeout(&address, timeout).map_err(network_error)?,
        deadline,
    };
    let host = if request.port == 80 {
        "127.0.0.1".into()
    } else {
        address.to_string()
    };
    let mut text = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nAccept-Encoding: identity\r\n");
    for (key, value) in request.headers {
        text.push_str(&format!("{key}: {value}\r\n"));
    }
    text.push_str("Connection: close\r\n\r\n");
    conn.write_all(text.as_bytes()).map_err(network_error)?;
    let response = control_response(conn, request.limit);
    if Instant::now() >= deadline {
        return Err(network_error(ErrorKind::TimedOut.into()));
    }
    response
}
