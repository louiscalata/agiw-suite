mod vendor;

use crate::free_pool_call::{self as pool, Post, Reply};
use crate::json::Value;
use crate::nisi_release_pin::{self as pin, Response};
use crate::tool_services::JevOpener;
use crate::{fleet_jev, tool_programs, url_split};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const LOCATION_LIMIT: usize = 65_536;
const POOL_LIMIT: usize = 8 * 1024 * 1024;

pub struct Curl {
    path: PathBuf,
}

struct Request<'a> {
    url: &'a str,
    headers: &'a [(&'a str, &'a str)],
    body: Option<&'a str>,
    seconds: f64,
    limit: usize,
}

struct ResponseBytes {
    status: u16,
    location: String,
    body: Option<Vec<u8>>,
}

enum ReadMode {
    Whole,
    Prefix,
}

enum Failure {
    Timeout,
    ReadTimeout,
    TooLarge,
    Network,
}

// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
fn quote(value: &str) -> Result<String, Failure> {
    if value.contains(['\0', '\r', '\n']) {
        return Err(Failure::Network);
    }
    Ok(value.replace('\\', "\\\\").replace('"', "\\\""))
}

// CPython 3.13, Lib/urllib/request.py: def http_error_302(self, req, fp, code, msg, headers)
fn header_url(bytes: &[u8]) -> String {
    let mut text = String::new();
    for &byte in bytes {
        if byte.is_ascii_graphic() {
            text.push(char::from(byte));
        } else if !matches!(byte, b'\r' | b'\n' | b'\t') {
            text.push_str(&format!("%{byte:02X}"));
        }
    }
    text
}

// CPython 3.13, Lib/urllib/parse.py: def urljoin(base, url, allow_fragments=True)
fn join_uri(base: &str, uri: &str) -> Result<String, Failure> {
    let base = url_split::urlsplit(base).map_err(|_| Failure::Network)?;
    if uri.starts_with("//") {
        return Ok(format!("{}:{uri}", base.scheme));
    }
    let origin = format!("{}://{}", base.scheme, base.netloc);
    let end = uri.find(['?', '#']).unwrap_or(uri.len());
    let (path, suffix) = uri.split_at(end);
    if path.is_empty() {
        let query = if uri.starts_with('#') && !base.query.is_empty() {
            format!("?{}", base.query)
        } else {
            String::new()
        };
        return Ok(format!("{origin}{}{query}{suffix}", base.path));
    }
    let mut parts = Vec::new();
    if !path.starts_with('/') {
        if let Some((directory, _)) = base.path.rsplit_once('/') {
            parts.extend(directory.split('/').filter(|s| !s.is_empty()));
        }
    }
    for part in path.split('/') {
        match part {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            _ => parts.push(part),
        }
    }
    let slash = if !parts.is_empty() && matches!(path.rsplit('/').next(), Some("" | "." | "..")) {
        "/"
    } else {
        ""
    };
    Ok(format!("{origin}/{}{slash}{suffix}", parts.join("/")))
}

// nisi_release_pin.py: def redirect_request(self, req, fp, code, msg, headers, newurl)
fn location(bytes: &mut Vec<u8>, base: &str) -> Result<String, Failure> {
    let mut fields = bytes.rsplitn(5, |&b| b == b'\n');
    if fields.next() != Some(&[][..]) {
        return Err(Failure::Network);
    }
    let resolved = fields.next().ok_or(Failure::Network)?;
    let uri = fields.next().ok_or(Failure::Network)?;
    let raw = fields.next().ok_or(Failure::Network)?;
    let size = fields.next().ok_or(Failure::Network)?.len();
    if [raw, uri, resolved]
        .iter()
        .any(|s| s.len() > LOCATION_LIMIT)
    {
        return Err(Failure::Network);
    }
    let target = header_url(if raw.is_empty() { uri } else { raw });
    let url = match url_split::urlsplit(&target) {
        Ok(parts) if parts.scheme.is_empty() && !target.is_empty() => {
            if raw.is_empty() || resolved.is_empty() {
                join_uri(base, &target)?
            } else {
                header_url(resolved)
            }
        }
        Ok(parts) if !matches!(parts.scheme.as_str(), "http" | "https" | "ftp") => String::new(),
        _ => target,
    };
    bytes.truncate(size);
    Ok(url)
}

// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
fn pool_prefix(stream: impl Read) -> Option<(Reply, bool)> {
    let mut reader = BufReader::new(stream);
    let mut headers = reader.by_ref().take(LOCATION_LIMIT as u64);
    let mut interim = 0;
    let mut line = Vec::new();
    let status = loop {
        line.clear();
        headers.read_until(b'\n', &mut line).ok()?;
        let code = line
            .strip_prefix(b"HTTP/")?
            .split(|b| b.is_ascii_whitespace())
            .nth(1)?;
        let code = std::str::from_utf8(code).ok()?.parse::<u16>().ok()?;
        if !(100..=999).contains(&code) {
            return None;
        }
        loop {
            line.clear();
            if headers.read_until(b'\n', &mut line).ok()? == 0 {
                return None;
            }
            if matches!(line.as_slice(), b"\r\n" | b"\n") {
                break;
            }
        }
        if !matches!(code, 100 | 102 | 103) {
            break code;
        }
        interim += 1;
        if interim == crate::http_client::MAX_INTERIM_RESPONSES {
            return None;
        }
    };
    let ok = (200..=299).contains(&status);
    let limit = if ok { POOL_LIMIT } else { 65_536 };
    let mut body = Vec::new();
    reader.take(limit as u64).read_to_end(&mut body).ok()?;
    let full = body.len() == limit;
    let reply = if ok {
        Reply::Success(body)
    } else {
        Reply::Http(status, body)
    };
    Some((reply, full))
}

impl Request<'_> {
    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    fn config(&self) -> Result<String, Failure> {
        let mut config = String::new();
        for &(name, value) in self.headers {
            config.push_str(&format!(
                "header = \"{}: {}\"\n",
                quote(name)?,
                quote(value)?
            ));
        }
        if let Some(body) = self.body {
            if !body.starts_with('{') {
                return Err(Failure::Network);
            }
            config.push_str(&format!("data-binary = \"{}\"\n", quote(body)?));
        } else {
            config.push_str(&format!("url = \"{}\"\n", quote(self.url)?));
        }
        Ok(config)
    }

    // nisi_release_pin.py: def _fetch_latest_release_pin(upstream)
    fn parse(
        &self,
        mut bytes: Vec<u8>,
        exit: Option<i32>,
        mode: ReadMode,
    ) -> Result<ResponseBytes, Failure> {
        let end = bytes.len().saturating_sub(3);
        let status = std::str::from_utf8(&bytes[end..])
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|code| (100..=999).contains(code));
        match exit {
            Some(28) if status == Some(200) => return Err(Failure::ReadTimeout),
            Some(28) if matches!(mode, ReadMode::Prefix) && matches!(status, Some(201..=299)) => {
                return Err(Failure::ReadTimeout)
            }
            Some(28) => return Err(Failure::Timeout),
            Some(0 | 63) => {}
            _ => return Err(Failure::Network),
        }
        let status = status.ok_or(Failure::Network)?;
        bytes.truncate(end);
        let location = if self.body.is_none() {
            location(&mut bytes, self.url)?
        } else {
            String::new()
        };
        let body = match mode {
            ReadMode::Whole => (exit == Some(0) && bytes.len() <= self.limit).then_some(bytes),
            ReadMode::Prefix => {
                bytes.truncate(self.limit);
                (exit == Some(0) || bytes.len() == self.limit).then_some(bytes)
            }
        };
        Ok(ResponseBytes {
            status,
            location,
            body,
        })
    }
}

impl Curl {
    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    fn command(&self, seconds: &str) -> Command {
        let mut command = Command::new(&self.path);
        command.env_clear().args([
            "-q",
            "--silent",
            "--globoff",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--noproxy",
            "*",
            "--connect-timeout",
            seconds,
            "--max-time",
            seconds,
        ]);
        command
    }

    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    fn pool_request(&self, request: Request<'_>) -> Result<Reply, Failure> {
        if !self.path.is_absolute() {
            return Err(Failure::Network);
        }
        let timeout = Duration::try_from_secs_f64(request.seconds).map_err(|_| Failure::Network)?;
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(Failure::Network)?;
        let config = request.config()?;
        let mut child = crate::process::ChildGuard(
            self.command(&request.seconds.to_string())
                .args([
                    "--include",
                    "--no-buffer",
                    "--request",
                    "POST",
                    "--config",
                    "-",
                    request.url,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| Failure::Network)?,
        );
        let mut input = child.0.stdin.take().ok_or(Failure::Network)?;
        let output = child.0.stdout.take().ok_or(Failure::Network)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .spawn(move || {
                let written = input.write_all(config.as_bytes());
                drop(input);
                let _ = tx.send(written.ok().and_then(|()| pool_prefix(output)));
            })
            .map_err(|_| Failure::Network)?;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let reply = rx.recv_timeout(remaining()).map_err(|_| Failure::Timeout)?;
        if let Some((reply, true)) = reply {
            return Ok(reply);
        }
        match crate::once_common::wait(&mut child.0, remaining())
            .map_err(|_| Failure::Network)?
            .ok_or(Failure::Timeout)?
            .code()
        {
            Some(0) => reply.map(|(reply, _)| reply).ok_or(Failure::Network),
            Some(28) => Err(Failure::Timeout),
            _ => Err(Failure::Network),
        }
    }

    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    pub fn system() -> Self {
        Self::new("/usr/bin/curl")
    }

    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    fn send(&self, request: Request<'_>) -> Result<ResponseBytes, Failure> {
        self.transfer(request, ReadMode::Whole)
    }

    // vendor-sync.py: def download(url, limit)
    fn transfer(&self, request: Request<'_>, mode: ReadMode) -> Result<ResponseBytes, Failure> {
        let timeout = Duration::try_from_secs_f64(request.seconds).map_err(|_| Failure::Network)?;
        if !self.path.is_absolute() || timeout.is_zero() || request.limit == 0 {
            return Err(Failure::Network);
        }
        let config = request.config()?;
        let (method, format, overhead) = if request.body.is_some() {
            ("POST", "%{http_code}", 3)
        } else {
            (
                "GET",
                "\n%header{location}\n%header{uri}\n%{redirect_url}\n%{http_code}",
                3 * LOCATION_LIMIT + 7,
            )
        };
        let limit = request
            .limit
            .checked_add(overhead)
            .ok_or(Failure::Network)?;
        let seconds = request.seconds.to_string();
        let mut command = self.command(&seconds);
        command.args([
            "--max-filesize",
            &request.limit.to_string(),
            "--request",
            method,
            "--write-out",
            format,
            "--config",
            "-",
        ]);
        if request.body.is_some() {
            command.arg(request.url);
        }
        let output =
            tool_programs::communicate_limited(&mut command, config, timeout, limit as u64)
                .map_err(|error| match error.kind() {
                    ErrorKind::TimedOut => Failure::Timeout,
                    ErrorKind::FileTooLarge => Failure::TooLarge,
                    _ => Failure::Network,
                })?;
        request.parse(output.stdout, output.status.code(), mode)
    }

    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    pub fn pool(&self, request: Post<'_>) -> Reply {
        if request.endpoint != pool::ENDPOINT
            || request.follow_redirects
            || request.timeout <= 0.0
            || request.timeout >= 3600.0
        {
            return Reply::Network;
        }
        if Duration::try_from_secs_f64(request.timeout) == Ok(Duration::ZERO) {
            return Reply::Timeout;
        }
        let Value::Object(pairs) = &request.headers else {
            return Reply::Network;
        };
        let Some(headers) = pairs
            .iter()
            .map(|(k, v)| Some((k.as_str()?, v.as_str()?)))
            .collect::<Option<Vec<_>>>()
        else {
            return Reply::Network;
        };
        match self.pool_request(Request {
            url: pool::ENDPOINT,
            headers: &headers,
            body: Some(request.body),
            seconds: request.timeout,
            limit: POOL_LIMIT,
        }) {
            Ok(reply) => reply,
            Err(Failure::Timeout | Failure::ReadTimeout) => Reply::Timeout,
            Err(_) => Reply::Network,
        }
    }

    // fleet_jev.py: def __call__(self, state, questions)
    pub fn jev_opener(self) -> JevOpener {
        Box::new(move |request| {
            if request.endpoint != fleet_jev::JEV_ENDPOINT || request.method != "POST" {
                return None;
            }
            let response = self.send(Request {
                url: fleet_jev::JEV_ENDPOINT,
                headers: &[
                    ("Content-Type", request.content_type),
                    ("Authorization", request.authorization),
                ],
                body: Some(&request.body),
                seconds: request.timeout_s,
                limit: request.limit.checked_sub(1)?.min(fleet_jev::RESPONSE_LIMIT),
            });
            match response {
                Ok(reply) if reply.status == 200 => Some((200, reply.body.unwrap_or_default())),
                Err(Failure::TooLarge) => Some((200, Vec::new())),
                _ => None,
            }
        })
    }

    // nisi_release_pin.py: def _fetch_latest_release_pin(upstream)
    pub fn release(&self, request: &pin::Request) -> Response {
        if request.method != "GET" || pin::ReleaseRedirects::validate_url(&request.url).is_err() {
            return Response::UrlError;
        }
        let reply = match self.send(Request {
            url: &request.url,
            headers: &request.headers,
            body: None,
            seconds: request.timeout as f64,
            limit: request
                .read_limit
                .saturating_sub(1)
                .min(pin::MAX_MANIFEST_BYTES),
        }) {
            Ok(reply) => reply,
            Err(Failure::TooLarge) => return Response::TooLarge,
            Err(Failure::ReadTimeout) => return Response::ReadTimeout,
            Err(_) => return Response::UrlError,
        };
        match reply.status {
            301 | 302 | 303 | 307 | 308 if !reply.location.is_empty() => Response::Redirect {
                code: reply.status,
                url: reply.location,
            },
            200 if reply.body.is_none() => Response::TooLarge,
            200..=299 => Response::Body {
                status: reply.status,
                body: reply.body.unwrap_or_default(),
            },
            code => Response::HttpError(code),
        }
    }
}
