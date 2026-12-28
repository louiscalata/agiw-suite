use crate::bundle_nisi::{pure_path, source, verify_payload};
use crate::json::{self, Value};
use crate::orchestrator::NISI_REPO;
use crate::process::{self, Outcome};
use crate::python_str::{self, fsdecode};
use crate::urandom;
use agiw_posix_sys::tempfile;
use std::ffi::OsString;
use std::fs::{File, Permissions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(test)]
mod tests;

pub const NODE_PATHS: [&str; 2] = ["/opt/homebrew/bin/node", "/usr/local/bin/node"];
const VERSION: &str = "0.3.3";
const ENTRY: &str = "package/bin/nisi.mjs";
const PROBE: &str = "JSON.stringify({version:process.versions.node,arch:process.arch})";

// bundled_components.py: def payload_path()
pub fn payload_path(root: &Path) -> PathBuf {
    let bundled = root.join("nisi");
    if bundled.exists() {
        bundled
    } else {
        source(root)
    }
}

// bundled_components.py: def node_path()
fn executable(path: &Path) -> io::Result<bool> {
    Ok(
        crate::posix_path::predicate_stat(path)?.is_some_and(|info| info.is_file())
            && agiw_posix_sys::access_executable(path),
    )
}

// bundled_components.py: def node_path()
pub fn node_path(nodes: &[PathBuf]) -> io::Result<Option<&Path>> {
    for path in nodes {
        if executable(path)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

type Runner =
    dyn Fn(&[OsString], Option<&Path>, &[(OsString, OsString)], Duration) -> Outcome + Send + Sync;

#[derive(Clone)]
pub struct BundledComponents {
    root: PathBuf,
    nodes: Vec<PathBuf>,
    run: Arc<Runner>,
    check: Arc<Mutex<Value>>,
}

// bundled_components.py: def __init__(self)
fn state(name: &str, message: &str) -> Value {
    Value::object(vec![
        ("state", Value::string(name)),
        ("message", Value::string(message)),
    ])
}

struct Scratch(PathBuf);

enum Step {
    Scan,
    Unlink,
    Rmdir,
}

#[derive(Clone)]
enum Scope {
    Child,
    Root,
    Repeated,
}

#[derive(Clone)]
struct ScratchEntry {
    path: PathBuf,
    parent: Option<Rc<File>>,
    scope: Scope,
}

impl ScratchEntry {
    // shutil.py: def _rmtree_safe_fd(stack, onexc)
    fn scan(&self, stack: &mut Vec<(Self, Step)>) -> io::Result<()> {
        let dir = if let Some(parent) = &self.parent {
            let name = self.path.file_name().ok_or(ErrorKind::InvalidInput)?;
            agiw_posix_sys::openat_read(parent, name, true)
        } else {
            File::options()
                .read(true)
                .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_DIRECTORY)
                .open(&self.path)
        }?;
        let entries = tempfile::scandir(&dir)?;
        let dir = Rc::new(dir);
        stack.push((self.clone(), Step::Rmdir));
        let mut files = Vec::new();
        for (name, directory) in entries {
            let child = Self {
                path: self.path.join(name),
                parent: Some(dir.clone()),
                scope: Scope::Child,
            };
            if directory {
                stack.push((child, Step::Scan));
            } else {
                files.push((child, Step::Unlink));
            }
        }
        stack.extend(files.into_iter().rev());
        Ok(())
    }

    // shutil.py: def _rmtree_safe_fd(stack, onexc)
    fn remove(&self, directory: bool) -> io::Result<()> {
        if let Some(parent) = &self.parent {
            let name = self.path.file_name().ok_or(ErrorKind::InvalidInput)?;
            if directory {
                tempfile::rmdir_at(parent, name)
            } else {
                tempfile::unlink_at(parent, name)
            }
        } else if directory {
            std::fs::remove_dir(&self.path)
        } else {
            std::fs::remove_file(&self.path)
        }
    }

    // tempfile.py: def onexc(func, path, exc, direntry=None, dir_fd=None)
    fn retry(&mut self, error: io::Error) -> io::Result<bool> {
        if !matches!(
            error.kind(),
            ErrorKind::PermissionDenied | ErrorKind::IsADirectory
        ) || matches!(self.scope, Scope::Repeated)
        {
            return Err(error);
        }
        if let (Scope::Child, Some(parent)) = (&self.scope, &self.parent) {
            #[cfg(target_os = "macos")]
            tempfile::reset_flags(self.path.parent().ok_or(ErrorKind::InvalidInput)?)?;
            parent.set_permissions(Permissions::from_mode(0o700))?;
        }
        tempfile::reset_perms_at(self.parent.as_deref(), &self.path)?;
        match self.remove(false) {
            Ok(()) => return Ok(false),
            Err(e) if e.kind() == ErrorKind::IsADirectory => {}
            Err(e) if e.kind() == ErrorKind::PermissionDenied && self.path.is_dir() => {}
            Err(e) => return Err(e),
        }
        self.scope = match self.scope {
            Scope::Child => Scope::Root,
            _ => Scope::Repeated,
        };
        Ok(true)
    }
}

// tempfile.py: def _rmtree(cls, name, ignore_errors=False, repeated=False, dir_fd=None, fullname=None)
fn remove_scratch(path: &Path) -> io::Result<()> {
    let root = ScratchEntry {
        path: path.to_owned(),
        parent: None,
        scope: Scope::Root,
    };
    let mut stack = vec![(root, Step::Scan)];
    while let Some((mut entry, step)) = stack.pop() {
        let result = match step {
            Step::Unlink => entry.remove(false),
            Step::Rmdir => entry.remove(true),
            Step::Scan => entry.scan(&mut stack),
        };
        if let Err(error) = result {
            match entry.retry(error) {
                Ok(true) => stack.push((entry, Step::Scan)),
                Ok(false) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

impl Drop for Scratch {
    // bundled_components.py: def _run_check(self)
    fn drop(&mut self) {
        let _ = remove_scratch(&self.0);
    }
}

// bundled_components.py: def _run_check(self)
fn checked_version(runtime: &Value) -> Option<&str> {
    let found = runtime.get("version")?.as_str()?;
    let components: Vec<_> = found.split('.').collect();
    if components.len() != 3
        || !components
            .iter()
            .all(|s| !s.is_empty() && s.chars().all(|c| python_str::decimal_value(c).is_some()))
        || python_str::int_from_str(components[0])? < 22
        || runtime.get("arch") != Some(&Value::string("arm64"))
    {
        return None;
    }
    Some(found)
}

impl BundledComponents {
    // bundled_components.py: def __init__(self)
    pub fn with_defaults(root: &Path) -> Self {
        Self::new(
            root,
            NODE_PATHS.map(PathBuf::from).to_vec(),
            Arc::new(process::run_os),
        )
    }

    // bundled_components.py: def __init__(self)
    pub fn new(root: &Path, nodes: Vec<PathBuf>, run: Arc<Runner>) -> Self {
        Self {
            root: root.to_path_buf(),
            // bundled_components.py: NODE_PATHS holds pathlib.Path objects before node_path().
            nodes: nodes.into_iter().map(|node| pure_path(&node)).collect(),
            run,
            check: Arc::new(Mutex::new(state(
                "not-run",
                "The bundled Nisi self-check has not run.",
            ))),
        }
    }

    // bundled_components.py: def status(self)
    pub fn status(&self) -> Value {
        self.try_status().unwrap_or_else(|e| {
            Value::object(vec![
                (
                    "error",
                    Value::string(crate::mem_guard_common::os_error(&e, None, None).code()),
                ),
                (
                    "check",
                    self.check.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                ),
            ])
        })
    }

    // bundled_components.py: def status(self)
    pub fn try_status(&self) -> io::Result<Value> {
        let verified = verify_payload(&payload_path(&self.root)).is_ok();
        let mut node = node_path(&self.nodes)?;
        let check = self.check.lock().expect("check lock").clone();
        if check.get("state") == Some(&Value::string("passed")) {
            if let Some(path) = check.get("nodePath").and_then(Value::as_pystr) {
                if let Some(candidate) =
                    self.nodes.iter().find(|p| &fsdecode(p.as_os_str()) == path)
                {
                    if executable(candidate)? {
                        node = Some(candidate);
                    }
                }
            }
        }
        let nisi = Value::object(vec![
            ("version", Value::string(VERSION)),
            (
                "integrity",
                Value::string(if verified { "verified" } else { "unavailable" }),
            ),
            ("license", Value::string("Apache-2.0")),
            ("includedByDefault", Value::Bool(verified)),
            (
                "entry",
                Value::string(fsdecode(payload_path(&self.root).join(ENTRY).as_os_str())),
            ),
            (
                "source",
                Value::string(format!(
                    "https://github.com/{NISI_REPO}/releases/tag/v{VERSION}"
                )),
            ),
        ]);
        let node = Value::object(vec![
            ("found", Value::Bool(node.is_some())),
            (
                "path",
                node.map_or(Value::Null, |path| {
                    Value::string(fsdecode(path.as_os_str()))
                }),
            ),
            (
                "requirement",
                Value::string("Node.js 22 or newer (Apple silicon)"),
            ),
        ]);
        Ok(Value::object(vec![
            ("nisi", nisi),
            ("node", node),
            ("check", check),
        ]))
    }

    // bundled_components.py: def request_check(self)
    pub fn request_check(&self) -> Value {
        self.request_check_with(|owner| {
            std::thread::Builder::new()
                .name("nisi-bundle-check".into())
                .spawn(move || owner.run_check())
                .is_ok()
        })
    }

    // bundled_components.py: def request_check(self)
    pub fn request_check_with(&self, start: impl FnOnce(Self) -> bool) -> Value {
        let running = state(
            "running",
            "Checking the bundled Nisi workflow. No model call.",
        );
        {
            let mut check = self.check.lock().expect("check lock");
            if check.get("state") == Some(&Value::string("running")) {
                return check.clone();
            }
            *check = running.clone();
        }
        if !start(self.clone()) {
            let failed = state("failed", "The Nisi self-check could not start. Try again.");
            *self.check.lock().expect("check lock") = failed.clone();
            return failed;
        }
        running
    }

    // bundled_components.py: def _run_check(self)
    pub fn run_check(&self) {
        let result = crate::catch_panic(|| self.demo())
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                state(
                    "failed",
                    "Nisi self-check failed; the external router was not changed.",
                )
            });
        *self.check.lock().expect("check lock") = result;
    }

    // bundled_components.py: def _run_check(self)
    fn demo(&self) -> Option<Value> {
        verify_payload(&payload_path(&self.root)).ok()?;
        if node_path(&self.nodes).ok()?.is_none() {
            return Some(state(
                "needs-node",
                "Install Node.js 22 or newer for Apple silicon, then run this check again.",
            ));
        }
        let scratch = Scratch(urandom::mkdtemp("agiw-nisi-check-").ok()?);
        self.demo_in(&scratch.0)
    }

    // bundled_components.py: def _run_check(self)
    fn demo_in(&self, scratch: &Path) -> Option<Value> {
        let env = [
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), scratch.into()),
            ("TMPDIR".into(), scratch.into()),
            ("LANG".into(), "en_US.UTF-8".into()),
        ];
        enum Read {
            Value(Value),
            Next,
            Stop,
        }
        let read = |argv: &[OsString], timeout: u64| {
            let Outcome::Exited {
                code: Some(0),
                stdout,
                ..
            } = (self.run)(argv, Some(scratch), &env, Duration::from_secs(timeout))
            else {
                return Read::Next;
            };
            match json::loads(&stdout, json::LOADS) {
                json::Parsed::Value(value) => Read::Value(value),
                json::Parsed::Invalid => Read::Next,
                json::Parsed::TooDeep => Read::Stop,
            }
        };
        for candidate in &self.nodes {
            if !executable(candidate).ok()? {
                continue;
            }
            let path = candidate.as_os_str();
            let runtime = match read(&[path.into(), "-p".into(), PROBE.into()], 5) {
                Read::Value(value) => value,
                Read::Next => continue,
                Read::Stop => return None,
            };
            let Some(version) = checked_version(&runtime) else {
                continue;
            };
            let entry = payload_path(&self.root).join(ENTRY);
            let report = match read(&[path.into(), entry.into_os_string(), "demo".into()], 20) {
                Read::Value(value) => value,
                Read::Next | Read::Stop => return None,
            };
            if report.get("outcome") != Some(&Value::string("COMPLETED"))
                || report.get("reportStored") != Some(&Value::Bool(true))
                || report.get("modelCalls") != Some(&Value::integer(0))
            {
                return None;
            }
            let mut passed = state(
                "passed",
                "Nisi 0.3.3 passed its fixed workflow self-check. No model was called.",
            );
            passed.set("nodeVersion", Value::string(version));
            passed.set("nodePath", Value::string(fsdecode(path)));
            passed.set("modelCalls", Value::integer(0));
            return Some(passed);
        }
        Some(state(
            "needs-node",
            "Nisi requires Node.js 22 or newer running natively on Apple silicon.",
        ))
    }
}
