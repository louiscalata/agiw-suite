use super::*;
use crate::auto_unload::router_problem;
use crate::inference_collect::{self, Outcome};
use crate::mem_guard::source;
use crate::model_control::{ControlError, GuardExit};
use crate::python_casefold::casefold;
use crate::telemetry_live::{observe_retry, private_dir, safe_file};
use agiw_posix_sys::{getuid, O_NOFOLLOW, O_NONBLOCK};
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

static SEEN: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(Mutex::default);
static HOLDS: AtomicUsize = AtomicUsize::new(0);

// server.py: def note_suppressed(where, exc)
pub fn note_suppressed(place: &str, class: &str) -> Option<Value> {
    let class = match class {
        "REGISTRYERROR" => "RegistryError",
        other => crate::server_peer_live::exception_class(other),
    };
    SEEN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert((place.to_owned(), class.to_owned()))
        .then(|| Value::object(vec![("suppressed", s(place)), ("reason", s(class))]))
}

// server.py: def note_suppressed(where, exc)
pub(super) fn write_diagnostic(output: &mut dyn Write, row: Value) {
    let line = crate::json::dumps(&row, crate::fleet_jev::DUMPS);
    let _ = writeln!(output, "{line}").and_then(|()| output.flush());
}

// server.py: def note_suppressed(where, exc)
pub(crate) fn stderr_diagnostic(row: Value) {
    write_diagnostic(&mut io::stderr().lock(), row);
}

// server.py: def memory_guard(**options)
pub fn memory_guard<G>(
    build: impl FnOnce() -> Result<G, &'static str>,
    diagnostic: impl FnOnce(Value),
) -> Option<G> {
    match build() {
        Ok(guard) => Some(guard),
        Err(class) => {
            if let Some(row) = note_suppressed("memory_guard", class) {
                diagnostic(row);
            }
            None
        }
    }
}

// server.py: def memory_route_context(data)
pub fn memory_route_context(data: &Value) -> (Option<Value>, bool) {
    let nisi = list(data, "components")
        .iter()
        .find(|r| string(r, "id") == Some("nisi"))
        .unwrap_or(const { &Null });
    let live = string(nisi, "state") == Some("in-use")
        || string(get(data, "pipeline"), "status") == Some("running");
    let (Some(author), Some(reviewer)) = (
        get(nisi, "authorModel").as_pystr(),
        get(nisi, "reviewerModel").as_pystr(),
    ) else {
        return (None, live);
    };
    if string(nisi, "state") != Some("ready")
        || author.strip().is_empty()
        || reviewer.strip().is_empty()
        || author.map_utf8(casefold) == reviewer.map_utf8(casefold)
    {
        return (None, live);
    }
    let rows = list(data, "models");
    if (get(data, "models").truthy() && rows.is_empty())
        || rows.iter().any(|r| !matches!(r, Object(_)))
    {
        let class = match get(data, "models") {
            Array(_) | Object(_) | Value::String(_) => "AttributeError",
            _ => "TypeError",
        };
        if let Some(row) = note_suppressed("memory_route_context.pair", class) {
            stderr_diagnostic(row);
        }
        return (None, live);
    }
    let mut pair = Object(vec![
        (author.clone(), s("author")),
        (reviewer.clone(), s("reviewer")),
    ]);
    for (key, role) in [(author, "author"), (reviewer, "reviewer")] {
        let aliases: Vec<_> = rows
            .iter()
            .filter(|r| {
                !get(r, "representedByInstances").truthy()
                    && get(r, "modelKey").as_pystr() == Some(key)
            })
            .filter_map(|r| get(r, "id").as_pystr())
            .collect();
        if !aliases.is_empty() {
            if let Object(fields) = &mut pair {
                // An author instance id can equal the reviewer key; keep that author entry.
                fields.retain(|(name, held)| name != key || held != &s(role));
            }
            for alias in aliases {
                pair.set(alias, s(role));
            }
        }
    }
    (Some(pair), live)
}

// server.py: def memory_sample(guard, data)
pub fn memory_sample(
    data: &Value,
    now: f64,
    sample: impl FnOnce(&Value, Option<&[Value]>, Option<&Value>, bool) -> Option<(Value, Value)>,
) -> (Value, Value) {
    let fallback = || {
        (
            unknown_block(now, "memory probes failed"),
            source("unavailable", "Memory probes failed"),
        )
    };
    let (pair, live) = memory_route_context(data);
    let gpu = get(data, "macGpu");
    if !matches!(data, Object(_))
        || (gpu.truthy() && !matches!(gpu, Object(_)))
        || (get(data, "sources").truthy() && !matches!(get(data, "sources"), Array(_)))
    {
        return fallback();
    }
    let Ok(states) = source_states(list(data, "sources")) else {
        return fallback();
    };
    let models = list(data, "models");
    let Ok(inventory) = inventory_is_known(models, &states) else {
        return fallback();
    };
    // Python reads the rows of a malformed `models` only when a source is live.
    let rows = get(data, "models");
    if inventory && rows.truthy() && !matches!(rows, Array(_)) {
        return fallback();
    }
    let known = inventory.then(|| {
        models
            .iter()
            .filter(|r| !get(r, "representedByInstances").truthy())
            .cloned()
            .collect::<Vec<_>>()
    });
    sample(
        get(gpu, "allocatedBytes"),
        known.as_deref(),
        pair.as_ref(),
        live,
    )
    .unwrap_or_else(fallback)
}

// server.py: def fresh_route()
pub fn fresh_route(
    now: f64,
    observe: impl FnOnce(f64) -> Outcome<Value>,
    pipeline: impl FnOnce(f64, &Value) -> Outcome<(Value, Value)>,
    mode: impl FnOnce(f64, &Value, &Value) -> Outcome<Value>,
) -> Outcome<Value> {
    let observed = inference_collect::iso(&Float(now))?;
    let router = observe(now)?;
    let (pipeline, _) = pipeline(now, &router)?;
    Ok(Value::object(vec![
        ("pipeline", pipeline),
        ("onlineCodeMode", mode(now, &observed, &router)?),
    ]))
}

struct RouterHold;

impl Drop for RouterHold {
    // telemetry.py: def monitor_router_hold()
    fn drop(&mut self) {
        HOLDS.fetch_sub(1, Ordering::SeqCst);
    }
}

// telemetry.py: def _monitor_holds_router_owner()
pub fn monitor_holds_router_owner() -> bool {
    HOLDS.load(Ordering::SeqCst) > 0
}

// server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
pub fn router_unload_guard(
    path: &Path,
    route_read: impl FnOnce() -> Outcome<Value>,
    install_read: impl FnOnce(&Path) -> Value,
) -> Result<GuardExit, ControlError> {
    let refuse = |message: &str| ControlError::new(409, format!("{message}; auto-unload stopped."));
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let uid = getuid();
    if private_dir(root, uid).as_deref() != Ok("ok") {
        return Err(refuse(
            "Router admission directory is unavailable or unsafe",
        ));
    }
    HOLDS.fetch_add(1, Ordering::SeqCst);
    let mark = RouterHold;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
        .map_err(|_| refuse("Router admission lock is unavailable"))?;
    let held = lock
        .metadata()
        .map_err(|_| refuse("Router admission lock is unavailable"))?;
    if !held.is_file() || held.uid() != uid || held.mode() & 0o077 != 0 || held.nlink() != 1 {
        return Err(refuse("Router admission lock is unsafe"));
    }
    lock.try_lock()
        .map_err(|_| refuse("Router admission is busy"))?;
    let current = path
        .symlink_metadata()
        .map_err(|_| refuse("Router admission lock changed"))?;
    if (current.dev(), current.ino(), current.nlink()) != (held.dev(), held.ino(), 1) {
        return Err(refuse("Router admission lock changed"));
    }
    let install = install_read(root);
    if get(&install, "inProgress") != &Bool(false) {
        return Err(refuse("Router install state is unavailable"));
    }
    match string(&install, "state") {
        Some("installed") => {
            let (_, fence) = observe_retry(
                &root.join("install-fence.json"),
                1024,
                &mut |path, limit| safe_file(path, limit, uid),
                &mut std::thread::sleep,
            );
            let bound = get(fence.as_ref().unwrap_or(const { &Null }), "ownerLock");
            if get(&install, "ownerLockBound") != &Bool(true)
                || !matches!(bound,Object(fields) if fields.len()==2)
                || !crate::fleet_state::equal(get(bound, "dev"), &Value::integer(held.dev().into()))
                || !crate::fleet_state::equal(get(bound, "ino"), &Value::integer(held.ino().into()))
            {
                return Err(refuse(
                    "Router owner lock is not bound to the installed code",
                ));
            }
        }
        Some("absent" | "rolled-back") => {}
        _ => return Err(refuse("Router install state is not ready")),
    }
    let problem = route_read()
        .ok()
        .and_then(|fresh| {
            router_problem(get(&fresh, "pipeline"), get(&fresh, "onlineCodeMode")).ok()
        })
        .unwrap_or_else(|| Some("fresh router read failed".into()));
    if let Some(reason) = problem {
        return Err(ControlError::new(
            409,
            PyStr::from("Router is not quiet (") + &reason + "); auto-unload stopped.",
        ));
    }
    Ok(Box::new(move || {
        drop(lock);
        drop(mark);
        Ok(())
    }))
}

// server.py: def _verified_direct_lmstudio_port(snapshot)
pub fn verified_direct_lmstudio_port(snapshot: &Value) -> Option<u16> {
    let mut rows = list(snapshot, "sources")
        .iter()
        .filter(|row| string(row, "id") == Some("lmstudio-api"));
    let source = rows.next()?;
    if rows.next().is_some()
        || string(source, "state") != Some("live")
        || string(source, "route") != Some("direct")
    {
        return None;
    }
    let digits = string(source, "endpoint")?.strip_prefix("127.0.0.1:")?;
    if digits.starts_with('0') || digits.len() > 5 || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

// server.py: def _verified_direct_lmstudio_listener(snapshot)
pub fn verified_direct_lmstudio_listener(snapshot: &Value) -> Option<(Value, PyStr)> {
    verified_direct_lmstudio_port(snapshot)?;
    let source = list(snapshot, "sources")
        .iter()
        .find(|row| string(row, "id") == Some("lmstudio-api"))?;
    let owner = get(source, "verifiedListener");
    let pid = get(owner, "pid");
    let executable = get(owner, "executable").as_pystr()?;
    if string(owner, "kind") != Some("lmstudio")
        || !matches!(pid,Value::Integer(n) if n!="0"&&!n.starts_with('-'))
        || executable.is_empty()
    {
        return None;
    }
    Some((pid.clone(), executable.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{loads, Parsed, LOADS};

    fn parse(text: &str) -> Value {
        match loads(text, LOADS) {
            Parsed::Value(value) => value,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    // server.py: def memory_sample(guard, data)
    fn malformed_models_without_a_live_source_are_still_sampled() {
        let data = parse(r#"{"models":true,"sources":[],"macGpu":{"allocatedBytes":42}}"#);
        let mut sampled = false;
        memory_sample(&data, 0.0, |gpu, models, _, _| {
            sampled = gpu == &parse("42") && models.is_none();
            None
        });
        assert!(sampled);
    }

    #[test]
    // server.py: def memory_route_context(data)
    fn an_author_alias_equal_to_the_reviewer_key_stays() {
        let data = parse(
            r#"{"components":[{"id":"nisi","state":"ready","authorModel":"A","reviewerModel":"B"}],
                "models":[{"id":"B","modelKey":"A"},{"id":"b-inst","modelKey":"B"}]}"#,
        );
        assert_eq!(
            memory_route_context(&data),
            (Some(parse(r#"{"B":"author","b-inst":"reviewer"}"#)), false)
        );
    }
}
