use crate::free_pool_call::{self as pool, Credentials, Post, PrivateFile, Reply, Runtime};
use crate::json::Value;
use crate::posix_path::expanduser;
use std::cell::OnceCell;
use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub struct FreePool<'a> {
    home: &'a str,
    free: OnceCell<String>,
    environment: OnceCell<String>,
    configured: OnceCell<String>,
}

impl<'a> FreePool<'a> {
    // free_pool_call.py: def main(argv=None)
    pub fn new(home: &'a str) -> Self {
        Self {
            home,
            free: OnceCell::new(),
            environment: OnceCell::new(),
            configured: OnceCell::new(),
        }
    }

    // free_pool_call.py: def _read_private_key_file(path)
    fn private_file<'b>(&self, name: &str, cell: &'b OnceCell<String>) -> PrivateFile<'b> {
        let expanded = expanduser(name, Some(self.home));
        let path = Path::new(&expanded);
        let Some(name) = path.file_name() else {
            return PrivateFile::Unreadable;
        };
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory = match File::open(parent) {
            Ok(dir) => dir,
            Err(e) if e.kind() == ErrorKind::NotFound => return PrivateFile::Missing,
            Err(_) => return PrivateFile::Unreadable,
        };
        let mut storage = String::new();
        match PrivateFile::open_at(&directory, name, &mut storage) {
            PrivateFile::Present {
                regular,
                owner,
                mode,
                ..
            } => PrivateFile::Present {
                regular,
                owner,
                mode,
                contents: cell.get_or_init(|| storage),
            },
            PrivateFile::Missing => PrivateFile::Missing,
            PrivateFile::NoFollowRefused => PrivateFile::NoFollowRefused,
            PrivateFile::Unreadable => PrivateFile::Unreadable,
            PrivateFile::UnicodeDecodeError(_) => {
                PrivateFile::UnicodeDecodeError(cell.get_or_init(|| storage))
            }
        }
    }
}

impl Runtime for FreePool<'_> {
    // free_pool_call.py: def _free_pool_key(machine)
    fn credentials(&self, machine: &Value) -> Credentials<'_> {
        let mut input = Credentials {
            free_key: self
                .free
                .get_or_init(|| std::env::var("OPENAI_FREE_POOL_API_KEY").unwrap_or_default()),
            ..Credentials::default()
        };
        if crate::python_str::strip(input.free_key).is_empty() {
            let override_path = std::env::var("CODEX_API_FREE_POOL_ENV").ok();
            let path = override_path
                .as_deref()
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    machine
                        .get("key_env_file")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                })
                .unwrap_or("~/.config/agiw/codex-api-free-pool.env");
            input.environment = self.private_file(path, &self.environment);
            if matches!(pool::free_pool_key(&input), Ok(None)) {
                if let Some(path) = machine
                    .get("key_file")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                {
                    input.configured = self.private_file(path, &self.configured);
                }
                input.paid_present = matches!(pool::free_pool_key(&input), Ok(None))
                    && std::env::var("OPENAI_API_KEY")
                        .is_ok_and(|v| !crate::python_str::strip(&v).is_empty());
            }
        }
        input
    }

    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    fn send(&mut self, request: Post<'_>) -> Reply {
        if request.endpoint != pool::ENDPOINT || request.follow_redirects {
            return Reply::Network;
        }
        let Ok(timeout) = Duration::try_from_secs_f64(request.timeout) else {
            return Reply::Network;
        };
        if timeout.is_zero() || timeout >= Duration::from_secs(3600) {
            return Reply::Network;
        }
        let Value::Object(headers) = &request.headers else {
            return Reply::Network;
        };
        let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let mut config = String::new();
        for (name, value) in headers {
            let (Some(name), Some(value)) = (name.as_str(), value.as_str()) else {
                return Reply::Network;
            };
            if name.contains(['\0', '\r', '\n']) || value.contains(['\0', '\r', '\n']) {
                return Reply::Network;
            }
            config.push_str(&format!("header = \"{}: {}\"\n", quote(name), quote(value)));
        }
        if !request.body.starts_with('{') || request.body.contains(['\0', '\r', '\n']) {
            return Reply::Network;
        }
        config.push_str(&format!("data-binary = \"{}\"\n", quote(request.body)));
        let mut command = Command::new("/usr/bin/curl");
        command.env_clear().args([
            "-q",
            "--silent",
            "--proto",
            "=https",
            "--noproxy",
            "*",
            "--max-time",
            &request.timeout.to_string(),
            "--max-filesize",
            "8388608",
            "--write-out",
            "%{http_code}",
            "--config",
            "-",
            pool::ENDPOINT,
        ]);
        let output = match super::communicate(&mut command, config, timeout) {
            Err(e) if e.kind() == ErrorKind::TimedOut => return Reply::Timeout,
            Ok(output) if output.status.code() == Some(28) => return Reply::Timeout,
            Ok(output) if output.status.success() => output,
            _ => return Reply::Network,
        };
        let mut body = output.stdout;
        let end = body.len().saturating_sub(3);
        let Some(code) = std::str::from_utf8(&body[end..])
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
        else {
            return Reply::Network;
        };
        body.truncate(end);
        match code {
            200..=299 => Reply::Success(body),
            300..=599 => Reply::Http(code, body),
            _ => Reply::Network,
        }
    }
}
