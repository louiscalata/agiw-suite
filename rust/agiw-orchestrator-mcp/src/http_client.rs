use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

pub const MAX_LINE: usize = 65536;
pub const MAX_HEADERS: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

struct Reader {
    stream: TcpStream,
    buffer: Vec<u8>,
    closed: bool,
}

impl Reader {
    // CPython 3.13, Lib/socket.py: SocketIO.readinto(b) with socket.settimeout(timeout)
    fn fill(&mut self) -> Option<bool> {
        if self.closed {
            return Some(false);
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
            Err(_) => None,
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
        (*byte == b'\n' && !matches!(next, Some(b' ' | b'\t'))) || (*byte == b'\r' && !matches!(next, Some(b' ' | b'\t' | b'\n')))
    })
}

// CPython 3.13, Lib/socket.py: def create_connection(address, timeout=..., source_address=None, *, all_errors=False)
fn connect(host: &str, port: u16, timeout: Duration) -> Option<TcpStream> {
    let addresses: Vec<SocketAddr> = (host, port).to_socket_addrs().ok()?.collect();
    for address in addresses {
        if let Ok(stream) = TcpStream::connect_timeout(&address, timeout) {
            return Some(stream);
        }
    }
    None
}

// CPython 3.13, Lib/http/client.py: def parse_headers(fp, _class=HTTPMessage)
fn headers(reader: &mut Reader) -> Option<Vec<(String, String)>> {
    let mut answer = Vec::new();
    loop {
        let line = reader.line()?;
        if matches!(line.as_slice(), b"\r\n" | b"\n" | b"") {
            return Some(answer);
        }
        if answer.len() >= MAX_HEADERS {
            return None;
        }
        let text: String = line.iter().map(|b| char::from(*b)).collect();
        if let Some((name, value)) = text.split_once(':') {
            answer.push((name.to_ascii_lowercase(), value.trim_matches(|c: char| c == ' ' || c == '\t' || c == '\r' || c == '\n').to_string()));
        }
    }
}

// CPython 3.13, Lib/http/client.py: def _read_chunked(self, amt=None)
fn chunked(reader: &mut Reader, limit: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while body.len() < limit {
        let line = reader.line()?;
        let text = String::from_utf8_lossy(&line);
        let size_text = text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).ok()?;
        if size == 0 {
            return Some(body);
        }
        let take = size.min(limit - body.len());
        body.extend(reader.exact(take)?);
        if take < size {
            return Some(body);
        }
        reader.exact(2)?;
    }
    Some(body)
}

// CPython 3.13, Lib/urllib/request.py: OpenerDirector.open(fullurl, data=None, timeout) then HTTPResponse.read(amt)
pub fn get(host: &str, host_header: &str, port: u16, path: &str, headers_out: &[(&str, &str)], timeout: Duration, limit: usize) -> Option<Response> {
    let mut stream = connect(host, port, timeout)?;
    stream.set_read_timeout(Some(timeout)).expect("set_read_timeout");
    stream.set_write_timeout(Some(timeout)).expect("set_write_timeout");
    let mut request = format!("GET {path} HTTP/1.1\r\nAccept-Encoding: identity\r\nHost: {host_header}\r\nUser-Agent: Python-urllib/3.13\r\n");
    for (name, value) in headers_out {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("Connection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).ok()?;
    let mut reader = Reader { stream, buffer: Vec::new(), closed: false };
    let (status, response_headers) = loop {
        let line = reader.line()?;
        let text: String = line.iter().map(|b| char::from(*b)).collect();
        let mut words = text.trim_end_matches(['\r', '\n']).splitn(3, ' ');
        let version = words.next().unwrap_or("");
        let code = words.next().unwrap_or("");
        if !version.starts_with("HTTP/") || code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let status: u16 = code.parse().expect("three digits");
        if status < 100 {
            return None;
        }
        let parsed = headers(&mut reader)?;
        if status != 100 {
            break (status, parsed);
        }
    };
    if status != 200 {
        return Some(Response { status, body: Vec::new() });
    }
    let header = |name: &str| response_headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
    let body = if header("transfer-encoding").is_some_and(|value| value.eq_ignore_ascii_case("chunked")) {
        chunked(&mut reader, limit)?
    } else {
        match header("content-length").and_then(|value| value.parse::<usize>().ok()) {
            Some(length) => reader.exact(length.min(limit))?,
            None => reader.up_to(limit)?,
        }
    };
    Some(Response { status, body })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn serve(raw: &'static [u8]) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0u8; 4096];
            drop(stream.read(&mut request));
            stream.write_all(raw).expect("respond");
        });
        port
    }

    fn fetch(raw: &'static [u8]) -> Option<Response> {
        let port = serve(raw);
        get("127.0.0.1", &format!("127.0.0.1:{port}"), port, "/v1/ready", &[], Duration::from_secs(3), 65537)
    }

    #[test]
    fn bodies() {
        assert_eq!(fetch(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\n{}").expect("ok").body, b"{}");
        assert_eq!(fetch(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n1;x\r\n}\r\n0\r\n\r\n").expect("ok").body, b"{}");
        assert_eq!(fetch(b"HTTP/1.1 200 OK\r\n\r\n{}").expect("ok").body, b"{}");
        assert_eq!(fetch(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{}"), None);
        assert_eq!(fetch(b"HTTP/1.1 302 Found\r\nLocation: /\r\n\r\n").expect("ok").status, 302);
        assert_eq!(fetch(b"garbage\r\n\r\n"), None);
    }

    #[test]
    fn header_values() {
        assert!(illegal_header_value(b"a\nb"));
        assert!(!illegal_header_value(b"a\n b"));
        assert!(illegal_header_value(b"a\rb"));
        assert!(!illegal_header_value(b"a\r\n\tb"));
    }
}
