use crate::eci_fast_check::values::{array, get, num, s, text};
use crate::inference_collect::{self, loopback_get, Fetch, Outcome, ProbeError, Reply, TimedFetch};
use crate::inference_stats::{expire_map, machine_node, make_node, record, type_name};
use crate::json::{self, PyStr, Value};
use crate::machine_state::utc_iso;
use crate::mem_guard_common::{int_in, number, py_str};
use crate::python_str::{isprintable, repr};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use Value::{Array, Bool, Float, Integer, Null, Object, String as Text};

pub const MAX_MACHINES: usize = 32;
pub const MAX_LANES: usize = 64;
pub const MAX_CONFIG_BYTES: usize = 65536;
pub const PROBE_INTERVAL: f64 = 3.0;
pub const PROTECTED_PORTS: [i128; 8] = [8081, 1234, 1235, 8080, 11434, 18082, 8768, 8769];
const ID_RULE: &str = "must start with a lowercase ASCII letter, followed by up to 15 lowercase ASCII letters, digits, underscores or hyphens";
const LABEL_RULE: &str =
    "must be 1 to 80 ASCII letters, digits, spaces, periods, underscores or hyphens";
const WORKERS: usize = 8;

// remote_machines.py: def _number(value)
pub fn is_number(value: &Value) -> bool {
    matches!(value, Integer(_)) || matches!(value, Float(f) if f.is_finite())
}

// remote_machines.py: def _invalid(machine_id, field, value, rule, lane_id=None)
fn value_error(message: &str) -> ProbeError {
    ProbeError {
        code: "VALUEERROR",
        message: message.into(),
    }
}

// remote_machines.py: def _invalid(machine_id, field, value, rule, lane_id=None)
fn representation(value: &Value) -> String {
    match value {
        Text(t) => repr(t),
        _ => py_str(Some(value)),
    }
}

// remote_machines.py: def validate_config(document)
pub(crate) fn valid_id(id: &str) -> bool {
    id.len() <= 16
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

// remote_machines.py: def validate_config(document)
fn identity_label(entry: &Value) -> Value {
    if let Object(_) = entry {
        entry.get("id").cloned().unwrap_or_else(|| s("<missing>"))
    } else {
        s("<unavailable>")
    }
}

struct Location<'a> {
    machine: &'a Value,
    lane: Option<&'a Value>,
    speculative: bool,
}

impl Location<'_> {
    // remote_machines.py: def _invalid(machine_id, field, value, rule, lane_id=None)
    fn invalid(
        &self,
        field: &(impl json::text::Text + ?Sized),
        value: &Value,
        rule: &str,
    ) -> ProbeError {
        let mut location = format!("machine {}", representation(self.machine));
        if let Some(lane) = self.lane.filter(|id| **id != Null) {
            location.push_str(&format!(", lane {}", representation(lane)));
        }
        let prefix = if self.speculative { "speculative " } else { "" };
        value_error(&format!(
            "{location}, {prefix}field {}, value {}: {rule}",
            repr(field),
            representation(value)
        ))
    }

    // remote_machines.py: def _fields(value, required, optional, machine_id, field, lane_id=None)
    fn fields(
        &self,
        value: &Value,
        required: &[&str],
        optional: &[&str],
        field: &str,
    ) -> Outcome<()> {
        let Object(pairs) = value else {
            return Err(self.invalid(field, value, "must be an object"));
        };
        if let Some(key) = required.iter().filter(|k| !value.contains_key(*k)).min() {
            return Err(self.invalid(key, &s("<missing>"), "required field"));
        }
        if let Some((key, val)) = pairs
            .iter()
            .filter(|(k, _)| {
                !k.as_str().is_some_and(|s| required.contains(&s))
                    && !k.as_str().is_some_and(|s| optional.contains(&s))
            })
            .min_by_key(|(k, _)| repr(k))
        {
            return Err(self.invalid(key, val, "field is not allowed"));
        }
        Ok(())
    }

    // remote_machines.py: def validate_config(document)
    fn id_and_label(&self, id: &Value, label: &Value, seen: &mut HashSet<String>) -> Outcome<()> {
        if !matches!(id.as_str(), Some(t) if valid_id(t)) {
            return Err(self.invalid("id", id, ID_RULE));
        }
        if !seen.insert(text(id).into()) {
            let rule = if self.lane.is_some() {
                "lane id must be unique within its machine"
            } else {
                "machine id must be unique"
            };
            return Err(self.invalid("id", id, rule));
        }
        if !matches!(label.as_str(), Some(t) if (1..=80).contains(&t.len()) && t.bytes().all(|c| c.is_ascii_alphanumeric() || b" ._-".contains(&c)))
        {
            return Err(self.invalid("label", label, LABEL_RULE));
        }
        Ok(())
    }

    // speculative_config.py: def _validate_enum_field(spec, machine_id, lane_id, field, allowed)
    fn enum_field(&self, spec: &Value, key: &str, allowed: &[&str]) -> Outcome<()> {
        let value = get(spec, key);
        if matches!(value, Object(_) | Array(_)) {
            return Err(ProbeError {
                code: "TYPEERROR",
                message: format!("unhashable type: '{}'", type_name(value)).into(),
            });
        }
        if value != &Null
            && !matches!(value, Text(t) if t.as_str().is_some_and(|s| allowed.contains(&s)))
        {
            let choices = allowed.iter().map(repr).collect::<Vec<_>>().join(", ");
            return Err(self.invalid(key, value, &format!("must be one of [{choices}]")));
        }
        Ok(())
    }

    // speculative_config.py: def _validate_nonempty_string(spec, machine_id, lane_id, field)
    fn nonempty(&self, spec: &Value, key: &str) -> Outcome<()> {
        let value = get(spec, key);
        if value != &Null && !matches!(value, Text(t) if !t.is_empty()) {
            return Err(self.invalid(key, value, "must be a non-empty string"));
        }
        Ok(())
    }

    // speculative_config.py: def validate_speculative(spec, machine_id, lane_id=None)
    fn validate_speculative(&self, spec: &Value) -> Outcome<()> {
        if spec == &Null {
            return Ok(());
        }
        let scope = Location {
            speculative: true,
            ..*self
        };
        scope.fields(
            spec,
            &[],
            &[
                "enabled",
                "backend",
                "type",
                "modelKey",
                "modelPath",
                "nMax",
                "nMin",
                "deviceDraft",
                "threadsDraft",
                "gpuLayersDraft",
                "fallback",
            ],
            "speculative",
        )?;
        let enabled = spec.get("enabled").unwrap_or(const { &Bool(false) });
        if !matches!(enabled, Bool(_)) {
            return Err(scope.invalid("enabled", enabled, "must be a boolean"));
        }
        scope.enum_field(spec, "backend", &["llama.cpp", "lmstudio-dflash"])?;
        scope.enum_field(spec, "type", &["draft-dflash", "draft-simple"])?;
        scope.nonempty(spec, "modelKey")?;
        scope.nonempty(spec, "modelPath")?;
        for key in ["nMax", "nMin"] {
            let value = get(spec, key);
            if value != &Null && int_in(Some(value), 1, 32).is_none() {
                return Err(scope.invalid(key, value, "must be an integer from 1 to 32"));
            }
        }
        if matches!((number(spec.get("nMin")), number(spec.get("nMax"))), (Some(low), Some(high)) if low > high)
        {
            return Err(scope.invalid("nMin", get(spec, "nMin"), "must not exceed nMax"));
        }
        scope.nonempty(spec, "deviceDraft")?;
        for (key, rule) in [
            ("threadsDraft", "must be an integer >= 1"),
            ("gpuLayersDraft", "must be a nonnegative integer"),
        ] {
            let value = get(spec, key);
            if value != &Null
                && !matches!(value, Integer(t) if !t.starts_with('-') && (key != "threadsDraft" || t != "0"))
            {
                return Err(scope.invalid(key, value, rule));
            }
        }
        scope.enum_field(spec, "fallback", &["plain"])?;
        if enabled == &Bool(true) {
            if get(spec, "backend") == &Null {
                return Err(scope.invalid("backend", &Null, "required when enabled"));
            }
            let key = get(spec, "modelKey");
            if (key == &Null) == (get(spec, "modelPath") == &Null) {
                return Err(scope.invalid(
                    "modelKey",
                    key,
                    if key == &Null {
                        "exactly one of modelKey or modelPath is required"
                    } else {
                        "cannot specify both modelKey and modelPath"
                    },
                ));
            }
        }
        Ok(())
    }
}

// remote_machines.py: def validate_config(document)
pub fn validate_config(document: &Value) -> Outcome<&Value> {
    let root = Location {
        machine: &s("<unavailable>"),
        lane: None,
        speculative: false,
    };
    root.fields(document, &["schemaVersion", "machines"], &[], "registry")?;
    if get(document, "schemaVersion") != &num(1) {
        return Err(root.invalid(
            "schemaVersion",
            get(document, "schemaVersion"),
            "must be integer 1",
        ));
    }
    let machines = get(document, "machines");
    if !matches!(machines, Array(items) if (1..=MAX_MACHINES).contains(&items.len())) {
        return Err(root.invalid("machines", machines, "must be a list of 1 to 32 machines"));
    }
    let mut seen_machines = HashSet::new();
    let mut seen_ports = HashSet::new();
    let mut replaced = false;
    for machine in array(machines) {
        let id = identity_label(machine);
        let scope = Location {
            machine: &id,
            ..root
        };
        scope.fields(
            machine,
            &["id", "label", "lanes"],
            &["replaces", "speculative"],
            "machine",
        )?;
        scope.id_and_label(&id, get(machine, "label"), &mut seen_machines)?;
        let lanes = get(machine, "lanes");
        if !matches!(lanes, Array(items) if (1..=8).contains(&items.len())) {
            return Err(scope.invalid("lanes", lanes, "must be a list of 1 to 8 lanes"));
        }
        if let Some(value) = machine.get("replaces") {
            if value != &s("legacy-pc") {
                return Err(scope.invalid("replaces", value, "must be 'legacy-pc'"));
            }
            if replaced {
                return Err(scope.invalid(
                    "replaces",
                    value,
                    "only one machine may replace legacy-pc",
                ));
            }
            replaced = true;
        }
        scope.validate_speculative(get(machine, "speculative"))?;
        let mut seen_lanes = HashSet::new();
        for lane in array(lanes) {
            let lane_id = identity_label(lane);
            let scope = Location {
                lane: Some(&lane_id),
                ..scope
            };
            scope.fields(
                lane,
                &["id", "label", "localPort"],
                &["timeoutSeconds", "contextTokens", "thinking", "speculative"],
                "lane",
            )?;
            let port = get(lane, "localPort");
            let Some(n) = int_in(Some(port), 1024, 65535) else {
                return Err(scope.invalid(
                    "localPort",
                    port,
                    "must be an integer from 1024 to 65535",
                ));
            };
            if PROTECTED_PORTS.contains(&n) {
                return Err(scope.invalid("localPort", port, "must not be a protected port"));
            }
            scope.id_and_label(&lane_id, get(lane, "label"), &mut seen_lanes)?;
            if !seen_ports.insert(n) {
                return Err(scope.invalid(
                    "localPort",
                    port,
                    "port must be unique across the registry",
                ));
            }
            let timeout = lane.get("timeoutSeconds").unwrap_or(const { &Float(1.5) });
            if !number(Some(timeout)).is_some_and(|n| n > 0.0 && n <= 6.0) {
                return Err(scope.invalid(
                    "timeoutSeconds",
                    timeout,
                    "must be a finite number greater than 0 and at most 6",
                ));
            }
            if let Some(v) = lane.get("contextTokens") {
                if !matches!(v, Integer(t) if !t.starts_with('-')) {
                    return Err(scope.invalid("contextTokens", v, "must be a nonnegative integer"));
                }
            }
            if let Some(v) = lane.get("thinking") {
                if !matches!(v, Text(t) if matches!(t.as_str(), Some("on") | Some("off") | Some("unknown")))
                {
                    return Err(scope.invalid("thinking", v, "must be 'on', 'off' or 'unknown'"));
                }
            }
            scope.validate_speculative(get(lane, "speculative"))?;
            if seen_ports.len() > MAX_LANES {
                return Err(scope.invalid(
                    "lanes",
                    &num(seen_ports.len()),
                    "registry must have at most 64 lanes",
                ));
            }
        }
    }
    Ok(document)
}

// remote_machines.py: def _unique(pairs)
fn strict_json(raw: &(impl json::text::Text + ?Sized)) -> Outcome<Value> {
    json::decode_journal(raw).map_err(|code| match code {
        "OBJECT_PAIRS_HOOK" => value_error("duplicate_key"),
        "PARSE_CONSTANT" => value_error("invalid_json_constant"),
        _ => ProbeError {
            code,
            message: json::loads_with_message(raw)
                .expect_err("invalid JSON")
                .into(),
        },
    })
}

static CONFIG_ERRORS: std::sync::LazyLock<Mutex<HashMap<PathBuf, String>>> =
    std::sync::LazyLock::new(Mutex::default);

// remote_machines.py: def _log_disabled(selected, reason)
fn disabled(selected: &Path, reason: &str) -> (Value, Option<String>) {
    let mut errors = CONFIG_ERRORS.lock().expect("registry failures");
    let changed = errors.get(selected).is_none_or(|last| last != reason);
    if changed {
        if errors.len() >= 64 {
            errors.clear();
        }
        errors.insert(selected.to_path_buf(), reason.into());
    }
    (
        Value::object(vec![("error", s("config_invalid"))]),
        changed.then(|| reason.into()),
    )
}

// CPython 3.13, Lib/pathlib/_local.py: def home(cls)
pub(crate) fn home_dir(home: Option<OsString>) -> PathBuf {
    let path = home.unwrap_or_default();
    if path.is_empty() {
        PathBuf::from("/")
    } else {
        PathBuf::from(path)
    }
}

// remote_machines.py: def load_config(path=None, environ=None)
pub fn load_config(
    path: Option<&Path>,
    environ: Option<&HashMap<String, String>>,
) -> Outcome<Value> {
    Ok(load_config_observed(path, environ)?.0)
}

// remote_machines.py: def load_config(path=None, environ=None)
pub fn load_config_observed(
    path: Option<&Path>,
    environ: Option<&HashMap<String, String>>,
) -> Outcome<(Value, Option<String>)> {
    load_config_with(
        path,
        environ,
        || std::env::var_os("HOME").or_else(|| agiw_posix_sys::passwd_home(None)),
        |selected| {
            OpenOptions::new()
                .read(true)
                .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
                .open(selected)
        },
    )
}

// remote_machines.py: def load_config(path=None, environ=None)
pub fn load_config_with(
    path: Option<&Path>,
    environ: Option<&HashMap<String, String>>,
    home: impl FnOnce() -> Option<OsString>,
    open: impl FnOnce(&Path) -> std::io::Result<File>,
) -> Outcome<(Value, Option<String>)> {
    let configured = match environ {
        Some(env) => env.get("AGIW_REMOTE_MACHINES_CONFIG").map(PathBuf::from),
        None => std::env::var_os("AGIW_REMOTE_MACHINES_CONFIG").map(PathBuf::from),
    };
    let explicit = path.is_some()
        || configured
            .as_ref()
            .is_some_and(|p| !p.as_os_str().is_empty());
    let selected = match path.map(PathBuf::from).or(configured) {
        Some(path) => path,
        None => {
            let home = home().ok_or_else(|| ProbeError {
                code: "RUNTIMEERROR",
                message: "Could not determine home directory.".into(),
            })?;
            home_dir(Some(home)).join(".config/agiw/remote-machines.json")
        }
    };
    Ok(read_config(
        &crate::bundle_nisi::pure_path(&selected),
        explicit,
        open,
        |_| true,
    ))
}

// remote_machines.py: def load_config(path=None, environ=None)
pub(crate) fn read_config(
    selected: &Path,
    explicit: bool,
    open: impl FnOnce(&Path) -> std::io::Result<File>,
    accept: impl FnOnce(&[u8]) -> bool,
) -> (Value, Option<String>) {
    let fail = |reason: &str| disabled(selected, reason);
    let file = match open(selected) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return if explicit {
                fail("missing")
            } else {
                (Null, None)
            }
        }
        Err(_) => return fail("open_failed"),
    };
    let Ok(meta) = file.metadata() else {
        return fail("open_failed");
    };
    if !meta.is_file() {
        return fail("not_regular");
    }
    if meta.uid() != agiw_posix_sys::getuid() {
        return fail("wrong_owner");
    }
    if meta.mode() & 0o022 != 0 {
        return fail("unsafe_mode");
    }
    if meta.len() > MAX_CONFIG_BYTES as u64 {
        return fail("size_limit");
    }
    let mut raw = Vec::new();
    if file
        .take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .is_err()
    {
        return fail("open_failed");
    }
    if raw.len() > MAX_CONFIG_BYTES {
        return fail("size_limit");
    }
    if !accept(&raw) {
        return fail("json_invalid");
    }
    let Ok(raw) = std::str::from_utf8(&raw) else {
        return fail("json_invalid");
    };
    let Ok(config) = strict_json(raw) else {
        return fail("json_invalid");
    };
    if let Err(error) = validate_config(&config) {
        return fail(if error.code == "VALUEERROR" {
            error
                .message
                .as_str()
                .expect("validation reason is a string literal or repr")
        } else {
            "schema_invalid"
        });
    }
    CONFIG_ERRORS
        .lock()
        .expect("registry failures")
        .remove(selected);
    (config, None)
}

// remote_machines.py: def replaces_legacy_pc(config)
pub fn replaces_legacy_pc(config: &Value) -> Outcome<bool> {
    Ok(registry(config)?
        .iter()
        .any(|m| get(m, "replaces") == &s("legacy-pc")))
}

// remote_machines.py: def lane_targets(config)
fn registry(config: &Value) -> Outcome<&[Value]> {
    if config == &Null || get(config, "error").truthy() {
        return Ok(&[]);
    }
    record(config)?;
    Ok(array(get(validate_config(config)?, "machines")))
}

// remote_machines.py: def lane_targets(config)
fn capabilities(target: &mut Value, source: &Value) {
    for k in ["contextTokens", "thinking"] {
        if let Some(v) = source.get(k) {
            target.set(k, v.clone())
        }
    }
}

// remote_machines.py: def lane_targets(config)
pub fn lane_targets(config: &Value) -> Outcome<Vec<Value>> {
    let mut targets = Vec::new();
    for machine in registry(config)? {
        let machine_id = format!("registry:{}", text(get(machine, "id")));
        for lane in array(get(machine, "lanes")) {
            let id = get(lane, "id");
            let mut target = Value::object(vec![
                ("id", s(format!("{machine_id}:{}", text(id)))),
                ("machine", s(&machine_id)),
                ("lane", id.clone()),
                ("label", get(lane, "label").clone()),
                (
                    "base",
                    s(format!(
                        "http://127.0.0.1:{}",
                        py_str(lane.get("localPort"))
                    )),
                ),
                (
                    "timeoutSeconds",
                    lane.get("timeoutSeconds").cloned().unwrap_or(Float(1.5)),
                ),
            ]);
            capabilities(&mut target, lane);
            targets.push(target);
        }
    }
    Ok(targets)
}

// remote_machines.py: def _identity(body)
pub fn identity(body: &(impl json::text::Text + ?Sized)) -> Outcome<String> {
    let parsed = strict_json(body)?;
    let Array(items) = get(&parsed, "data") else {
        return Err(value_error("identity"));
    };
    let [item] = items.as_slice() else {
        return Err(value_error("identity"));
    };
    let Text(id) = get(item, "id") else {
        return Err(value_error("identity"));
    };
    if id.strip().is_empty()
        || json::text::codepoints(id).count() > 1024
        || !json::text::codepoints(id).all(|code| char::from_u32(code).is_some_and(isprintable))
    {
        return Err(value_error("identity"));
    }
    Ok(id.as_str().expect("printable").to_owned())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub model: Value,
    pub latency: Value,
    pub reason: Value,
}

impl Reading {
    // remote_machines.py: def _probe(target, fetch)
    fn failed(reason: impl Into<PyStr>) -> Self {
        Self {
            model: Null,
            latency: Null,
            reason: s(reason),
        }
    }
}

// remote_machines.py: def _probe(target, fetch)
fn fetch_loopback(url: &str, timeout: f64) -> Outcome<Reply> {
    let (status, body, elapsed) = loopback_get(url, timeout, 1024 * 1024, true)?;
    Ok((
        Value::integer(i128::from(status)),
        Value::string(body),
        Float(elapsed),
    ))
}

// remote_machines.py: def _probe(target, fetch)
pub fn probe(target: &Value, fetch: &TimedFetch<'_>) -> Reading {
    let url = format!("{}/v1/models", text(get(target, "base")));
    let timeout = number(target.get("timeoutSeconds")).expect("validated timeout");
    match fetch(&url, timeout) {
        Ok((status, body, elapsed)) if status == num(200) => {
            let mut reading = match &body {
                Text(body) => identity(body).ok(),
                _ => None,
            }
            .map_or_else(
                || Reading::failed("identity_unknown"),
                |model| Reading {
                    model: Value::string(model),
                    latency: Null,
                    reason: Null,
                },
            );
            if is_number(&elapsed) && number(Some(&elapsed)) >= Some(0.0) {
                reading.latency = elapsed
            }
            reading
        }
        Ok(_) => Reading::failed("upstream_error"),
        Err(e) if e.code == "PROBEERROR" => Reading::failed(&e.message),
        Err(_) => Reading::failed("probe_failed"),
    }
}

#[derive(Clone, Default)]
pub struct Observation {
    pub reading: Option<Reading>,
    pub completed: Option<f64>,
    pub success: Option<(Value, f64)>,
    pub started: Option<f64>,
    pub running: bool,
}

// remote_machines.py: def _lane_node(target, result, now, interval, success=None, started=None, running=False)
fn iso(when: Option<f64>) -> Outcome<Value> {
    match when {
        None => Ok(Null),
        Some(t) => utc_iso(&Float(t))
            .map(Value::string)
            .map_err(|code| ProbeError {
                code,
                message: "year out of range".into(),
            }),
    }
}

// remote_machines.py: def _lane_node(target, result, now, interval, success=None, started=None, running=False)
pub fn lane_node(
    target: &Value,
    observation: &Observation,
    now: f64,
    interval: f64,
) -> Outcome<Value> {
    let pending = Reading::failed("pending");
    let reading = observation.reading.as_ref().unwrap_or(&pending);
    let known = reading.model != Null;
    let completed = observation.completed;
    let stamp = iso(completed)?;
    let mut node = make_node(&Value::object(vec![
        ("id", get(target, "id").clone()),
        ("machine", get(target, "machine").clone()),
        ("role", s("llama")),
        ("label", get(target, "label").clone()),
        ("health", s(if known { "ok" } else { "not_measured" })),
        ("endpoint", get(target, "base").clone()),
        ("modelId", reading.model.clone()),
        ("reason", reading.reason.clone()),
        ("observedAt", stamp.clone()),
        ("latencyMs", reading.latency.clone()),
        (
            "detail",
            s("Server-reported identity only. Inference and hardware are not measured."),
        ),
    ]))?;
    node.set("observationSource", s("registry"));
    node.set("probeIntervalSeconds", Float(interval));
    node.set(
        "ageSeconds",
        completed.map_or(Null, |t| if now > t { Float(now - t) } else { num(0) }),
    );
    capabilities(&mut node, target);
    let success = observation
        .success
        .as_ref()
        .map(|(model, t)| (model, *t))
        .or_else(|| completed.filter(|_| known).map(|t| (&reading.model, t)));
    node.set("configuredEndpoint", get(target, "base").clone());
    node.set("probeTimeoutSeconds", get(target, "timeoutSeconds").clone());
    node.set(
        "probeState",
        s(if observation.running {
            "running"
        } else if completed.is_some() {
            "completed"
        } else {
            "pending"
        }),
    );
    node.set("probeStartedAt", iso(observation.started)?);
    node.set("lastProbeAt", stamp);
    node.set("lastSuccessAt", iso(success.map(|(_, t)| t))?);
    node.set(
        "lastSuccessModelId",
        success.map_or(Null, |(m, _)| m.clone()),
    );
    Ok(node)
}

// remote_machines.py: def _nodes(config, targets, results, now, interval, successes=None, starts=None, active=None)
pub fn nodes(
    config: &Value,
    targets: &[Value],
    observations: &HashMap<String, Observation>,
    now: f64,
    interval: f64,
) -> Outcome<Vec<Value>> {
    let mut result = Vec::new();
    let pending = Observation::default();
    for machine in registry(config)? {
        let id = s(format!("registry:{}", text(get(machine, "id"))));
        let children = targets
            .iter()
            .filter(|t| get(t, "machine") == &id)
            .map(|t| {
                let observation = observations.get(text(get(t, "id"))).unwrap_or(&pending);
                lane_node(t, observation, now, interval)
            })
            .collect::<Outcome<Vec<_>>>()?;
        let mut document = Value::object(vec![("nodes", Array(children))]);
        expire_map(&mut document, &Float(now))?;
        let children = array(get(&document, "nodes"));
        let oldest = children
            .iter()
            .map(|child| observations.get(text(get(child, "id")))?.completed)
            .reduce(|a, b| Some(a?.min(b?)))
            .flatten();
        let mut root = machine_node(
            &id,
            get(machine, "label"),
            children,
            &iso(oldest)?,
            &Null,
            &Null,
        )?;
        if children.iter().any(|c| get(c, "health") != &s("ok")) {
            root.set("health", s("not_measured"));
            root.set("reason", s("lane_unknown"));
        }
        root.set(
            "detail",
            s("Configured lane identities only. Whole-machine health and inventory are unknown."),
        );
        root.set("inventoryScope", s("configured-lanes"));
        root.set("observationSource", s("registry"));
        root.set("probeIntervalSeconds", Float(interval));
        let age = children
            .iter()
            .filter_map(|c| number(c.get("ageSeconds")))
            .reduce(f64::max);
        root.set("ageSeconds", age.map_or(Null, Float));
        if get(machine, "replaces") == &s("legacy-pc") {
            root.set("replaces", s("legacy-pc"))
        }
        result.push(root);
        result.extend_from_slice(children);
    }
    Ok(result)
}

// remote_machines.py: def collect(config, *, fetch=None, now=None)
pub(crate) fn wall_time() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64())
}

// remote_machines.py: def collect(config, *, fetch=None, now=None)
pub fn collect(config: &Value, fetch: Option<&Fetch<'_>>, now: Option<f64>) -> Outcome<Vec<Value>> {
    let targets = lane_targets(config)?;
    let now = now.unwrap_or_else(wall_time);
    let requests = |url: &str, timeout: f64| match fetch {
        Some(f) => f(url),
        None => fetch_loopback(url, timeout),
    };
    let queue = Mutex::new(targets.iter());
    let readings = Mutex::new(HashMap::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(targets.len()) {
            std::thread::Builder::new()
                .stack_size(crate::http::THREAD_STACK)
                .spawn_scoped(scope, || loop {
                    let Some(target) = queue.lock().expect("queue").next() else {
                        break;
                    };
                    let reading = crate::catch_panic(|| probe(target, &requests))
                        .unwrap_or_else(|_| Reading::failed("probe_failed"));
                    readings.lock().expect("readings").insert(
                        text(get(target, "id")).into(),
                        Observation {
                            reading: Some(reading),
                            completed: Some(now),
                            ..Observation::default()
                        },
                    );
                })
                .expect("registry worker");
        }
    });
    nodes(
        config,
        &targets,
        &readings.into_inner().expect("readings"),
        now,
        PROBE_INTERVAL,
    )
}

// remote_machines.py: def unavailable_nodes(config, *, now=None)
pub fn unavailable_nodes(config: &Value, now: Option<f64>) -> Outcome<Vec<Value>> {
    let targets = lane_targets(config)?;
    let failures = targets
        .iter()
        .map(|t| {
            (
                text(get(t, "id")).into(),
                Observation {
                    reading: Some(Reading::failed("collector_failed")),
                    ..Observation::default()
                },
            )
        })
        .collect();
    nodes(
        config,
        &targets,
        &failures,
        now.unwrap_or_else(wall_time),
        PROBE_INTERVAL,
    )
}

#[derive(Default)]
struct State {
    generation: u64,
    signature: Option<String>,
    targets: Vec<Value>,
    observations: HashMap<String, Observation>,
    started: HashMap<String, Instant>,
    running: usize,
    stopped: bool,
    scheduled: bool,
}

type WorkerFetch = dyn Fn(&str, f64) -> Outcome<Reply> + Send + Sync;

struct Scheduler {
    interval: f64,
    state: Mutex<State>,
    wake: Condvar,
    fetch: Box<WorkerFetch>,
    clock: fn() -> f64,
}

impl Scheduler {
    // remote_machines.py: def _complete(self, future, generation, identity)
    fn complete(&self, reading: Reading, generation: u64, id: String) {
        let completed = crate::catch_panic(self.clock).ok();
        let mut state = self.state.lock().expect("scheduler");
        state.running -= 1;
        if generation == state.generation {
            let stopped = state.stopped;
            let observation = state.observations.entry(id).or_default();
            observation.running = false;
            if stopped {
                return;
            }
            if let Some(at) = completed.filter(|_| reading.model != Null) {
                observation.success = Some((reading.model.clone(), at))
            }
            observation.completed = completed;
            observation.reading = completed.map(|_| reading);
        }
        self.wake.notify_one();
    }

    // remote_machines.py: def _run(self)
    fn run(self: Arc<Self>) {
        let mut state = self.state.lock().expect("scheduler");
        while !state.stopped {
            // Keep the mutex guard outside the unwind boundary. A worker owns
            // a slot only after spawn succeeds, and still completes normally.
            if crate::catch_panic(|| self.schedule(&mut state)).is_err() {
                state
                    .observations
                    .retain(|_, observation| observation.running);
            }
            state = self
                .wake
                .wait_timeout(state, Duration::from_millis(20))
                .expect("scheduler")
                .0;
        }
    }

    fn schedule(self: &Arc<Self>, state: &mut State) {
        let now = Instant::now();
        let mut due: Vec<_> = state
            .targets
            .iter()
            .filter_map(|t| {
                let id = text(get(t, "id"));
                let started = state.started.get(id).copied();
                if state.observations.get(id).is_some_and(|o| o.running)
                    || started.is_some_and(|t| now.duration_since(t).as_secs_f64() < self.interval)
                {
                    return None;
                }
                Some((started, id.to_string(), t.clone()))
            })
            .collect();
        due.sort_by_key(|(start, _, _)| *start);
        for (_, id, target) in due.into_iter().take(WORKERS - state.running) {
            let generation = state.generation;
            state.started.insert(id.clone(), now);
            let observation = state.observations.entry(id.clone()).or_default();
            observation.started = Some((self.clock)());
            let scheduler = self.clone();
            let worker_id = id.clone();
            if std::thread::Builder::new()
                .name("registry-probe".into())
                .stack_size(crate::http::THREAD_STACK)
                .spawn(move || {
                    let reading = crate::catch_panic(|| probe(&target, &scheduler.fetch))
                        .unwrap_or_else(|_| Reading::failed("probe_failed"));
                    scheduler.complete(reading, generation, worker_id);
                })
                .is_ok()
            {
                observation.running = true;
                state.running += 1;
            } else {
                observation.completed = Some((self.clock)());
                observation.reading = Some(Reading::failed("unavailable"));
            }
        }
    }
}

pub struct BackgroundProbes {
    scheduler: Arc<Scheduler>,
}

impl BackgroundProbes {
    // remote_machines.py: def __init__(self, *, interval=PROBE_INTERVAL)
    pub fn new(interval: f64) -> Outcome<Self> {
        Self::with_fetch(interval, fetch_loopback, wall_time)
    }

    // remote_machines.py: def __init__(self, *, interval=PROBE_INTERVAL)
    pub fn with_fetch(
        interval: f64,
        fetch: impl Fn(&str, f64) -> Outcome<Reply> + Send + Sync + 'static,
        clock: fn() -> f64,
    ) -> Outcome<Self> {
        if !interval.is_finite() || interval <= 0.0 {
            return Err(value_error("probe_interval"));
        }
        Ok(Self {
            scheduler: Arc::new(Scheduler {
                interval,
                state: Mutex::default(),
                wake: Condvar::new(),
                fetch: Box::new(fetch),
                clock,
            }),
        })
    }

    // remote_machines.py: def close(self)
    pub fn close(&self) {
        let mut state = self.scheduler.state.lock().expect("scheduler");
        state.stopped = true;
        self.scheduler.wake.notify_one();
    }

    // remote_machines.py: def snapshot(self, config, *, now=None)
    pub fn snapshot(&self, config: &Value, now: Option<f64>) -> Outcome<Vec<Value>> {
        let targets = lane_targets(config)?;
        let signature = json::dumps(config, json::DUMPS_COMPACT_SORTED);
        let mut state = self.scheduler.state.lock().expect("scheduler");
        if state.signature.as_ref() != Some(&signature) {
            state.generation += 1;
            state.signature = Some(signature);
            state.targets = targets.clone();
            state.observations.clear();
            state.started.clear();
        }
        if targets.is_empty() {
            return Ok(vec![]);
        }
        if !state.scheduled && !state.stopped {
            let scheduler = self.scheduler.clone();
            std::thread::Builder::new()
                .name("registry-scheduler".into())
                .spawn(move || scheduler.run())?;
            state.scheduled = true;
        }
        let observations = state.observations.clone();
        drop(state);
        self.scheduler.wake.notify_one();
        nodes(
            config,
            &targets,
            &observations,
            now.unwrap_or_else(self.scheduler.clock),
            self.scheduler.interval,
        )
    }
}

impl Drop for BackgroundProbes {
    // remote_machines.py: def __exit__(self, *args)
    fn drop(&mut self) {
        self.close()
    }
}

impl inference_collect::RemoteMachines for BackgroundProbes {
    // remote_machines.py: def replaces_legacy_pc(config)
    fn replaces_legacy_pc(&self, config: &Value) -> Outcome<bool> {
        replaces_legacy_pc(config)
    }
    // remote_machines.py: def snapshot(self, config, *, now=None)
    fn snapshot(&self, config: &Value, now: &Value) -> Outcome<Vec<Value>> {
        self.snapshot(config, number(Some(now)))
    }
    // remote_machines.py: def unavailable_nodes(config, *, now=None)
    fn unavailable_nodes(&self, config: &Value, now: &Value) -> Outcome<Vec<Value>> {
        unavailable_nodes(config, number(Some(now)))
    }
}

// remote_machines.py: def background_snapshot(config, *, now=None)
pub fn background_snapshot(config: &Value, now: Option<f64>) -> Outcome<Vec<Value>> {
    static DEFAULT: OnceLock<BackgroundProbes> = OnceLock::new();
    if DEFAULT.get().is_none() && (config == &Null || get(config, "error").truthy()) {
        return Ok(Vec::new());
    }
    DEFAULT
        .get_or_init(|| BackgroundProbes::new(PROBE_INTERVAL).expect("default interval"))
        .snapshot(config, now)
}

// remote_machines.py: def extend_map(document, config, nodes)
pub fn extend_map<'a>(
    document: &'a mut Value,
    config: &Value,
    nodes: Vec<Value>,
) -> Outcome<&'a mut Value> {
    let replace = replaces_legacy_pc(config)?;
    inference_collect::extend_map(document, config, nodes, replace)?;
    Ok(document)
}

// remote_machines.py: def project_snapshot(snapshot)
pub fn project_snapshot(snapshot: &mut Value) -> Outcome<()> {
    if let Array(nodes) = get(get(snapshot, "inference"), "nodes") {
        inference_collect::project_snapshot(snapshot, &nodes.clone())?;
    }
    Ok(())
}
