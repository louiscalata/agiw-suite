use crate::http::{self, Connection, Settings, MAX_CONNECTIONS, THREAD_STACK};
use crate::json::{PyStr, Value};
use crate::orchestrator::{self, Orchestrator};
use crate::python_str::repr;
use std::borrow::Borrow;
use std::io::{self, ErrorKind, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub trait Tools: Send + Sync + 'static {
    // agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
    fn configure_http(&mut self) {}
    // agiw/orchestrator_mcp.py: def tool_schemas(self)
    fn tool_schemas(&self) -> Value;
    // agiw/orchestrator_mcp.py: def call_tool(self, name, arguments)
    fn call_tool(&self, name: &PyStr, arguments: &Value) -> Value;
}

impl Tools for Orchestrator {
    // agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
    fn configure_http(&mut self) {
        self.queue_dump_depth = 983;
    }

    // agiw/orchestrator_mcp.py: def tool_schemas(self)
    fn tool_schemas(&self) -> Value {
        orchestrator::tool_schemas()
    }

    // agiw/orchestrator_mcp.py: def call_tool(self, name, arguments)
    fn call_tool(&self, name: &PyStr, arguments: &Value) -> Value {
        Orchestrator::call_tool(self, name, arguments)
    }
}

pub struct HttpServer<T> {
    pub listener: TcpListener,
    settings: Arc<Settings<T>>,
    slots: Arc<AtomicUsize>,
    access_log: bool,
}

struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    // agiw/orchestrator_mcp.py: def process_request_thread(self, request, client_address)
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
pub fn startup_error(error: io::Error) -> String {
    if error.raw_os_error().is_some() {
        let class = http::socket_class(&error);
        let message = crate::mem_guard_common::os_error(&error, None, None).text();
        return format!("{class}: {message}");
    }
    if error.kind() == ErrorKind::InvalidInput {
        return format!("ValueError: {error}");
    }
    if cfg!(target_os = "macos") {
        "socket.gaierror: [Errno 8] nodename nor servname provided, or not known".into()
    } else if error.kind() == ErrorKind::AddrNotAvailable {
        "socket.gaierror: [Errno -9] Address family for hostname not supported".into()
    } else {
        "socket.gaierror: [Errno -2] Name or service not known".into()
    }
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None), def _handler_class(orchestrator, token, allow_origins)
pub fn make_http_server<T: Tools>(
    host: &str,
    port: u16,
    mut settings: Settings<T>,
) -> io::Result<HttpServer<T>> {
    if !http::is_loopback(host) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "host must be a loopback address",
        ));
    }
    if settings.token.is_empty() {
        return Err(io::Error::new(ErrorKind::InvalidInput, "token required"));
    }
    let listener = http::bind(host, port)?;
    agiw_posix_sys::server::set_backlog(&listener)?;
    settings.orchestrator.configure_http();
    Ok(HttpServer {
        listener,
        settings: Arc::new(settings),
        slots: Arc::new(AtomicUsize::new(0)),
        access_log: false,
    })
}

impl<T: Tools> HttpServer<T> {
    // agiw/orchestrator_mcp.py: def process_request(self, request, client_address)
    pub fn process_request(&self, stream: TcpStream, addr: SocketAddr) -> io::Result<()> {
        let connection = Connection {
            stream: Arc::new(stream),
            buffer: Vec::new(),
            deadline: None,
            http09: false,
            error: None,
            log_context: self.access_log.then(|| "'-' '-'".into()),
        };
        let slot = Slot(Arc::clone(&self.slots));
        if slot.0.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            return Ok(());
        }
        let settings = Arc::clone(&self.settings);
        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(move || {
                let _slot = slot;
                if let Err(error) = process_request_thread(connection, &settings) {
                    http::socket_error(addr, &error);
                }
            })?;
        Ok(())
    }

    // agiw/orchestrator_mcp.py: def main(argv=None)
    pub fn serve_forever(mut self) {
        self.access_log = true;
        loop {
            match self.listener.accept() {
                Ok((stream, addr)) => {
                    if self.process_request(stream, addr).is_err() {
                        http::handle_error(addr, "RuntimeError", "can't start new thread");
                    }
                }
                Err(error) => http::accept_backoff(&error),
            }
        }
    }
}

// agiw/orchestrator_mcp.py: def process_request_thread(self, request, client_address)
fn process_request_thread(
    mut connection: Connection<Arc<TcpStream>>,
    settings: &Settings<impl Tools>,
) -> io::Result<()> {
    connection.stream.set_nonblocking(false)?;
    let deadline = Instant::now() + http::REQUEST_DEADLINE;
    connection.deadline = Some(deadline);
    std::thread::scope(|scope| -> io::Result<()> {
        let (cancel, timer) = mpsc::channel();
        let stream = Arc::clone(&connection.stream);
        std::thread::Builder::new().spawn_scoped(scope, move || {
            let wait = deadline.saturating_duration_since(Instant::now());
            if timer.recv_timeout(wait) == Err(mpsc::RecvTimeoutError::Timeout) {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        })?;
        http::handle(&mut connection, settings, &cancel);
        Ok(())
    })?;
    if let Some(error) = connection.error.take() {
        if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
            connection.log_message("-");
        }
        return Err(error);
    }
    Ok(())
}

// CPython 3.13, Lib/http/server.py: def send_response(self, code, message=None)
pub(crate) fn response_head(status: u16, message: &str) -> String {
    let seconds = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(time) => time.as_secs() as i64,
        Err(error) => -(error.duration().as_secs() as i64),
    };
    let date = crate::civil_time::from_unix_seconds(seconds).imf_fixdate();
    format!("HTTP/1.0 {status} {message}\r\nServer: agiw-orchestrator Python/3.13.18\r\nDate: {date}\r\n")
}

impl<S: Borrow<TcpStream>> Connection<S> {
    // CPython 3.13, Lib/socketserver.py: def write(self, b)
    pub(crate) fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        let started = Instant::now();
        let limit = self.timeout()?;
        while !data.is_empty() {
            let remaining = limit.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            let mut stream = self.stream.borrow();
            stream
                .set_write_timeout(Some(remaining))
                .map_err(|error| http::timeout_error(stream, error))?;
            match stream.write(data) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(count) => data = &data[count..],
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    // agiw/orchestrator_mcp.py: def _unauthorized(self)
    pub(crate) fn unauthorized(&mut self) {
        self.send(
            401,
            b"{\"error\":\"unauthorized\"}",
            &[("WWW-Authenticate", "Bearer")],
        );
    }

    // CPython 3.13, Lib/http/server.py: def send_error(self, code, message=None, explain=None)
    pub(crate) fn send_error(&mut self, error: RequestError) {
        self.log_message(&error.message);
        self.log_message(&error.status.to_string());
        let body = error.body();
        let mut bytes = Vec::new();
        if !self.http09 {
            let head = response_head(error.status, &error.message);
            bytes.extend(head.chars().map(|c| c as u8));
            bytes.extend_from_slice(format!(
                "Connection: close\r\nContent-Type: text/html;charset=utf-8\r\nContent-Length: {}\r\n\r\n", body.len()
            ).as_bytes());
        }
        let payload = if error.head { "" } else { &body };
        self.error = self
            .write(&bytes)
            .and_then(|()| self.write(payload.as_bytes()))
            .err();
    }
}

pub(crate) struct RequestError {
    pub status: u16,
    pub message: String,
    pub explain: &'static str,
    pub head: bool,
}

impl RequestError {
    // CPython 3.13, Lib/http/server.py: def parse_request(self)
    pub fn bad(message: String) -> Self {
        Self {
            status: 400,
            message,
            explain: "Bad request syntax or unsupported method",
            head: false,
        }
    }

    // CPython 3.13, Lib/http/server.py: def handle_one_request(self)
    pub fn unsupported(method: &str) -> Self {
        Self {
            status: 501,
            message: format!("Unsupported method ({})", repr(method)),
            explain: "Server does not support this operation",
            head: method == "HEAD",
        }
    }

    // CPython 3.13, Lib/http/server.py: def send_error(self, code, message=None, explain=None)
    pub fn body(&self) -> String {
        let code = self.status;
        let message = self
            .message
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let explain = self.explain;
        format!(
            r#"<!DOCTYPE HTML>
<html lang="en">
    <head>
        <meta charset="utf-8">
        <title>Error response</title>
    </head>
    <body>
        <h1>Error response</h1>
        <p>Error code: {code}</p>
        <p>Message: {message}.</p>
        <p>Error code explanation: {code} - {explain}.</p>
    </body>
</html>
"#
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_repo_patch_live::suite_oracle::{self, oracle_io};
    use std::io::Read;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Command;

    // agiw/orchestrator_mcp.py: def process_request_thread(self, request, client_address)
    fn compare_request(line: &str, exhaust: bool) {
        if let Ok(selected) = std::env::var("AGIW_HTTP_FIXTURE") {
            if selected != line {
                return;
            }
            let (mut client, stream) = UnixStream::pair().unwrap();
            write!(client, "{line}\r\n\r\n").unwrap();
            let connection = Connection {
                stream: Arc::new(TcpStream::from(OwnedFd::from(stream))),
                buffer: Vec::new(),
                deadline: None,
                http09: false,
                error: None,
                log_context: Some("'-' '-'".into()),
            };
            let settings = Settings {
                orchestrator: Orchestrator::new(
                    crate::checkout::fixture::root(),
                    orchestrator::Config {
                        root: ".".into(),
                        free_pool_call: None,
                        fleet_configs: vec![],
                        gh: "gh".into(),
                        repos: vec![],
                    },
                ),
                token: "sample".into(),
                allow_origins: vec![],
            };
            let mut files = Vec::new();
            if exhaust {
                while let Ok(file) = std::fs::File::open("/dev/null") {
                    files.push(file);
                }
                assert_eq!(
                    connection.stream.try_clone().unwrap_err().raw_os_error(),
                    Some(24)
                );
            }
            let result = process_request_thread(connection, &settings);
            drop(files);
            result.unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            eprintln!("{}", response.lines().next().unwrap());
            return;
        }
        let home = suite_oracle::Cleanup(crate::urandom::mkdtemp("agiw-http-").unwrap());
        let mut python = Command::new(oracle_io::python());
        python
            .args([
                "-I",
                "-B",
                "-c",
                include_str!("../tests/http_listener.pyfragment"),
            ])
            .arg(crate::checkout::fixture::root());
        let mut rust = Command::new("/bin/sh");
        rust.args(["-c", r#"ulimit -n 64 || exit 1; exec "$@""#, "sh"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ]);
        let [expected, actual] = [python, rust].map(|mut cmd| {
            let result = cmd
                .env_clear()
                .env("HOME", &home.0)
                .env("TMPDIR", &home.0)
                .env("AGIW_HTTP_FIXTURE", line)
                .current_dir(&home.0)
                .output()
                .unwrap();
            let stderr = String::from_utf8(result.stderr).unwrap();
            assert!(result.status.success(), "{stderr}");
            stderr
        });
        assert_eq!(actual, expected);
    }

    #[test]
    // agiw/orchestrator_mcp.py: def process_request_thread(self, request, client_address)
    fn accepted_stream_no_spare_descriptor() {
        compare_request("GET /healthz HTTP/1.0", true);
    }

    #[test]
    // CPython 3.13, Lib/http/server.py: def send_error(self, code, message=None, explain=None)
    fn error_access_log() {
        compare_request("PUT /mcp HTTP/1.0", false);
        compare_request("PUT /healthz HTTP/1.1", false);
    }
}
