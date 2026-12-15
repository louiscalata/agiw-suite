use crate::json::{self, Parsed, Value};
use crate::process::{self, Outcome};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MAX_STATUS: usize = 1024;
const CHECK_TIMEOUT: Duration = Duration::from_secs(35);
const CHECK_STATES: [(&str, &str); 8] = [
    ("connected", "The hosted Jev connection check succeeded."),
    (
        "not-configured",
        "Add a TypeSafe API key to enable the optional check.",
    ),
    ("auth-failed", "The TypeSafe API key was rejected."),
    (
        "rate-limited",
        "The hosted Jev service is rate limiting requests. Try again later.",
    ),
    (
        "network-error",
        "The hosted Jev connection could not be reached.",
    ),
    (
        "invalid-response",
        "The hosted Jev response did not match the expected format.",
    ),
    (
        "unavailable",
        "Secure Jev credential storage is unavailable.",
    ),
    ("error", "The hosted Jev connection could not be checked."),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialState {
    Unavailable,
    Unconfigured,
    Configured,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeState {
    NotRun,
    Checking,
    Finished,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credential {
    pub state: CredentialState,
    pub revision: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    pub state: ProbeState,
    pub revision: Option<String>,
    pub result: Option<String>,
}
// jev_connection.py: def _key_status(self) -> Credential
pub fn parse_key_status(return_code: Option<i32>, stdout: &[u8]) -> Credential {
    let unavailable = Credential {
        state: CredentialState::Unavailable,
        revision: None,
    };
    if return_code != Some(0) || stdout.len() > MAX_STATUS {
        return unavailable;
    }
    let Ok(text) = std::str::from_utf8(stdout) else {
        return unavailable;
    };
    let Parsed::Value(Value::Object(pairs)) = json::loads(text, json::LOADS) else {
        return unavailable;
    };
    let keys = pairs
        .iter()
        .map(|(key, _)| key.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    if keys.len() != 3
        || keys
            != ["available", "configured", "revision"]
                .into_iter()
                .collect()
    {
        return unavailable;
    }
    let configured = match pairs
        .iter()
        .rfind(|(k, _)| k == "configured")
        .map(|(_, v)| v)
    {
        Some(Value::Bool(v)) => *v,
        _ => return unavailable,
    };
    let available = match pairs
        .iter()
        .rfind(|(k, _)| k == "available")
        .map(|(_, v)| v)
    {
        Some(Value::Bool(v)) => *v,
        _ => return unavailable,
    };
    let revision = pairs.iter().rfind(|(k, _)| k == "revision").map(|(_, v)| v);
    if configured {
        let Some(Value::String(value)) = revision else {
            return unavailable;
        };
        if value.is_empty()
            || value.len() > 128
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b':' || b == b'-')
        {
            return unavailable;
        }
        if !available {
            return unavailable;
        }
        Credential {
            state: CredentialState::Configured,
            revision: Some(value.clone()),
        }
    } else if !matches!(revision, Some(Value::Null)) {
        unavailable
    } else {
        Credential {
            state: if available {
                CredentialState::Unconfigured
            } else {
                CredentialState::Unavailable
            },
            revision: None,
        }
    }
}

// jev_connection.py: def _transition_locked(self, event: str, *, credential: Credential | None = None, revision: str | None = None, result: str | None = None) -> None
pub fn transition_locked(
    association: &mut (Credential, Probe),
    event: &str,
    credential: Option<Credential>,
    revision: Option<&str>,
    result: Option<&str>,
) -> Result<(), &'static str> {
    let (current, probe) = association;
    match event {
        "reset" => {
            *current = Credential {
                state: CredentialState::Unavailable,
                revision: None,
            };
            *probe = Probe {
                state: ProbeState::NotRun,
                revision: None,
                result: None,
            };
        }
        "observe" => {
            let found = credential.expect("observe requires credential");
            if *current != found {
                *current = found;
                *probe = Probe {
                    state: ProbeState::NotRun,
                    revision: None,
                    result: None,
                };
            }
        }
        "start" => {
            assert_eq!(current.state, CredentialState::Configured);
            *probe = Probe {
                state: ProbeState::Checking,
                revision: current.revision.clone(),
                result: None,
            };
        }
        "finish" => {
            if probe.state == ProbeState::Checking
                && probe.revision.as_deref() == revision
                && current.revision.as_deref() == revision
            {
                *probe = Probe {
                    state: ProbeState::Finished,
                    revision: revision.map(str::to_string),
                    result: result.map(str::to_string),
                };
            }
        }
        _ => return Err("VALUEERROR"),
    }
    Ok(())
}

// jev_connection.py: def _snapshot_locked(self) -> dict[str, Any]
pub fn snapshot_locked(credential: &Credential, probe: &Probe) -> Value {
    let configured = credential.state == CredentialState::Configured;
    let (state, message) = match credential.state {
        CredentialState::Unavailable => ("unavailable", CHECK_STATES[6].1),
        CredentialState::Unconfigured => ("not-configured", CHECK_STATES[1].1),
        CredentialState::Configured => match probe.state {
            ProbeState::NotRun => ("idle", "Connection check has not been run."),
            ProbeState::Checking => ("checking", "Checking the hosted Jev connection."),
            ProbeState::Finished if probe.result.as_deref() == Some("start-failed") => {
                ("error", "The connection check could not be started.")
            }
            ProbeState::Finished => {
                let state = probe.result.as_deref().expect("finished result");
                let message = CHECK_STATES
                    .iter()
                    .find(|(key, _)| *key == state)
                    .expect("known result")
                    .1;
                (state, message)
            }
        },
    };
    Value::object(vec![
        ("configured", Value::Bool(configured)),
        ("state", Value::string(state)),
        ("message", Value::string(message)),
    ])
}

// jev_connection.py: def _run_probe(self, revision: str) -> None
pub fn parse_probe_result(return_code: Option<i32>, stdout: &[u8]) -> &'static str {
    if return_code != Some(0) || stdout.len() > MAX_STATUS {
        return "error";
    }
    let Ok(text) = std::str::from_utf8(stdout) else {
        return "error";
    };
    let Parsed::Value(Value::Object(pairs)) = json::loads(text, json::LOADS) else {
        return "error";
    };
    if pairs
        .iter()
        .map(|(key, _)| key.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        != 1
    {
        return "error";
    }
    match pairs.iter().rfind(|(key, _)| key == "state") {
        Some((key, Value::String(state)))
            if key == "state" && CHECK_STATES.iter().any(|(known, _)| known == state) =>
        {
            CHECK_STATES
                .iter()
                .find(|(known, _)| *known == state)
                .expect("known state")
                .0
        }
        _ => "error",
    }
}

// jev_connection.py: def _default_helper() -> Path | None
pub fn default_helper(module_file: &Path, system: &str) -> Option<PathBuf> {
    if system != "Darwin" {
        return None;
    }
    let module_file = resolve_path(module_file)?;
    let resources = module_file.parent()?;
    if resources.file_name()?.to_str()? != "Resources"
        || resources.parent()?.file_name()?.to_str()? != "Contents"
    {
        return None;
    }
    let candidate = resources.parent()?.join("MacOS").join("JevKeychain");
    candidate.is_file().then_some(candidate)
}

// jev_connection.py: def _default_helper() -> Path | None
fn resolve_path(path: &Path) -> Option<PathBuf> {
    if let Ok(resolved) = fs::canonicalize(path) {
        return Some(resolved);
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let name = absolute.file_name()?.to_os_string();
    let parent = absolute.parent()?;
    let resolved_parent = fs::canonicalize(parent).unwrap_or_else(|_| {
        let mut normalized = PathBuf::new();
        for component in parent.components() {
            match component {
                std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
                std::path::Component::RootDir => normalized.push(component.as_os_str()),
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    normalized.pop();
                }
                std::path::Component::Normal(part) => normalized.push(part),
            }
        }
        normalized
    });
    Some(resolved_parent.join(name))
}

// jev_connection.py: def _helper_command(self, command: str, *, timeout: float = 1.5) -> subprocess.CompletedProcess[bytes] | None
fn helper_command(
    helper: Option<&Path>,
    command: &str,
    timeout: Duration,
) -> Option<(Option<i32>, String)> {
    let path = helper?;
    let helper = path.to_str()?;
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    match process::run(
        &[helper.to_string(), command.to_string()],
        None,
        &[("PATH".to_string(), "/usr/bin:/bin".to_string())],
        timeout,
    ) {
        Outcome::Exited { code, stdout } => Some((code, stdout)),
        _ => None,
    }
}

impl JevConnection {
    // jev_connection.py: def __init__(self, helper_path: str | os.PathLike[str] | None = None)
    pub fn init(helper: Option<PathBuf>) -> JevConnection {
        let helper = helper.or_else(|| {
            if !cfg!(target_os = "macos") {
                return None;
            }
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.canonicalize().ok().or(Some(exe)))
                .and_then(|exe| {
                    exe.parent()?
                        .parent()
                        .map(|contents| contents.join("Resources/jev_connection.py"))
                })
                .and_then(|module_file| default_helper(&module_file, "Darwin"))
        });
        JevConnection {
            helper,
            association: Arc::new(Mutex::new((
                Credential {
                    state: CredentialState::Unavailable,
                    revision: None,
                },
                Probe {
                    state: ProbeState::NotRun,
                    revision: None,
                    result: None,
                },
            ))),
            worker: Mutex::new(None),
        }
    }

    // jev_connection.py: def status(self) -> dict[str, Any]
    pub fn status(&self) -> Value {
        let mut guard = self.association.lock().expect("Jev state lock");
        transition_locked(
            &mut guard,
            "observe",
            Some(key_status(self.helper.as_deref())),
            None,
            None,
        )
        .expect("observe transition");
        snapshot_locked(&guard.0, &guard.1)
    }

    // jev_connection.py: def request_check(self) -> dict[str, Any]
    pub fn request_check(&self) -> Value {
        let mut guard = self.association.lock().expect("Jev state lock");
        transition_locked(
            &mut guard,
            "observe",
            Some(key_status(self.helper.as_deref())),
            None,
            None,
        )
        .expect("observe transition");
        if guard.0.state != CredentialState::Configured {
            return snapshot_locked(&guard.0, &guard.1);
        }
        let mut worker_slot = self.worker.lock().expect("worker lock");
        if guard.1.state == ProbeState::Checking
            || worker_slot
                .as_ref()
                .is_some_and(|worker| !worker.is_finished())
        {
            return snapshot_locked(&guard.0, &guard.1);
        }
        transition_locked(&mut guard, "start", None, None, None).expect("start transition");
        let revision = guard.0.revision.clone().expect("configured revision");
        let state = Arc::clone(&self.association);
        let helper = self.helper.clone();
        let worker_revision = revision.clone();
        let spawned = thread::Builder::new()
            .name("JevConnectionCheck".to_string())
            .spawn(move || run_probe(state, helper, worker_revision));
        match spawned {
            Ok(worker) => *worker_slot = Some(worker),
            Err(_) => transition_locked(
                &mut guard,
                "finish",
                None,
                Some(&revision),
                Some("start-failed"),
            )
            .expect("finish transition"),
        }
        snapshot_locked(&guard.0, &guard.1)
    }
}

// jev_connection.py: def _key_status(self) -> Credential
fn key_status(helper: Option<&Path>) -> Credential {
    match helper_command(helper, "status-revision", Duration::from_millis(1500)) {
        Some((code, stdout)) => parse_key_status(code, stdout.as_bytes()),
        None => parse_key_status(None, &[]),
    }
}

// jev_connection.py: def _run_probe(self, revision: str) -> None
fn run_probe(state: Arc<Mutex<(Credential, Probe)>>, helper: Option<PathBuf>, revision: String) {
    let mut initial = state.lock().expect("Jev state lock");
    transition_locked(
        &mut initial,
        "observe",
        Some(key_status(helper.as_deref())),
        None,
        None,
    )
    .expect("observe transition");
    if initial.1.state != ProbeState::Checking || initial.0.revision.as_deref() != Some(&revision) {
        return;
    }
    drop(initial);
    let result = helper_command(helper.as_deref(), "check", CHECK_TIMEOUT)
        .map(|(code, output)| parse_probe_result(code, output.as_bytes()).to_string())
        .unwrap_or_else(|| "error".to_string());
    let mut guard = state.lock().expect("Jev state lock");
    transition_locked(
        &mut guard,
        "observe",
        Some(key_status(helper.as_deref())),
        None,
        None,
    )
    .expect("observe transition");
    transition_locked(&mut guard, "finish", None, Some(&revision), Some(&result))
        .expect("finish transition");
}

pub struct JevConnection {
    helper: Option<PathBuf>,
    association: Arc<Mutex<(Credential, Probe)>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}
