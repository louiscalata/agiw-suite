use crate::fleet_repo_patch::{
    self as patch, Chat, ChatError, Execution, GitError, GitRequest, PatchSource,
};
use crate::fleet_state::FleetError;
use crate::json::{PyStr, Value};
use crate::python_str::fsencode;
use crate::telemetry_live::{read_pipe, PipeProgress};
use crate::{fleet_local_pilot, http_client, process};
use std::cell::RefCell;
use std::io::{self, ErrorKind, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(test)]
#[path = "../tests/suite_oracle/mod.rs"]
pub mod suite_oracle;

#[cfg(test)]
mod tests;

pub struct Config<'a> {
    pub model_endpoint: &'a str,
    pub model: &'a str,
    pub model_timeout_s: Option<usize>,
    pub max_tokens: Option<isize>,
    pub disable_thinking: bool,
    pub allow_local_source: bool,
    pub tmp_root: &'a Path,
    pub report_store: &'a Path,
}

pub type Analyzer<'a> = dyn FnMut(&str, &PyStr) -> Result<Value, &'static str> + 'a;

const GIT_PIPE_LIMIT: usize = 8 * 1024 * 1024;
const CHAT_REQUEST_LIMIT: usize = 4 * 1024 * 1024;

// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
pub fn execute_job(
    payload: &Value,
    config: Config<'_>,
    analyzer: Option<&mut Analyzer<'_>>,
) -> Result<Value, FleetError> {
    execute(payload, config, analyzer, git)
}

// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
fn execute(
    payload: &Value,
    config: Config<'_>,
    analyzer: Option<&mut Analyzer<'_>>,
    mut runner: impl FnMut(GitRequest<'_>) -> Result<Vec<u8>, GitError>,
) -> Result<Value, FleetError> {
    let enabled = analyzer.is_some();
    let analyzer = RefCell::new(analyzer);
    let analyze = |phase: &str, text: &PyStr| {
        let mut callback = analyzer
            .try_borrow_mut()
            .map_err(|_| "JEV_ANALYZER_ERROR")?;
        callback.as_deref_mut().ok_or("JEV_UNAVAILABLE")?(phase, text)
    };
    let mut pre = |text: &PyStr| analyze("pre", text);
    let mut post = |text: &PyStr| analyze("post", text);
    let mut execution = Execution {
        git: &mut runner,
        tmp_root: config.tmp_root,
        allow_local_source: config.allow_local_source,
        jev_pre: enabled.then_some(&mut pre),
        jev_post: enabled.then_some(&mut post),
    };
    let chat = Chat {
        endpoint: config.model_endpoint,
        model: config.model,
        timeout: config.model_timeout_s.unwrap_or(0),
        max_tokens: config.max_tokens,
        disable_thinking: config.disable_thinking,
        opener: &mut open,
    };
    patch::execute_job(
        payload,
        PatchSource::Chat(chat),
        &mut execution,
        config.report_store,
    )
}

struct GitChild {
    child: process::BoundedChild,
    reaped: bool,
}

impl Drop for GitChild {
    // fleet_repo_patch.py: def _git(args, cwd, tmp, timeout)
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        if let Ok(group) = i32::try_from(self.child.id()) {
            if group > 1 {
                drop(agiw_posix_sys::kill(-group, agiw_posix_sys::SIGKILL));
            }
        }
        drop(self.child.kill());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(None) => std::thread::sleep(Duration::from_millis(1)),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                _ => break,
            }
        }
    }
}

// fleet_repo_patch.py: def _git_out(args, cwd, tmp, timeout)
fn git(request: GitRequest<'_>) -> Result<Vec<u8>, GitError> {
    let (program, args) = request.argv.split_first().ok_or(GitError::Io)?;
    let encode = |v: &PyStr| fsencode(v).map_err(|_| GitError::Io);
    let mut command = Command::new(encode(program)?);
    command
        .current_dir(request.cwd)
        .env_clear()
        .stdin(Stdio::null())
        .process_group(0);
    for arg in args {
        command.arg(encode(arg)?);
    }
    for (name, value) in request.environment {
        command.env(name, encode(&value)?);
    }
    let failed = |_: io::Error| GitError::Io;
    let (mut stdout, out) = io::pipe().map_err(failed)?;
    let (mut stderr, err) = io::pipe().map_err(failed)?;
    agiw_posix_sys::set_nonblocking(&stdout).map_err(failed)?;
    agiw_posix_sys::set_nonblocking(&stderr).map_err(failed)?;
    command.stdout(out).stderr(err);
    let paths = process::executable_list(&command, false);
    let child =
        process::BoundedChild::spawn(|| agiw_posix_sys::subprocess::spawn(command, &paths, false))
            .map_err(failed)?;
    let mut guard = GitChild {
        child,
        reaped: false,
    };
    let deadline = Instant::now() + Duration::from_secs(request.timeout as u64);
    let mut buffer = vec![0; 65536];
    let (mut output, mut errors) = (Vec::new(), Vec::new());
    let (mut out_done, mut err_done) = (false, false);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(GitError::Timeout(errors));
        }
        let mut progress = false;
        for (pipe, data, done) in [
            (&mut stdout, &mut output, &mut out_done),
            (&mut stderr, &mut errors, &mut err_done),
        ] {
            if !*done {
                match read_pipe(pipe, data, GIT_PIPE_LIMIT, &mut buffer).map_err(failed)? {
                    PipeProgress::Oversized => return Err(GitError::Io),
                    PipeProgress::Eof => *done = true,
                    PipeProgress::Data => progress = true,
                    PipeProgress::Interrupted | PipeProgress::Open => {}
                }
            }
        }
        if out_done && err_done {
            if let Some(status) = guard.child.try_wait().map_err(failed)? {
                guard.reaped = true;
                return if status.success() {
                    Ok(output)
                } else {
                    Err(GitError::Exit(errors))
                };
            }
        }
        if !progress {
            std::thread::sleep(remaining.min(Duration::from_millis(1)));
        }
    }
}

// fleet_repo_patch.py: def _chat_reply(opener, endpoint, prompt, timeout, last)
fn open(endpoint: &str, body: &[u8], deadline: Instant) -> Result<Vec<u8>, ChatError> {
    if body.len() > CHAT_REQUEST_LIMIT {
        return Err(ChatError::Transport);
    }
    let base = fleet_local_pilot::endpoint(endpoint).map_err(|_| ChatError::Transport)?;
    let port = base
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .ok_or(ChatError::Transport)?;
    let timeout = deadline
        .checked_duration_since(Instant::now())
        .ok_or(ChatError::Timeout)?;
    let failure = |kind| match kind {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => ChatError::Timeout,
        _ if Instant::now() >= deadline => ChatError::Timeout,
        ErrorKind::InvalidData => ChatError::Protocol,
        _ => ChatError::Transport,
    };
    let io_error = |e: io::Error| failure(e.kind());
    let mut stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout)
        .map_err(io_error)?;
    let header = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nAccept-Encoding: identity\r\nContent-Length: {}\r\nHost: 127.0.0.1:{port}\r\nUser-Agent: Python-urllib/3.13\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n",
        body.len()
    );
    for mut bytes in [header.as_bytes(), body] {
        while !bytes.is_empty() {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(ChatError::Timeout)?;
            stream
                .set_write_timeout(Some(remaining))
                .map_err(io_error)?;
            match stream.write(bytes) {
                Ok(0) => return Err(ChatError::Transport),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(io_error(e)),
            }
        }
    }
    let mut redirect = false;
    let response = http_client::read_response_if(
        stream,
        1024 * 1024 + 1,
        Some(deadline),
        |status, headers| {
            redirect = refused_redirect(status, headers);
            (200..300).contains(&status) && status != 204
        },
    )
    .map_err(failure)?;
    if redirect {
        return Err(ChatError::Protocol);
    }
    if !(200..300).contains(&response.status) {
        return Err(ChatError::Http(usize::from(response.status)));
    }
    Ok(response.body)
}

// CPython 3.13, Lib/urllib/request.py: def http_error_302(self, req, fp, code, msg, headers)
fn refused_redirect(status: u16, headers: &[(String, String)]) -> bool {
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return false;
    }
    ["location", "uri"]
        .into_iter()
        .find_map(|name| {
            headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
        })
        .is_some_and(|(_, value)| {
            crate::url_split::urlsplit(value)
                .is_ok_and(|url| matches!(url.scheme.as_str(), "" | "http" | "https" | "ftp"))
        })
}
