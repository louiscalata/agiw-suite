use super::*;
use crate::telemetry_inventory as inventory;
use crate::telemetry_live::{self as live, system_run, TelemetryRoots};
use std::os::unix::fs::MetadataExt;

pub trait LocalRuntime: Send + Sync {
    // online_code_repair.py: def _runtime_sources()
    fn sources(&self) -> Result<(bool, bool)> {
        Ok((false, false))
    }
    // online_code_repair.py: def _local_server_stopped()
    fn status(&self) -> Result<Value> {
        Err(Error::new("CONTROLERROR", ""))
    }
    // online_code_repair.py: def _loopback_port_free()
    fn port_free(&self) -> Result<bool> {
        Ok(false)
    }
    // online_code_repair.py: def _start_local_api()
    fn start(&self) -> Result<bool> {
        Ok(false)
    }
}

pub(super) struct UnavailableRuntime;
impl LocalRuntime for UnavailableRuntime {}

const EMPTY_STATUS: live::LmsStatusCache = live::LmsStatusCache {
    next_check: 0.0,
    value: None,
};

pub(super) struct NativeRuntime<R> {
    run: R,
    injected_cache: Option<Mutex<live::LmsStatusCache>>,
}

// online_code_repair.py: def _runtime_sources()
pub(super) fn system_runtime() -> impl LocalRuntime {
    NativeRuntime {
        run: system_run,
        injected_cache: None,
    }
}

impl<R> NativeRuntime<R> {
    // online_code_repair.py: def _runtime_sources()
    pub(super) fn injected(run: R) -> Self {
        Self {
            run,
            injected_cache: Some(Mutex::new(EMPTY_STATUS)),
        }
    }
}

pub type Listener = (u64, String, String);
pub type VerifiedEndpoint = (String, u16, Listener);

// online_code_repair.py: def _verified_direct_endpoint()
fn roots() -> TelemetryRoots {
    let root = home();
    TelemetryRoots {
        current_dir: std::env::current_dir().unwrap_or_default(),
        default_search_path: agiw_posix_sys::default_search_path()
            .unwrap_or_else(|| "/bin:/usr/bin".into()),
        router_root: root.join(".local/state/codemode-router"),
        router_script: root.join("bin/initiate-online-code-mode"),
        system_applications: "/Applications".into(),
        home: root,
        uid: agiw_posix_sys::getuid(),
    }
}

// online_code_repair.py: def _verified_direct_endpoint()
pub(super) fn inventory_listener(port: u16) -> Option<Listener> {
    inventory_listener_with(&system_run, port)
}

// online_code_repair.py: def _verified_direct_endpoint()
fn inventory_listener_with(
    mut run: &impl Fn(&CommandSpec) -> CommandOutcome,
    port: u16,
) -> Option<Listener> {
    let (pid, owner, executable) =
        live::inventory_listener(&mut run, &mut live::listener_executable, &roots(), port)?;
    Some((pid.lexeme().parse().ok()?, owner, executable))
}

// online_code_repair.py: def _verified_direct_endpoint()
pub(super) fn verified_direct_endpoint() -> Option<VerifiedEndpoint> {
    verified_direct_endpoint_with(&system_run, None)
}

// online_code_repair.py: def _verified_direct_endpoint()
fn verified_direct_endpoint_with(
    mut run: &impl Fn(&CommandSpec) -> CommandOutcome,
    injected_cache: Option<&Mutex<live::LmsStatusCache>>,
) -> Option<VerifiedEndpoint> {
    static SYSTEM_CACHE: Mutex<live::LmsStatusCache> = Mutex::new(EMPTY_STATUS);
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let status = {
        let roots = roots();
        let path = std::env::var_os("PATH");
        let mut cache = match injected_cache {
            Some(cache) => cache.lock().ok()?,
            None => SYSTEM_CACHE.lock().expect("LMS cache"),
        };
        live::lms_server_status(
            &mut run,
            &mut || START.get_or_init(Instant::now).elapsed().as_secs_f64(),
            &roots,
            path.as_deref(),
            &mut cache,
        )?
    };
    let port_env = std::env::var_os(inventory::API_PORT_ENV);
    verify_endpoint(
        &status,
        port_env.as_ref().map(|s| s.to_str().unwrap_or("")),
        |port| inventory_listener_with(run, port),
    )
}

// online_code_repair.py: def _verified_direct_endpoint()
pub fn verify_endpoint(
    status: &Value,
    port_env: Option<&str>,
    listener: impl FnOnce(u16) -> Option<Listener>,
) -> Option<VerifiedEndpoint> {
    if !matches!(status, Value::Object(_)) {
        return None;
    }
    let endpoint = inventory::native_api_endpoint(port_env, Some(status)).ok()?;
    let port = telemetry_records::integer(endpoint.get("port"), 1, 65535)? as u16;
    let listener = listener(port)?;
    let identity = Value::Array(vec![
        Value::integer(listener.0.into()),
        Value::string(&listener.1),
        Value::string(&listener.2),
    ]);
    (inventory::lmstudio_route(port.into(), Some(status), Some(&identity)).0 == "direct")
        .then(|| (inventory::API_HOST.into(), port, listener))
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
pub(super) fn bounded_command(
    arguments: Vec<impl AsRef<OsStr>>,
    limit: usize,
    timeout: f64,
    ok_codes: &[i32],
) -> Result<String> {
    let request = live::CommandSpec {
        arguments,
        limit,
        timeout: Duration::from_secs_f64(timeout),
        cancel: current_owner().map(|owner| owner.cancelled.clone()),
        ok_codes: ok_codes.to_vec(),
        merge_stderr: false,
        return_on_exit: false,
        kill_process_group: true,
        env_remove: vec![],
        env_set: vec![],
    };
    live::bounded_command(&mut live::system_run_os, &request)
        .map_err(|error| Error::new(error.0, ""))
}

// telemetry.py: def _bounded_http(endpoint=None)
fn bounded_http(port: u16) -> Option<Value> {
    crate::telemetry_collect::bounded_http(port).ok()
}

// online_code_repair.py: def _runtime_sources()
pub fn runtime_sources(
    verify: impl FnOnce() -> Option<VerifiedEndpoint>,
    inventory_read: impl FnOnce(u16) -> Option<Value>,
    listener: impl FnOnce(u16) -> Option<Listener>,
    activity: impl FnOnce() -> Option<Value>,
) -> Result<(bool, bool)> {
    let owner = current_owner();
    raise_if_cancelled(owner.as_deref())?;
    let api_live = verify().is_some_and(|(host, port, original)| {
        host == inventory::API_HOST
            && inventory_read(port).is_some_and(|value| {
                matches!(value, Value::Object(_))
                    && inventory::parse_api(&value, wall_time()).is_ok()
                    && listener(port) == Some(original)
            })
    });
    raise_if_cancelled(owner.as_deref())?;
    let activity_live = activity().is_some_and(|value| {
        matches!(value, Value::Object(_)) && inventory::parse_lms(&value, wall_time()).is_ok()
    });
    raise_if_cancelled(owner.as_deref())?;
    Ok((api_live, activity_live))
}

// online_code_repair.py: def _loopback_port_free()
pub fn loopback_port_free(bind: impl FnOnce(u16) -> io::Result<bool>) -> Result<bool> {
    Ok(bind(inventory::API_PORT as u16)?)
}

impl<R> LocalRuntime for NativeRuntime<R>
where
    R: Fn(&CommandSpec) -> CommandOutcome + Send + Sync,
{
    // online_code_repair.py: def _runtime_sources()
    fn sources(&self) -> Result<(bool, bool)> {
        runtime_sources(
            || verified_direct_endpoint_with(&self.run, self.injected_cache.as_ref()),
            bounded_http,
            |port| inventory_listener_with(&self.run, port),
            || {
                live::bounded_lms(
                    &mut &self.run,
                    &roots(),
                    std::env::var_os("PATH").as_deref(),
                )
                .ok()
            },
        )
    }

    // online_code_repair.py: def _local_server_stopped()
    fn status(&self) -> Result<Value> {
        raise_if_cancelled(current_owner().as_deref())?;
        let lms = crate::model_control::find_lms(&home()).map_err(|e| {
            Error::new(
                "CONTROLERROR",
                e.message.into_string().expect("fixed CLI error"),
            )
        })?;
        lms_status_with(lms, bounded_command)
    }

    // online_code_repair.py: def _loopback_port_free()
    fn port_free(&self) -> Result<bool> {
        loopback_port_free(agiw_posix_sys::online_code_repair::loopback_port_free)
    }

    // online_code_repair.py: def _start_local_api()
    fn start(&self) -> Result<bool> {
        start_local_api()
    }
}

// online_code_repair.py: def _local_server_stopped()
pub(super) fn lms_status_with(
    lms: PathBuf,
    command: impl FnOnce(Vec<OsString>, usize, f64, &[i32]) -> Result<String>,
) -> Result<Value> {
    let output = command(
        vec![
            lms.into_os_string(),
            "server".into(),
            "status".into(),
            "--json".into(),
        ],
        4096,
        3.0,
        &[0],
    )?;
    decode(output.as_bytes())
}

// online_code_repair.py: def _local_server_stopped()
pub fn local_server_stopped(value: &Value) -> Result<bool> {
    let ambiguous = || {
        Error::stop(
            "needs-action",
            "LM Studio owner status is ambiguous; no server was started.",
        )
    };
    let Value::Object(fields) = value else {
        return Err(ambiguous());
    };
    if fields
        .iter()
        .any(|(key, _)| !matches!(key.as_str(), Some("running") | Some("port")))
        || (field(value, "port") != &Value::Null
            && telemetry_records::integer(value.get("port"), 1, 65535).is_none())
    {
        return Err(ambiguous());
    }
    let Value::Bool(running) = field(value, "running") else {
        return Err(ambiguous());
    };
    Ok(!running)
}

// online_code_repair.py: def _redact_path(match)
fn path_end(chars: &[char], at: usize) -> Option<usize> {
    let first = chars[at];
    let slash = |c: &char| matches!(c, '/' | '\\');
    let quote = |c: &char| matches!(c, '\'' | '"');
    if quote(&first) {
        let rest = &chars[at + 1..];
        let end = rest.iter().position(quote)?;
        return (rest[end] == first && rest[..end].iter().any(slash)).then_some(at + end + 2);
    }
    let word = |c: char| python_str::is_word(c) || c == '.';
    if at == 0 || !word(chars[at - 1]) {
        let prefix = if first == '~' {
            1
        } else if first.is_ascii_alphabetic() && chars.get(at + 1) == Some(&':') {
            2
        } else {
            0
        };
        let start = at + prefix;
        if chars.get(start).is_some_and(slash) {
            let count = chars[start + 1..]
                .iter()
                .take_while(|c| **c != ' ' && !quote(c))
                .count();
            if count > 0 {
                return Some(start + 1 + count);
            }
        }
    }
    let part = |c: char| word(c) || c == '-';
    let parent = |c: char| part(c) || c == '~';
    if !parent(first) || (at > 0 && parent(chars[at - 1])) {
        return None;
    }
    let mut cursor = at + chars[at..].iter().take_while(|c| parent(**c)).count();
    let mut matched = None;
    while chars.get(cursor).is_some_and(slash) && chars.get(cursor + 1).is_some_and(|c| part(*c)) {
        cursor += 1;
        cursor += chars[cursor..].iter().take_while(|c| part(**c)).count();
        matched = Some(cursor);
    }
    matched
}

// online_code_repair.py: def _redact_path(match)
fn redact_path(path: &str) -> &str {
    let word = path.trim_matches(['\'', '"', '.']);
    if word.eq_ignore_ascii_case("i/o") || word.eq_ignore_ascii_case("on/off") {
        path
    } else {
        "[path]"
    }
}

// online_code_repair.py: def _pc_llm_message(value)
pub fn pc_llm_message(value: &Value) -> String {
    let chars: Vec<_> = value
        .as_pystr()
        .into_iter()
        .flat_map(json::PyStr::codepoints)
        .map(|code| {
            char::from_u32(code)
                .filter(|&c| python_str::isprintable(c))
                .unwrap_or(' ')
        })
        .collect();
    let mut result = String::new();
    let mut at = 0;
    while at < chars.len() {
        if let Some(end) = path_end(&chars, at) {
            let path: String = chars[at..end].iter().collect();
            result.push_str(redact_path(&path));
            at = end;
        } else {
            result.push(chars[at]);
            at += 1;
        }
    }
    let normalized = result.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = normalized.chars().take(200).collect();
    if short.is_empty() {
        "pc-llm reported an error; the switch was not changed.".into()
    } else {
        short.trim().into()
    }
}

// online_code_repair.py: def _headless(self, action)
fn headless_time(value: &Value) -> Result<Option<f64>> {
    match value {
        Value::Integer(digits) => crate::python_sum::integer_float(digits)
            .map(Some)
            .map_err(|error| Error::new(error.code, error.message)),
        Value::Float(n) if n.is_finite() => Ok(Some(*n)),
        _ => Ok(None),
    }
}

impl OnlineCodeRepair {
    // online_code_repair.py: def _local_server_stopped()
    fn stopped(&self) -> Result<bool> {
        let value = self.options.local.status().map_err(|e| {
            if e.code == "_CANCELLED" {
                e
            } else {
                Error::stop(
                    "needs-action",
                    "LM Studio owner status is unavailable or invalid; no server was started.",
                )
            }
        })?;
        local_server_stopped(&value)
    }

    // online_code_repair.py: def _fix_local_runtime(self)
    pub(super) fn fix_local_runtime(&self) -> Outcome {
        self.require_l2()?;
        let local = &self.options.local;
        let live = |yes| if yes { "live" } else { "unavailable" };
        let (api, activity) = local.sources()?;
        self.step("local-api-before", live(api), &[]);
        self.step("local-activity-before", live(activity), &[]);
        if api {
            return if activity {
                Ok((
                    "ready",
                    "LM Studio inventory and activity feeds are responsive. No model inference was run.".into(),
                ))
            } else {
                Err(Error::stop(
                    "needs-action",
                    "LM Studio inventory responds, but its activity feed is unavailable. No \
                    server was restarted or model run.",
                ))
            };
        }
        if !self.stopped()? {
            self.step("local-owner-status", "running", &[]);
            return Err(Error::stop(
                "needs-action",
                "LM Studio reports a running server, but this monitor cannot reach its \
                    fixed loopback API. No second server was started.",
            ));
        }
        self.step("local-owner-status", "stopped", &[]);
        if !local.port_free()? {
            self.step("local-port", "occupied-or-unavailable", &[]);
            return Err(Error::stop(
                "needs-action",
                "The local API is unavailable and loopback port 1234 is occupied or cannot \
                    be checked. No server was started.",
            ));
        }
        self.step("local-port", "free", &[]);
        let (api, activity) = local.sources()?;
        self.step("local-api-before-start", live(api), &[]);
        if api {
            return if activity {
                Ok((
                    "ready",
                    "LM Studio inventory and activity feeds resumed before repair. No model \
                    inference was run."
                        .into(),
                ))
            } else {
                Err(Error::stop(
                    "needs-action",
                    "LM Studio inventory resumed, but its activity feed is unavailable. No \
                    server was started.",
                ))
            };
        }
        if !self.stopped()? || !local.port_free()? {
            self.step("local-owner-recheck", "changed", &[]);
            return Err(Error::stop(
                "needs-action",
                "LM Studio owner status or port changed before the start. No server was started.",
            ));
        }
        self.step("local-owner-recheck", "stopped-and-free", &[]);
        if !local.start()? {
            self.step("local-server-start", "failed", &[]);
            return Err(Error::stop(
                "needs-action",
                "LM Studio did not confirm a local server start. No model inference was run.",
            ));
        }
        self.step("local-server-start", "accepted", &[]);
        let deadline = (self.options.monotonic)() + 8.0;
        loop {
            let (api, activity) = local.sources()?;
            let remaining = if api && activity {
                0.0
            } else {
                deadline - (self.options.monotonic)()
            };
            if remaining <= 0.0 {
                self.step("local-api-after", live(api), &[]);
                self.step("local-activity-after", live(activity), &[]);
                return if api && activity {
                    Ok((
                        "ready",
                        "LM Studio loopback API started; fresh inventory and activity feeds \
                    responded. No model inference was run."
                            .into(),
                    ))
                } else {
                    Err(Error::stop(
                    "needs-action",
                    "LM Studio start returned, but both fresh monitor feeds were not verified. \
                    No model inference was run."))
                };
            }
            self.pause(remaining.min(0.5))?;
        }
    }

    // online_code_repair.py: def _fix_both(self, started_at)
    fn component(&self, result: Outcome, unexpected: &str) -> Outcome {
        match result {
            Err(e) if e.code == "_CANCELLED" => Err(e),
            Err(Error {
                status: Some(status),
                message,
                ..
            }) => Ok((status, message)),
            Err(_) => Ok(("error", unexpected.into())),
            ok => ok,
        }
    }

    // online_code_repair.py: def _fix_all(self, started_at)
    pub(super) fn fix_combined(&self, started_at: f64, all: bool) -> Outcome {
        let mut status = "ready";
        let mut messages = vec![];
        for name in ["Local runtime", "Nisi Inference", "Route"] {
            if all {
                self.check_cancelled()?
            } else if name == "Nisi Inference" {
                continue;
            }
            let (component, message) = match name {
                "Local runtime" => self.component(
                    self.fix_local_runtime(),
                    "The local runtime check failed unexpectedly; inspect LM Studio owner state."),
                "Nisi Inference" => self.component(
                    self.fix_nisi(),
                    "The Nisi check failed unexpectedly; inspect the recorded steps and Nisi owner state."),
                _ => self.component(
                    self.check_and_repair(started_at, true),
                    "The route check failed unexpectedly; inspect the recorded steps and host owner state."),
            }?;
            if component == "error" || (status == "ready" && component != "ready") {
                status = component
            }
            if all {
                self.step("fix-component", component, &[("component", name)])
            }
            messages.push(format!("{name}: {message}"));
        }
        Ok((status, messages.join(" ")))
    }

    // online_code_repair.py: def _headless(self, action)
    pub(super) fn headless(&self, action: &str) -> Outcome {
        self.require_l2()?;
        let command = self.options.pc_llm.as_ref().filter(|path| {
            path.symlink_metadata().is_ok_and(|info| {
                info.is_file()
                    && info.uid() == agiw_posix_sys::getuid()
                    && info.mode() & 0o022 == 0
                    && agiw_posix_sys::access_executable(path)
            })
        });
        let Some(command) = command else {
            self.step("pc-headless", "error", &[]);
            return Err(Error::stop(
                "needs-action",
                "pc-llm is not installed as an owner executable; the switch was not changed.",
            ));
        };
        self.headless_with(
            command,
            action,
            |args, data, timeout| run_bounded_in(args, data, timeout, None),
            |name, result| self.step(name, result, &[]),
        )
    }

    // online_code_repair.py: def _headless(self, action)
    pub(super) fn headless_with(
        &self,
        command: &Path,
        action: &str,
        run: impl FnOnce(&[OsString], Option<&[u8]>, f64) -> Result<CommandResult>,
        step: impl FnOnce(&str, &str),
    ) -> Outcome {
        let mut args = vec![command.as_os_str().to_owned(), action.into()];
        let timeout = if action == "on" {
            args.extend(["--granted-by", "inference-monitor", "--hours", "4"].map(OsString::from));
            150.0
        } else {
            15.0
        };
        let guard = action == "on" && self.options.guard_windows_reader;
        let hold = if guard {
            self.hold_windows_worker_probe(false)
        } else {
            None
        };
        let gate = if guard {
            let lock = WINDOWS_WORKER_IO_LOCK.try_lock().ok();
            if lock.is_none() || self.windows_worker_reader_blocked() {
                self.step("windows-preflight", "paused", &[]);
                return Err(Error::stop(
                    "needs-action",
                    "SharedChami is busy or a reader is stuck; the PC was not probed and the \
                    switch was not changed.",
                ));
            }
            lock
        } else {
            None
        };
        let reply = run(&args, None, timeout);
        drop(hold);
        let result = match reply {
            Err(e) if e.code == "_CANCELLED" => return Err(e),
            Err(e) if e.code == "TIMEOUTEXPIRED" => {
                step("pc-headless", "error");
                return Err(Error::stop(
                    "needs-action",
                    format!("pc-llm did not answer within {timeout} s; check the headless switch before retrying.")));
            }
            Ok(reply) => {
                let raw = reply
                    .stdout
                    .strip_suffix(b"\r\n")
                    .or_else(|| reply.stdout.strip_suffix(b"\n"))
                    .or_else(|| reply.stdout.strip_suffix(b"\r"))
                    .unwrap_or(&reply.stdout);
                if raw.iter().any(|c| matches!(c, b'\r' | b'\n')) {
                    None
                } else {
                    decode(raw).ok().map(|v| (reply.returncode, v))
                }
            }
            _ => None,
        };
        drop(gate);
        let Some((code, value)) = result else {
            step("pc-headless", "error");
            return Err(Error::stop(
                "needs-action",
                "pc-llm returned no readable result; check the headless switch before retrying.",
            ));
        };
        if code == 0 && text(field(&value, "state")) == Some(action) {
            step("pc-headless", action);
            if action == "off" {
                return Ok(("ready", "PC headless off.".into()));
            }
            let mut message = String::from("PC headless on");
            if let Some(expires) = headless_time(field(&value, "expiresAtUnix"))?
                .filter(|&t| wall_time() < t && t <= wall_time() + 13.0 * 3600.0)
            {
                let seconds = expires as i64;
                let offset =
                    agiw_posix_sys::utc_offset(seconds).ok_or_else(io::Error::last_os_error)?;
                let local = crate::civil_time::from_unix_seconds(seconds + offset);
                message.push_str(&format!(" until {:02}:{:02}", local.hour, local.minute));
            }
            if let Some(elapsed) = headless_time(field(field(&value, "probe"), "elapsedSeconds"))?
                .filter(|t| (0.0..=3600.0).contains(t))
            {
                message.push_str(&format!(" (probe answered in {elapsed:.1} s)"));
            }
            return Ok(("ready", format!("{message}.")));
        }
        if code != 0 && text(field(&value, "status")) == Some("error") {
            step(
                "pc-headless",
                if text(field(&value, "code")) == Some("PC_PROBE_FAILED") {
                    "probe-failed"
                } else {
                    "error"
                },
            );
            return Err(Error::stop(
                "needs-action",
                pc_llm_message(field(&value, "message")),
            ));
        }
        step("pc-headless", "error");
        Err(Error::stop(
            "needs-action",
            "pc-llm returned an unexpected result; check the headless switch before retrying.",
        ))
    }
}
