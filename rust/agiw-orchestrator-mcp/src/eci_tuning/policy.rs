use super::*;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

#[path = "unified_diff.rs"]
mod unified_diff;

// eci_tuning.py: def policy_path()
pub(crate) fn expand(path: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let path = crate::bundle_nisi::pure_path(path);
    let mut parts = path.components();
    let head = parts.next().expect("normalized path").as_os_str();
    if !head.as_encoded_bytes().starts_with(b"~") {
        return Ok(path);
    }
    let unresolved = || Error::new("RuntimeError", "Could not determine home directory.");
    let expanded = match home.filter(|_| head == "~") {
        Some(home) if home.as_os_str().is_empty() => PathBuf::from("/"),
        Some(home) => home.to_owned(),
        None => PathBuf::from(posix_path::expanduser(
            head.to_str().ok_or_else(unresolved)?,
            None,
        )),
    };
    if expanded.as_os_str().as_encoded_bytes().starts_with(b"~") {
        return Err(unresolved());
    }
    Ok(crate::bundle_nisi::pure_path(
        &expanded.join(parts.as_path()),
    ))
}

// eci_tuning.py: def policy_path()
pub(super) fn expanduser(path: &Path) -> Result<PathBuf> {
    let home = std::env::var_os("HOME");
    expand(path, home.as_deref().map(Path::new))
}

// eci_tuning.py: def policy_path()
pub fn policy_path_with(config: Option<&str>, home: Option<&str>) -> Result<PathBuf> {
    policy_paths(config.map(Path::new), home.map(Path::new))
}

// eci_tuning.py: def policy_path()
fn policy_paths(config: Option<&Path>, home: Option<&Path>) -> Result<PathBuf> {
    let default = expand(Path::new("~"), home)?.join(".config/agiw/eci-tuning.json");
    expand(config.unwrap_or(&default), home)
}

// eci_tuning.py: def policy_path()
pub fn policy_path() -> Result<PathBuf> {
    policy_paths(
        std::env::var_os("AGIW_ECI_TUNING_CONFIG")
            .as_deref()
            .map(Path::new),
        std::env::var_os("HOME").as_deref().map(Path::new),
    )
}

pub use read_policy_from as read_policy;

// CPython 3.13, Lib/pathlib/_abc.py: def exists(self, *, follow_symlinks=True)
fn policy_exists(path: &Path) -> Result<bool> {
    const ELOOP: i32 = if cfg!(target_os = "linux") { 40 } else { 62 };
    const EBADF: i32 = 9;
    match path.try_exists() {
        Err(e)
            if e.kind() == std::io::ErrorKind::NotADirectory
                || matches!(e.raw_os_error(), Some(ELOOP | EBADF)) =>
        {
            Ok(false)
        }
        result => result.map_err(|e| Error::io(e, path)),
    }
}

// eci_tuning.py: def read_policy(path=None)
pub fn read_policy_from(path: Option<&Path>, root: &Path) -> Result<Value> {
    let target = match path {
        Some(path) => path.to_owned(),
        None => policy_path()?,
    };
    let saved = policy_exists(&target)?;
    let mut policy = if saved {
        load(&target)?
    } else {
        load(&root.join("eci_tuning_routes.json"))?
    };
    if !equal(get(&policy, "schema_version"), &num(1))
        || !matches!(get(&policy, "routes"), Value::Object(_))
    {
        return Err(Error::validation("invalid routing policy"));
    }
    policy.set(
        "origin",
        s(if saved { "saved" } else { "bundled reference" }),
    );
    for task in ["general", "reasoning", "coding"] {
        let route = get(at(&policy, "routes"), task);
        if route != &Value::Null
            && !matches!(get(route,"status"),Value::String(status) if matches!(status.as_str(),Some("PROVISIONAL")|Some("NOT_COMPUTED")|Some("NOT_RUN")|Some("UNKNOWN")))
        {
            return Err(Error::validation("invalid route status"));
        }
    }
    Ok(policy)
}

// eci_tuning.py: def select_route(task_type, machine, policy=None)
pub fn select_route(
    task_type: &str,
    machine: &Value,
    policy: Option<&Value>,
    root: &Path,
) -> Result<Value> {
    let saved;
    let policy = match policy {
        Some(p) => p,
        None => {
            saved = read_policy(None, root)?;
            &saved
        }
    };
    let Some(routes) = mapping(policy)?.get("routes") else {
        return Ok(Value::Null);
    };
    let route = get(mapping(routes)?, task_type);
    if get(policy, "origin") == &s("bundled reference")
        || py_str(machine).to_lowercase() != "pc"
        || get(route, "machine") != &s("pc")
        || get(route, "status") != &s("PROVISIONAL")
    {
        Ok(Value::Null)
    } else {
        Ok(route.clone())
    }
}

// eci_tuning.py: def apply_policy(data, target, write=False)
fn write_policy(path: &Path, new: &str) -> Result<()> {
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent).map_err(|err| Error::io(err, parent))?;
    let (temp, mut file) = loop {
        let temp = parent.join(format!(
            ".eci-policy-{}",
            crate::urandom::token_hex(8).map_err(Error::entropy)?
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
        {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(Error::io(error, &temp)),
        }
    };
    let result = file
        .write_all(new.as_bytes())
        .map_err(|e| Error::io(e, &temp));
    drop(file);
    let result = result.and_then(|_| fs::rename(&temp, path).map_err(|e| Error::io(e, path)));
    if result.is_err() {
        drop(fs::remove_file(&temp));
    }
    result
}

// eci_tuning.py: def apply_policy(data, target, write=False)
pub fn apply_policy_with(
    data: &Value,
    target: &Path,
    write: bool,
    propose: impl FnOnce(&Value) -> Result<Value>,
) -> Result<String> {
    let path = expanduser(target)?;
    if path.is_symlink() {
        return Err(Error::validation("refusing a symlink config target"));
    }
    let old = if policy_exists(&path)? {
        read_text(&path, true)?
    } else {
        String::new()
    };
    let mut policy = if old.is_empty() {
        Value::Object(Vec::new())
    } else {
        parse_json(&old, false)?
    };
    if !matches!(policy, Value::Object(_)) {
        return Err(Error::validation("policy must be an object"));
    }
    let mut proposed = propose(data)?;
    let routes = required(&proposed, "routes")?;
    if !required(required(routes, "general")?, "model")?.truthy() {
        return Err(Error::new(
            "NoRecommendation",
            "No recommendation is available; policy unchanged.",
        ));
    }
    let mut merged = policy
        .get("routes")
        .cloned()
        .unwrap_or(Value::Object(Vec::new()));
    if !matches!(merged, Value::Object(_)) {
        return Err(Error::validation("routes must be an object"));
    }
    for (task, route) in pairs(routes) {
        merged.set(task, route.clone());
    }
    proposed.set("routes", merged);
    for (key, value) in pairs(&proposed) {
        if key != "nisi_mac" {
            policy.set(key, value.clone());
        }
    }
    if !policy.contains_key("nisi_mac") {
        policy.set("nisi_mac", required(&proposed, "nisi_mac")?.clone());
    }
    ensure_finite(&policy)?;
    let new = json::dumps(&policy, INDENT) + "\n";
    if new == old {
        return Ok(String::new());
    }
    let diff = unified_diff::diff(&old, &new);
    if write {
        write_policy(&path, &new)?;
    }
    Ok(diff)
}

// eci_tuning.py: def apply_policy(data, target, write=False)
pub fn apply_policy(data: &Value, target: &Path, write: bool) -> Result<String> {
    apply_policy_with(data, target, write, |data| {
        recommend_at(data, MODULE_FRAMES + 2)
    })
}
