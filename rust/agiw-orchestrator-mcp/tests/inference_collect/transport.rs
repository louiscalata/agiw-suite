use agiw_orchestrator_mcp::inference_collect::{
    loopback_get_with, strict_chunked_read, ProbeError,
};
use agiw_orchestrator_mcp::json::{self, Value, DUMPS_COMPACT};
use std::cell::Cell;
use std::io::{self, Read, Write};
use Value::{Array, Bool, Float, Null};

const TRANSPORT: &str = r#"
import io, json, sys, types
sys.path.insert(0, sys.argv[1])
import inference_collect as c

class Socket:
    def sendall(self, data):
        sent.extend(data)
    def makefile(self, mode):
        return io.BufferedReader(io.BytesIO(wire))
    def close(self):
        pass

class Timer:
    def __init__(self, delay, expire):
        self.expire = expire
    def start(self):
        if stage == 'expire':
            self.expire()
    def cancel(self):
        pass
    def join(self):
        pass

def connect(self):
    if stage == 'refused':
        raise ConnectionRefusedError
    if stage == 'timeout':
        raise TimeoutError
    if stage == 'reset':
        raise ConnectionResetError
    self.sock = Socket()
    self.sock.shutdown = lambda how: None

c.http.client.HTTPConnection.connect = connect
c.threading = types.SimpleNamespace(Timer=Timer, Event=c.threading.Event)
for line in sys.stdin:
    url, raw, limit, strict, stage = json.loads(line)
    wire = raw.encode('latin1')
    sent = bytearray()
    clock = iter([0, 1 if stage == 'connect' else 0.125, 1 if stage == 'body' else 0.25, 0.375])
    c.time = types.SimpleNamespace(monotonic=lambda: next(clock, 1))
    try:
        if url is None:
            response = types.SimpleNamespace(fp=io.BytesIO(wire))
            result = c._strict_chunked_read(response, limit).decode('latin1')
        else:
            result = c.loopback_get(url, timeout=1.0, limit=limit, strict=strict)
    except Exception as exc:
        result = [type(exc).__name__.upper(), str(exc)]
    print(json.dumps([result, sent.decode('ascii')], separators=(',', ':')))
"#;

struct Socket<'a> {
    wire: &'a [u8],
    sent: &'a mut Vec<u8>,
}

impl Read for Socket<'_> {
    // inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.wire.read(buf)
    }
}

impl Write for Socket<'_> {
    // inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.sent.write(buf)
    }

    // inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Cases {
    requests: String,
    answers: Vec<String>,
}

impl Cases {
    // inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
    fn add(&mut self, url: Option<&str>, wire: &[u8], limit: usize, strict: bool, stage: &str) {
        let latin1 = |data: &[u8]| Value::String(data.iter().copied().map(char::from).collect());
        let fields = Array(vec![
            url.map_or(Null, Value::string),
            latin1(wire),
            Value::integer(limit as i128),
            Bool(strict),
            Value::string(stage),
        ]);
        self.requests.push_str(&json::dumps(&fields, DUMPS_COMPACT));
        self.requests.push('\n');
        let mut sent = Vec::new();
        let result = if let Some(url) = url {
            let clock = Cell::new(0);
            loopback_get_with(
                url,
                1.0,
                limit,
                strict,
                |_, _| match stage {
                    "refused" => Err(io::ErrorKind::ConnectionRefused.into()),
                    "timeout" => Err(io::ErrorKind::TimedOut.into()),
                    "reset" => Err(io::ErrorKind::ConnectionReset.into()),
                    _ => Ok(Socket {
                        wire,
                        sent: &mut sent,
                    }),
                },
                || match (clock.replace(clock.get() + 1), stage) {
                    (1, "connect") | (2, "expire" | "body") => 1.0,
                    (i, _) => f64::from(i) * 0.125,
                },
            )
            .map(|(status, body, elapsed)| {
                Array(vec![
                    Value::integer(status.into()),
                    Value::string(body),
                    Float(elapsed),
                ])
            })
        } else {
            strict_chunked_read(&mut std::io::Cursor::new(wire), limit).map(|body| latin1(&body))
        };
        let value = result.unwrap_or_else(|ProbeError { code, message }| {
            Array(vec![Value::string(code), Value::string(message)])
        });
        self.answers.push(json::dumps(
            &Array(vec![value, latin1(&sent)]),
            DUMPS_COMPACT,
        ));
    }

    // inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
    fn check(self, count: usize) {
        assert_eq!(self.answers.len(), count);
        let output = super::oracle(TRANSPORT, &self.requests);
        assert_eq!(output.lines().count(), count);
        for ((case, rust), python) in self.requests.lines().zip(self.answers).zip(output.lines()) {
            assert_eq!(rust, python, "{case:.240}");
        }
    }
}

#[test]
// inference_collect.py: def _strict_chunked_read(response, limit)
fn strict_chunked_read_parity() {
    let (mut rng, count) = super::corpus();
    let mut cases = Cases::default();
    for wire in [
        "0\r\n\r\n",
        "0\n\n",
        "2\r\nhi\r\n0\r\n",
        "1\r\nx\r\n0\r\nY: z\r\n\r\n",
        "1\r\nx\r\n0\r\nY\r\n\r\n",
        "2;tag\r\nhi\r\n00\r\n\r\n",
        "1;\t\r\nx\r\n0\r\n\r\n",
        "1\r\nx..\r\n",
        "3\r\nhi",
        "x\r\n",
        " 1\r\n",
        "FFFFFFFFFFFFFFFF\r\n",
        "00000000000000000\r\n",
        "0\r\nNo colon\r\n\r\n",
        "0\r\nX:foo\r\n",
        "0\r\nx:y\n\n",
    ] {
        cases.add(None, wire.as_bytes(), 4, true, "");
    }
    for n in [8188, 8189] {
        let wire = format!("0;{}\r\n\r\n", "X".repeat(n));
        cases.add(None, wire.as_bytes(), 0, true, "");
    }
    for n in [8186, 8187] {
        let wire = format!(
            "0\r\n{}Y:{}\r\n\r\n",
            format!("X:{}\r\n", "a".repeat(8188)).repeat(7),
            "b".repeat(n)
        );
        cases.add(None, wire.as_bytes(), 0, true, "");
    }
    for _ in 0..count {
        let mut wire = Vec::new();
        for _ in 0..rng.below(5) {
            let n = 1 + rng.below(24);
            wire.extend_from_slice(format!("{n:x};ext\r\n").as_bytes());
            wire.extend((0..n).map(|_| rng.next_u64() as u8));
            wire.extend_from_slice(b"\r\n");
        }
        wire.extend_from_slice(b"0\r\nX-A: 1\r\n\r\n");
        let index = rng.below(wire.len());
        match rng.below(4) {
            0 => wire.truncate(index),
            1 => wire[index] = rng.next_u64() as u8,
            _ => {}
        }
        cases.add(None, &wire, rng.below(65), true, "");
    }
    cases.check(count + 20);
}

#[test]
// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
fn loopback_get_parity() {
    const URL: &str = "http://127.0.0.1:43210/v1/models";
    const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
    let (mut rng, count) = super::corpus();
    let mut cases = Cases::default();
    for stage in ["refused", "timeout", "reset", "connect", "body", "expire"] {
        cases.add(Some(URL), OK, 32, true, stage);
    }
    for url in [
        "http://localhost:443",
        "http://[::1]:99/",
        "https://127.0.0.1:80/",
        "http://127.0.0.1",
        "http://127.0.0.1:80",
        "http://127.0.0.1:88888",
        "http://127.0.0.1:bad",
        "http://[oops",
        "http://[v]",
        "http://[bad]",
        "http://[127.0.0.1]:88",
        "http://example：7/",
        "http://user@127.0.0.1:80",
        "http://:pwd@127.0.0.1:80",
        "http://@127.0.0.1:80",
        "http://:@127.0.0.1:80",
        "http://127.0.0.1:80/?k",
        "http://127.0.0.1:80/#k",
        "http://127.0.0.1:80/é",
        "http://127.0.0.1:80/三🍃",
        "http://127.0.0.1:80/ x",
        " HTTP://127.0.0.1:00007//any",
    ] {
        cases.add(Some(url), OK, 2, true, "");
    }
    for strict in [false, true] {
        for response in [
            "bad\r\n\r\n", "HTTP/1.0 503 Oops\r\n\r\ntext", "HTTP/0.9 404 x\nContent-Length: 3\n\nxyz",
            "HTTP/1.1 204 x\r\nContent-Length: 2\r\n\r\n{}", "HTTP/1.1 302 x\r\nLocation: /test\r\n\r\nnext",
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\n0\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n-2\r\nx",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n-1234567890ABCDEF01\r\nx",
            "HTTP/1.1 200 OK\r\nContent-Length: 1\x1c\r\n\r\nxy",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 3\r\n\r\n4\r\nabcd\r\n0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\nx",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\nxx",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx",
            "HTTP/1.1 200 OK\r\nContent-Length: +1\r\n\r\nabc",
            "HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999\r\n\r\nx",
        ] {
            cases.add(Some(URL), response.as_bytes(), 3, strict, "");
        }
        cases.add(
            Some(URL),
            b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n\xff",
            2,
            strict,
            "",
        );
        cases.add(
            Some(URL),
            format!("HTTP/1.1 200 OK\r\n{}\r\n", "X: 1\r\n".repeat(100)).as_bytes(),
            3,
            strict,
            "",
        );
    }
    for _ in 0..count {
        let strict = rng.below(2) == 0;
        let status = rng.choice(&[200, 200, 200, 404, 304, 201, 500, 99]);
        let mut wire = format!("HTTP/1.1 {status} Status\r\n");
        for _ in 0..rng.below(4) {
            wire.push_str(rng.choice(&[
                "Content-Length: 1\r\n",
                "Content-Length: 4\r\n",
                "content-length: -1\r\n",
                "Content-length: 00\r\n",
                "Transfer-Encoding: Chunked\r\n",
                "Transfer-Encoding: chunked \r\n",
                "Transfer-Encoding: identity\r\n",
                "Ignored: header\r\n",
            ]));
        }
        wire.push_str("\r\n");
        wire.push_str(rng.choice(&[
            "",
            "abcd",
            "0\r\n\r\n",
            "1\r\nx\r\n0\r\n\r\n",
            "2\r\nab!!0\r\n\r\n",
            "9\r\n123",
            "ff",
            "é€",
            "é\r\n",
        ]));
        let mut wire = wire.into_bytes();
        if rng.below(4) == 0 {
            let i = rng.below(wire.len());
            wire[i] = rng.next_u64() as u8;
        }
        cases.add(Some(URL), &wire, rng.below(12), strict, "");
    }
    cases.check(count + 66);
}

#[test]
// CPython 3.13, Lib/http/client.py: def _encode_request(self, request)
fn request_ascii_matches_python() {
    let (mut rng, count) = super::corpus();
    let mut paths = vec![
        json::PyStr::from("/ascii"),
        json::PyStr::from("/\u{d7ff}\u{10f800}"),
        [0xd800, 0x61].into_iter().collect(),
        [0x2f, 0xd800, 0xdfef].into_iter().collect(),
        [0x61, 0xdc80, 0xdfff, 0x62].into_iter().collect(),
        [0x61, 0x1f600].into_iter().collect(),
    ];
    for _ in 0..count {
        let len = 1 + rng.below(20);
        paths.push(
            (0..len)
                .map(|_| {
                    *rng.choice(&[0x2fu32, 0x61, 0x62, 0xd7ff, 0x10ffff, 0xd800, 0xdfef, 0xff])
                })
                .collect(),
        );
    }
    let mut input = String::new();
    let mut expected = String::new();
    for path in paths {
        let points = Array(
            path.codepoints()
                .map(|c| Value::integer(c.into()))
                .collect(),
        );
        let line = json::dumps(&points, DUMPS_COMPACT);
        let result = match super::ic::check_request_ascii(&path, 4) {
            Ok(()) => Null,
            Err(error) => Array(vec![
                Value::string(error.code),
                Value::string(error.message),
            ]),
        };
        input.push_str(&line);
        input.push('\n');
        expected.push_str(&json::dumps(&result, DUMPS_COMPACT));
        expected.push('\n');
    }
    assert_eq!(
        expected,
        super::oracle(include_str!("../request_ascii.pyfragment"), &input)
    );
}
