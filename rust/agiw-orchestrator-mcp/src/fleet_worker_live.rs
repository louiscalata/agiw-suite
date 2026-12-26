use crate::fleet;
use crate::fleet_jev_task::{Analyzers, Invocation};
use crate::fleet_local_pilot::{self as pilot, Pilot};
use crate::fleet_repo_patch_live::{execute_job, Config};
use crate::fleet_state::FleetError;
use crate::json::{PyStr, Value};
use crate::process::{ChildGuard, SurrogateOutcome};
use crate::windows_worker::{self as worker, Analysis, JobFailure, JobResult, Services};
use crate::{posix_path, python_str, tool_programs};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub type RepoPatch = dyn Fn(&Value, &Value, Option<&mut Analyzers<'_>>) -> JobResult + Send + Sync;

// windows_worker.py: def run_job(self, job)
fn argument<'a>(kwargs: &'a Value, name: &str) -> Result<&'a str, JobFailure> {
    kwargs
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| JobFailure {
            class: "TypeError",
            message: format!("missing {name}"),
        })
}

// windows_worker.py: def run_job(self, job)
pub fn repo_patch(checkout: &Path) -> Box<RepoPatch> {
    let root = checkout.join("preview-pilot");
    Box::new(move |payload, kwargs, pair| {
        let tmp_root =
            crate::urandom::gettempdir().map_err(|e| tool_programs::io_error(e, None))?;
        let report_store = pilot::report_store_path(&root, kwargs)?;
        let max_tokens = crate::mem_guard_common::int_in(
            kwargs.get("max_tokens"),
            pilot::MIN_MAX_TOKENS as i128,
            pilot::MAX_MAX_TOKENS as i128,
        )
        .map(|tokens| tokens as isize);
        let config = Config {
            model_endpoint: argument(kwargs, "model_endpoint")?,
            model: argument(kwargs, "model")?,
            model_timeout_s: crate::mem_guard_common::int_in(
                kwargs.get("model_timeout_s"),
                1,
                pilot::MAX_MODEL_TIMEOUT_S as i128,
            )
            .map(|seconds| seconds as usize),
            max_tokens,
            disable_thinking: matches!(kwargs.get("disable_thinking"), Some(Value::Bool(true))),
            allow_local_source: matches!(kwargs.get("allow_local_source"), Some(Value::Bool(true))),
            tmp_root: &tmp_root,
            report_store: &report_store,
        };
        match pair {
            Some(pair) => execute_job(
                payload,
                config,
                Some(&mut |phase, text| match phase {
                    "pre" => pair.pre(text),
                    "post" => pair.post(text),
                    _ => Err("JEV_ANALYZER_ERROR"),
                }),
            ),
            None => execute_job(payload, config, None),
        }
        .map_err(JobFailure::from)
    })
}

pub struct LiveServices {
    checkout: PathBuf,
    env: Value,
    versions: Mutex<HashMap<PyStr, u64>>,
    patch: Box<RepoPatch>,
}

impl LiveServices {
    // windows_worker.py: def __init__(self, worker_id, model, model_endpoint, receipt_dir, ...)
    pub fn new(checkout: &Path, patch: Box<RepoPatch>) -> Self {
        let mut env = tool_programs::pilot_env();
        for key in ["AGIW_JEV_TASK", "AGIW_JEV_TASK_TIMEOUT", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                env.set(key, Value::string(python_str::fsdecode(&value)));
            }
        }
        Self {
            checkout: checkout.to_owned(),
            env,
            versions: Mutex::default(),
            patch,
        }
    }

    // windows_worker.py: def main(argv=None)
    pub fn env(&self) -> &Value {
        &self.env
    }
}

// windows_worker.py: def load_token(path)
pub fn load_token(path: &str) -> Result<Vec<u8>, FleetError> {
    let Some(service) = path.strip_prefix(fleet::KEYCHAIN_PREFIX) else {
        return fleet::load_token_file(Path::new(&posix_path::pure(path)));
    };
    if !cfg!(target_os = "macos") {
        return Err(FleetError {
            code: fleet::REFUSED,
            message: "KEYCHAIN_UNAVAILABLE".into(),
        });
    }
    keychain_token(service, crate::process::run_inherited_bytes_with_error)
}

// windows_worker.py: def find_generic_password(service)
fn keychain_token(
    service: &str,
    mut run: impl FnMut(
        &[std::ffi::OsString],
        Duration,
        &mut Option<io::Error>,
    ) -> crate::process::Output<Vec<u8>>,
) -> Result<Vec<u8>, FleetError> {
    let mut spawn_error = None;
    let raw = fleet::find_generic_password(service, |args, timeout| {
        run(args, timeout, &mut spawn_error)
    })
    .map_err(|code| FleetError {
        code,
        message: if let Some(error) = spawn_error {
            crate::mem_guard_common::io_error_parts(&error, Some(Path::new("/usr/bin/security"))).1
        } else {
            match code {
                fleet::REFUSED => "KEYCHAIN_SERVICE_INVALID",
                "TIMEOUTEXPIRED" => "security timed out after 15 seconds",
                _ => "security find-generic-password failed",
            }
            .into()
        },
    })?;
    worker::load_token_bytes(true, None, &raw).map(Vec::from)
}

#[test]
// windows_worker.py: def load_token(path)
fn keychain_start_error() {
    use crate::fleet_repo_patch_live::suite_oracle::Oracle;
    let mut oracle = Oracle::new(include_str!("../tests/fleet_router_client_live.pyfragment"));
    let file = oracle.home.join("helper");
    std::fs::write(&file, b"").unwrap();
    for (errno, path) in [(13, file), (2, oracle.home.join("missing"))] {
        let failure = keychain_token("demo", |args, timeout, error| {
            assert_eq!(args[0], "/usr/bin/security");
            crate::process::run_inherited_bytes_with_error(&[&path], timeout, error)
        })
        .unwrap_err();
        assert_eq!(
            Value::Array(vec![
                Value::string(failure.code),
                Value::string(failure.message)
            ]),
            oracle.ask(&Value::object(vec![(
                "errno",
                Value::integer(errno.into())
            )]))
        );
    }
}

impl From<FleetError> for JobFailure {
    // windows_worker.py: def run_job(self, job)
    fn from(error: FleetError) -> Self {
        JobFailure {
            class: match error.code {
                fleet::REFUSED => "RefusedError",
                "REFUSED" => "Refused",
                "RUNTIMEERROR" => "RuntimeError",
                "TYPEERROR" => "TypeError",
                "JSONDECODEERROR" => "JSONDecodeError",
                "UNICODEENCODEERROR" => "UnicodeEncodeError",
                "RECURSIONERROR" => "RecursionError",
                "BADSTATUSLINE" => "BadStatusLine",
                code => crate::cli::class(code),
            },
            message: error.message,
        }
    }
}

impl Services for LiveServices {
    // windows_worker.py: def _git_commit()
    fn git(
        &self,
        args: &[&str],
        environment: (&str, &str),
        timeout: u64,
    ) -> io::Result<Option<String>> {
        let (git, args) = args.split_first().ok_or(io::ErrorKind::InvalidInput)?;
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(timeout))
            .ok_or(io::ErrorKind::InvalidInput)?;
        let child = ChildGuard(
            Command::new(git)
                .args(args)
                .env(environment.0, environment.1)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
        let out = tool_programs::collect_output(child, None, deadline)?;
        if !out.status.success() || !out.stderr.is_ascii() {
            return Ok(None);
        }
        Ok(String::from_utf8(out.stdout).ok())
    }

    // windows_worker.py: def ready(self)
    fn probe(&self, base_url: &str) -> Option<Value> {
        let (models, _) = pilot::detect_models(base_url, tool_programs::metadata).ok()?;
        Some(Value::Array(
            models.into_iter().map(Value::String).collect(),
        ))
    }

    // windows_worker.py: def run_job(self, job)
    fn execute(&self, program: &str, kwargs: &Value) -> JobResult {
        let url = argument(kwargs, "model_endpoint")?;
        let model = argument(kwargs, "model")?;
        let mut options = kwargs.clone();
        options.set("program", Value::string(program));
        let mut versions = self.versions.lock().expect("node versions");
        let mut pilot = Pilot {
            checkout: &self.checkout,
            root: &self.checkout.join("preview-pilot"),
            env: &self.env,
            windows: false,
            run: &mut tool_programs::run_pilot,
            getter: &mut tool_programs::metadata,
            clock: &|| self.time(),
            time_ns: &|| self.time_ns(),
            node_versions: std::mem::take(&mut *versions),
        };
        let result = pilot::execute(&mut pilot, "live", url, model, &options);
        *versions = pilot.node_versions;
        result.map_err(JobFailure::from)
    }

    // windows_worker.py: def run_job(self, job)
    fn repo_patch(
        &self,
        payload: &Value,
        kwargs: &Value,
        analysis: Option<&Analysis>,
    ) -> JobResult {
        let mut run = |request: Invocation<'_>| self.jev(request);
        let mut pair = analysis.map(|a| a.analyzers(&mut run));
        (self.patch)(payload, kwargs, pair.as_mut())
    }

    // fleet_jev_task.py: def _invoke(bin_path, phase, text, timeout, job_id, pre_id=None)
    fn jev(&self, request: Invocation<'_>) -> SurrogateOutcome {
        request.run()
    }
}
