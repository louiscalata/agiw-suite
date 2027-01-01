use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

pub const MAX_LINE: usize = 65536;
pub const MAX_HEADERS: usize = 100;
pub(crate) const MAX_INTERIM_RESPONSES: usize = 100;
// CPython 3.13 accepts 99 interim 100 Continue replies before the final response.
const MAX_CONTINUE: usize = 99;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

struct Reader {
    stream: TcpStream,
    failure: ErrorKind,
    deadline: Option<Instant>,
    buffer: Vec<u8>,
    closed: bool,
}

impl Reader {
    fn new(stream: TcpStream, deadline: Option<Instant>) -> Self {
        Self {
            stream,
            failure: ErrorKind::InvalidData,
            deadline,
            buffer: Vec::new(),
            closed: false,
        }
    }

    // CPython 3.13, Lib/socket.py: SocketIO.readinto(b) with socket.settimeout(timeout)
    fn fill(&mut self) -> Option<bool> {
        if self.closed {
            return Some(false);
        }
        if let Some(deadline) = self.deadline {
            self.stream
                .set_read_timeout(Some(deadline.checked_duration_since(Instant::now())?))
                .inspect_err(|error| self.failure = error.kind())
                .ok()?;
        }
        let mut chunk = [0u8; 8192];
        match self.stream.read(&mut chunk) {
            Ok(0) => {
                self.closed = true;
                Some(false)
            }
            Ok(count) => {
                self.buffer.extend_from_slice(&chunk[..count]);
                Some(true)
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => Some(true),
            Err(error) => {
                self.failure = error.kind();
                None
            }
        }
    }

    // CPython 3.13, Lib/http/client.py: def _read_status(self) readline(_MAXLINE + 1)
    fn line(&mut self) -> Option<Vec<u8>> {
        loop {
            if let Some(at) = self.buffer.iter().position(|b| *b == b'\n') {
                if at + 1 > MAX_LINE {
                    return None;
                }
                let rest = self.buffer.split_off(at + 1);
                return Some(std::mem::replace(&mut self.buffer, rest));
            }
            if self.buffer.len() > MAX_LINE {
                return None;
            }
            if !self.fill()? {
                return Some(std::mem::take(&mut self.buffer));
            }
        }
    }

    // CPython 3.13, Lib/http/client.py: def _safe_read(self, amt)
    fn exact(&mut self, amount: usize) -> Option<Vec<u8>> {
        while self.buffer.len() < amount {
            if !self.fill()? {
                return None;
            }
        }
        let rest = self.buffer.split_off(amount);
        Some(std::mem::replace(&mut self.buffer, rest))
    }

    // CPython 3.13, Lib/http/client.py: def _safe_read(self, amt) reading until close
    fn up_to(&mut self, amount: usize) -> Option<Vec<u8>> {
        while self.buffer.len() < amount && self.fill()? {}
        let take = amount.min(self.buffer.len());
        let rest = self.buffer.split_off(take);
        Some(std::mem::replace(&mut self.buffer, rest))
    }
}

// CPython 3.13, Lib/http/client.py: _is_illegal_header_value = re.compile(rb'\n(?![ \t])|\r(?![ \t\n])').search
pub fn illegal_header_value(value: &[u8]) -> bool {
    value.iter().enumerate().any(|(at, byte)| {
        let next = value.get(at + 1).copied();
        (*byte == b'\n' && !matches!(next, Some(b' ' | b'\t')))
            || (*byte == b'\r' && !matches!(next, Some(b' ' | b'\t' | b'\n')))
    })
}

// CPython 3.13, Lib/socket.py: def create_connection(address, timeout=..., source_address=None, *, all_errors=False)
fn connect(
    host: &str,
    port: u16,
    timeout: impl Fn() -> std::io::Result<Duration>,
) -> std::io::Result<TcpStream> {
    let host = if cfg!(target_os = "macos") && host.is_empty() {
        "localhost"
    } else {
        host
    };
    let addresses: Vec<SocketAddr> = (host, port).to_socket_addrs()?.collect();
    let mut last = std::io::Error::other("getaddrinfo returns an empty list");
    for address in addresses {
        match TcpStream::connect_timeout(&address, timeout()?) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(last)
}

// CPython 3.13, Lib/http/client.py: def _read_headers(fp)
fn read_headers(reader: &mut Reader) -> Option<Vec<u8>> {
    let mut joined = Vec::new();
    let mut count = 0usize;
    loop {
        let line = reader.line()?;
        let end = matches!(line.as_slice(), b"\r\n" | b"\n" | b"");
        joined.extend_from_slice(&line);
        count += 1;
        if count > MAX_HEADERS {
            return None;
        }
        if end {
            return Some(joined);
        }
    }
}

// CPython 3.13, Lib/email/feedparser.py: class BufferedSubFile NLCRE_crack = re.compile(r'(\r\n|\r|\n)')
fn crack_lines(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut at = 0usize;
    while at < bytes.len() {
        let end = match bytes[at] {
            b'\r' if bytes.get(at + 1) == Some(&b'\n') => at + 2,
            b'\r' | b'\n' => at + 1,
            _ => {
                at += 1;
                continue;
            }
        };
        lines.push(&text[start..end]);
        start = end;
        at = end;
    }
    if start < bytes.len() {
        lines.push(&text[start..]);
    }
    lines
}

// CPython 3.13, Lib/email/feedparser.py: headerRE = re.compile(r'^(From |[\041-\071\073-\176]*:|[\t ])')
fn header_line(line: &str) -> bool {
    if line.starts_with("From ") || line.starts_with(['\t', ' ']) {
        return true;
    }
    line.chars()
        .find(|c| !matches!(*c, '\u{21}'..='\u{39}' | '\u{3b}'..='\u{7e}'))
        == Some(':')
}

// CPython 3.13, Lib/email/_policybase.py: Compat32.header_source_parse(self, sourcelines)
fn header_source_parse(lines: &[&str]) -> (String, String) {
    let (name, value) = lines[0].split_once(':').expect("header line has a colon");
    let value = std::iter::once(value)
        .chain(lines[1..].iter().copied())
        .collect::<String>();
    (
        name.to_string(),
        value
            .trim_start_matches([' ', '\t', '\r', '\n'])
            .trim_end_matches(['\r', '\n'])
            .to_string(),
    )
}

// CPython 3.13, Lib/email/feedparser.py: def _parse_headers(self, lines) after def _parsegen(self) header loop
pub fn parse_headers(raw: &[u8]) -> Vec<(String, String)> {
    let text: String = raw.iter().map(|b| char::from(*b)).collect();
    let lines: Vec<&str> = crack_lines(&text)
        .into_iter()
        .take_while(|line| header_line(line))
        .collect();
    let mut answer = Vec::new();
    let mut pending: Vec<&str> = Vec::new();
    for (lineno, line) in lines.iter().enumerate() {
        if line.starts_with([' ', '\t']) {
            if !pending.is_empty() {
                pending.push(line);
            }
            continue;
        }
        if !pending.is_empty() {
            answer.push(header_source_parse(&pending));
            pending.clear();
        }
        if line.starts_with("From ") {
            if lineno != 0 && lineno == lines.len() - 1 {
                return answer;
            }
            continue;
        }
        if !line.starts_with(':') {
            pending.push(line);
        }
    }
    if !pending.is_empty() {
        answer.push(header_source_parse(&pending));
    }
    answer
}

// CPython 3.13, Lib/email/message.py: def get(self, name, failobj=None)
fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.to_ascii_lowercase() == name)
        .map(|(_, value)| value.as_str())
}

// CPython 3.13, Objects/bytes_methods.c: PyObject *_Py_bytes_strip(const char *s, Py_ssize_t len) with Py_ISSPACE
pub fn bytes_strip(bytes: &[u8]) -> &[u8] {
    let space = |b: &u8| matches!(*b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0b' | b'\x0c');
    let start = bytes.iter().position(|b| !space(b)).unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !space(b))
        .map_or(start, |at| at + 1);
    &bytes[start..end]
}

// CPython 3.13, Objects/longobject.c: PyObject *_PyLong_FromBytes(const char *s, Py_ssize_t len, int base) with base 16
pub(crate) fn int_from_hex_bytes(line: &[u8]) -> Option<i128> {
    let body = bytes_strip(line);
    let (negative, rest) = match body.first() {
        Some(b'-') => (true, &body[1..]),
        Some(b'+') => (false, &body[1..]),
        _ => (false, body),
    };
    let (digits, mut previous_underscore) = match rest {
        [b'0', b'x' | b'X', tail @ ..] => (tail, false),
        _ => (rest, true),
    };
    let mut value: i128 = 0;
    let mut count = 0usize;
    for byte in digits {
        if *byte == b'_' {
            if previous_underscore {
                return None;
            }
            previous_underscore = true;
            continue;
        }
        let digit = char::from(*byte).to_digit(16)?;
        previous_underscore = false;
        count += 1;
        value = value.saturating_mul(16).saturating_add(i128::from(digit));
    }
    if count == 0 || previous_underscore {
        return None;
    }
    Some(if negative { -value } else { value })
}

// CPython 3.13, Lib/http/client.py: def _read_chunked(self, amt=None)
fn chunked(reader: &mut Reader, limit: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    let mut amount = limit as i128;
    let mut first = true;
    loop {
        if !first {
            reader.exact(2)?;
        }
        first = false;
        let line = reader.line()?;
        let size_text = line
            .split(|b| *b == b';')
            .next()
            .expect("split yields one part");
        let size = int_from_hex_bytes(size_text)?;
        if size == 0 {
            for _ in 0..=MAX_HEADERS {
                let trailer = reader.line()?;
                if matches!(trailer.as_slice(), b"\r\n" | b"\n" | b"") {
                    return Some(body);
                }
            }
            return None;
        }
        if size < 0 {
            return None;
        }
        if amount <= size {
            body.extend(reader.exact(usize::try_from(amount).expect("amount fits"))?);
            return Some(body);
        }
        body.extend(reader.exact(usize::try_from(size).expect("size below amount"))?);
        amount -= size;
    }
}

// CPython 3.13, Lib/http/client.py: def _read_status(self)
fn read_status(reader: &mut Reader) -> Option<(String, i128)> {
    let line = reader.line()?;
    if line.is_empty() {
        reader.failure = ErrorKind::UnexpectedEof;
    }
    parse_status(&line)
}

// CPython 3.13, Lib/http/client.py: def _read_status(self)
pub(crate) fn parse_status(line: &[u8]) -> Option<(String, i128)> {
    let text: String = line.iter().map(|b| char::from(*b)).collect();
    let mut words = text
        .split(crate::python_str::isspace)
        .filter(|word| !word.is_empty());
    let version = words.next()?.to_string();
    let status = crate::python_str::int_from_str(words.next()?)?;
    if !version.starts_with("HTTP/") || !(100..=999).contains(&status) {
        return None;
    }
    Some((version, status))
}

// CPython 3.13, Lib/urllib/request.py: OpenerDirector.open(fullurl, data=None, timeout) then HTTPResponse.read(amt)
pub fn get(
    host: &str,
    host_header: &str,
    port: u16,
    path: &str,
    headers_out: &[(&str, &[u8])],
    timeout: Duration,
    limit: usize,
) -> Option<Response> {
    get_with(timeout, limit, |deadline| {
        let stream = connect(host, port, || {
            deadline
                .checked_duration_since(Instant::now())
                .ok_or(ErrorKind::TimedOut.into())
        })?;
        let mut timed = crate::inference_collect::TimedStream { stream, deadline };
        timed.write_all(&get_request(host_header, path, headers_out))?;
        Ok(timed.stream)
    })
}

pub fn get_with(
    timeout: Duration,
    limit: usize,
    send: impl FnOnce(Instant) -> std::io::Result<TcpStream>,
) -> Option<Response> {
    let deadline = Instant::now().checked_add(timeout)?;
    let stream = send(deadline).ok()?;
    let mut reader = Reader::new(stream, Some(deadline));
    let response = parse_response(&mut reader, limit, Some(timeout), |status, _| status == 200)?;
    (Instant::now() < deadline).then_some(response)
}

// CPython 3.13, Lib/urllib/request.py: def do_open(self, http_class, req, **http_conn_args)
pub(crate) fn send_get(
    host: &str,
    host_header: &str,
    port: u16,
    path: &str,
    headers_out: &[(&str, &[u8])],
    timeout: Duration,
) -> std::io::Result<TcpStream> {
    let mut stream = connect(host, port, || Ok(timeout))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(&get_request(host_header, path, headers_out))?;
    Ok(stream)
}

fn get_request(host_header: &str, path: &str, headers_out: &[(&str, &[u8])]) -> Vec<u8> {
    let mut request = format!("GET {path} HTTP/1.1\r\nAccept-Encoding: identity\r\nHost: {host_header}\r\nUser-Agent: Python-urllib/3.13\r\n").into_bytes();
    for (name, value) in headers_out {
        request.extend_from_slice(name.as_bytes());
        request.extend_from_slice(b": ");
        request.extend_from_slice(value);
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"Connection: close\r\n\r\n");
    request
}

// telemetry.py: def _bounded_http(endpoint=None)
pub(crate) fn read_response(
    stream: TcpStream,
    limit: usize,
    deadline: Option<Instant>,
) -> Result<Response, ErrorKind> {
    read_response_if(stream, limit, deadline, |status, _| status == 200)
}

// fleet_repo_patch.py: def _chat_reply(opener, endpoint, prompt, timeout, last)
pub(crate) fn read_response_if(
    stream: TcpStream,
    limit: usize,
    deadline: Option<Instant>,
    read_body: impl FnOnce(u16, &[(String, String)]) -> bool,
) -> Result<Response, ErrorKind> {
    let mut reader = Reader::new(stream, deadline);
    parse_response(&mut reader, limit, None, read_body).ok_or(reader.failure)
}

// CPython 3.13, Lib/http/client.py: def begin(self)
fn parse_response(
    reader: &mut Reader,
    limit: usize,
    continue_timeout: Option<Duration>,
    read_body: impl FnOnce(u16, &[(String, String)]) -> bool,
) -> Option<Response> {
    let started = Instant::now();
    let mut continues = 0;
    let (version, status) = loop {
        let (version, status) = read_status(reader)?;
        if status != 100 {
            break (version, status);
        }
        continues += 1;
        if continue_timeout
            .is_some_and(|timeout| continues > MAX_CONTINUE || started.elapsed() > timeout)
        {
            return None;
        }
        read_headers(reader)?;
        if continues == MAX_INTERIM_RESPONSES {
            return None;
        }
    };
    if !(version == "HTTP/1.0" || version == "HTTP/0.9" || version.starts_with("HTTP/1.")) {
        return None;
    }
    let response_headers = parse_headers(&read_headers(reader)?);
    let status = u16::try_from(status).expect("status below 1000");
    if !read_body(status, &response_headers) {
        return Some(Response {
            status,
            body: Vec::new(),
        });
    }
    let encoding = header(&response_headers, "transfer-encoding").filter(|value| !value.is_empty());
    let body = if encoding.is_some_and(|value| value.eq_ignore_ascii_case("chunked")) {
        chunked(reader, limit)?
    } else {
        let length = header(&response_headers, "content-length")
            .filter(|value| !value.is_empty())
            .and_then(crate::python_str::int_from_str)
            .filter(|length| *length >= 0);
        let amount = length.map_or(limit, |length| {
            usize::try_from(length).unwrap_or(usize::MAX).min(limit)
        });
        reader.up_to(amount)?
    };
    Some(Response { status, body })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn serve(raw: &[u8]) -> u16 {
        let raw = raw.to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0u8; 4096];
            drop(stream.read(&mut request));
            stream.write_all(&raw).expect("respond");
        });
        port
    }

    fn fetch(raw: &[u8]) -> Option<Response> {
        let port = serve(raw);
        get(
            "127.0.0.1",
            &format!("127.0.0.1:{port}"),
            port,
            "/v1/ready",
            &[],
            Duration::from_secs(3),
            65537,
        )
    }

    #[test]
    fn bodies() {
        assert_eq!(
            fetch(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .expect("ok")
                .body,
            b"{}"
        );
        assert_eq!(fetch(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n1;x\r\n}\r\n0\r\n\r\n").expect("ok").body, b"{}");
        assert_eq!(fetch(b"HTTP/1.1 200 OK\r\n\r\n{}").expect("ok").body, b"{}");
        assert_eq!(
            fetch(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{}")
                .expect("ok")
                .body,
            b"{}"
        );
        assert_eq!(
            fetch(b"HTTP/1.1 302 Found\r\nLocation: /\r\n\r\n")
                .expect("ok")
                .status,
            302
        );
        assert_eq!(fetch(b"garbage\r\n\r\n"), None);
        let interim = "HTTP/1.1 100 Continue\r\n\r\n";
        for count in [1, 8, 9, 99] {
            let wire = interim.repeat(count) + "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
            let body = fetch(wire.as_bytes()).expect("continue").body;
            assert_eq!(body, b"{}", "{count}");
        }
        let flood = interim.repeat(100) + "HTTP/1.1 200 OK\r\n\r\n";
        assert_eq!(fetch(flood.as_bytes()), None);
    }

    #[test]
    fn header_values() {
        assert!(illegal_header_value(b"a\nb"));
        assert!(!illegal_header_value(b"a\n b"));
        assert!(illegal_header_value(b"a\rb"));
        assert!(!illegal_header_value(b"a\r\n\tb"));
    }
}
