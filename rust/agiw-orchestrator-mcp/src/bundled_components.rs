use crate::bundle_nisi::{source, verify_payload};
use crate::json::{self, Value};
use crate::process::{self, Outcome};
use crate::{python_str, urandom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const NODE_PATHS: [&str; 2] = ["/opt/homebrew/bin/node", "/usr/local/bin/node"];
const ENTRY: &str = "package/bin/nisi.mjs";
const PROBE: &str = "JSON.stringify({version:process.versions.node,arch:process.arch})";

// bundled_components.py: def payload_path()
pub fn payload_path(root: &Path) -> PathBuf {
    let bundled = root.join("nisi");
    if bundled.exists() {
        bundled
    } else {
        root.join("vendor/nisi")
    }
}

// bundled_components.py: def node_path()
fn executable(path: &Path) -> bool {
    path.is_file() && agiw_posix_sys::access_executable(path)
}

// bundled_components.py: def node_path()
pub fn node_path(nodes: &[PathBuf]) -> Option<&Path> {
    nodes
        .iter()
        .map(PathBuf::as_path)
        .find(|path| executable(path))
}

type Runner =
    dyn Fn(&[String], Option<&Path>, &[(String, String)], Duration) -> Outcome + Send + Sync;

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

// bundled_components.py: def status(self)
fn source_url() -> Value {
    let bytes = include_bytes!("../../../vendor/nisi/manifest.json");
    assert_eq!(
        crate::sha256::hexdigest(bytes),
        crate::bundle_nisi::MANIFEST_SHA256
    );
    let json::Parsed::Value(manifest) = crate::json_bytes::loads(bytes, json::LOADS) else {
        panic!("pinned manifest")
    };
    manifest
        .get("source_url")
        .expect("pinned source URL")
        .clone()
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    // bundled_components.py: def _run_check(self)
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove demo directory")
    }
}

// bundled_components.py: def _run_check(self)
fn checked_version(runtime: &Value) -> Option<&str> {
    let Value::String(found) = runtime.get("version")? else {
        return None;
    };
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

impl Default for BundledComponents {
    // bundled_components.py: def __init__(self)
    fn default() -> Self {
        let root = source().ancestors().nth(2).expect("root").to_path_buf();
        Self::new(
            root,
            NODE_PATHS.map(PathBuf::from).to_vec(),
            Arc::new(process::run),
        )
    }
}

impl BundledComponents {
    // bundled_components.py: def __init__(self)
    pub fn new(root: PathBuf, nodes: Vec<PathBuf>, run: Arc<Runner>) -> Self {
        Self {
            root,
            nodes,
            run,
            check: Arc::new(Mutex::new(state(
                "not-run",
                "The bundled Nisi self-check has not run.",
            ))),
        }
    }

    // bundled_components.py: def status(self)
    pub fn status(&self) -> Value {
        let verified = verify_payload(&payload_path(&self.root)).is_ok();
        let mut node = node_path(&self.nodes);
        let check = self.check.lock().expect("check lock").clone();
        if check.get("state") == Some(&Value::string("passed")) {
            if let Some(Value::String(path)) = check.get("nodePath") {
                let candidate = Path::new(path);
                if self.nodes.iter().any(|p| p == candidate) && executable(candidate) {
                    node = Some(candidate);
                }
            }
        }
        let nisi = Value::object(vec![
            ("version", Value::string("0.3.3")),
            (
                "integrity",
                Value::string(if verified { "verified" } else { "unavailable" }),
            ),
            ("license", Value::string("Apache-2.0")),
            ("includedByDefault", Value::Bool(verified)),
            (
                "entry",
                Value::string(
                    payload_path(&self.root)
                        .join(ENTRY)
                        .to_str()
                        .expect("entry path"),
                ),
            ),
            ("source", source_url()),
        ]);
        let node = Value::object(vec![
            ("found", Value::Bool(node.is_some())),
            (
                "path",
                node.map_or(Value::Null, |path| {
                    Value::string(path.to_str().expect("node path"))
                }),
            ),
            (
                "requirement",
                Value::string("Node.js 22 or newer (Apple silicon)"),
            ),
        ]);
        Value::object(vec![("nisi", nisi), ("node", node), ("check", check)])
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
        let result = self.demo().unwrap_or_else(|| {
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
        if node_path(&self.nodes).is_none() {
            return Some(state(
                "needs-node",
                "Install Node.js 22 or newer for Apple silicon, then run this check again.",
            ));
        }
        let scratch = Scratch(urandom::mkdtemp("agiw-nisi-check-"));
        let home = scratch.0.to_str().expect("scratch path");
        let env = [
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), home.into()),
            ("TMPDIR".into(), home.into()),
            ("LANG".into(), "en_US.UTF-8".into()),
        ];
        let read = |argv: &[String], timeout: u64| {
            let Outcome::Exited {
                code: Some(0),
                stdout,
                ..
            } = (self.run)(argv, Some(&scratch.0), &env, Duration::from_secs(timeout))
            else {
                return None;
            };
            match json::loads(&stdout, json::LOADS) {
                json::Parsed::Value(value) => Some(value),
                json::Parsed::Invalid => None,
                json::Parsed::TooDeep => panic!("RecursionError"),
            }
        };
        for candidate in &self.nodes {
            if !executable(candidate) {
                continue;
            }
            let path = candidate.to_str().expect("node path");
            let Some(runtime) = read(&[path.into(), "-p".into(), PROBE.into()], 5) else {
                continue;
            };
            let Some(version) = checked_version(&runtime) else {
                continue;
            };
            let entry = payload_path(&self.root).join(ENTRY);
            let report = read(
                &[
                    path.into(),
                    entry.to_str().expect("entry path").into(),
                    "demo".into(),
                ],
                20,
            )?;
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
            passed.set("nodePath", Value::string(path));
            passed.set("modelCalls", Value::integer(0));
            return Some(passed);
        }
        Some(state(
            "needs-node",
            "Nisi requires Node.js 22 or newer running natively on Apple silicon.",
        ))
    }
}
