use crate::eci_fast_check::values::{get, num, number, s};
use crate::eci_fast_check_adapter::PROTECTED_PORTS;
use crate::eci_jobs::{sample_set_id, JobError};
use crate::inference_stats::type_name;
use crate::json::Value;
use crate::mem_guard_common::py_str;
use crate::python_str::repr;
use std::collections::BTreeSet;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

// remote_machines.py: def load_config(path=None, environ=None)
pub(super) fn load_config() -> Value {
    let configured = std::env::var_os("AGIW_REMOTE_MACHINES_CONFIG");
    let explicit = configured.as_ref().is_some_and(|path| !path.is_empty());
    let path = configured.map(PathBuf::from).or_else(|| {
        std::env::var_os("HOME")
            .or_else(|| agiw_posix_sys::passwd_home(None))
            .map(|home| PathBuf::from(home).join(".config/agiw/remote-machines.json"))
    });
    let Some(path) = path else { return Value::Null };
    let (config, warning) = crate::remote_machines::read_config(
        &crate::bundle_nisi::pure_path(&path),
        explicit,
        |path| {
            std::fs::File::options()
                .read(true)
                .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
                .open(path)
        },
        |raw| crate::eci_fast_check_adapter::within_depth(raw, 6),
    );
    if let Some(reason) = warning {
        let _ = writeln!(
            std::io::stderr(),
            "Remote machine registry disabled: {reason}"
        );
    }
    config
}

type Result<T> = std::result::Result<T, JobError>;

// remote_machines.py: def _invalid(machine_id, field, value, rule, lane_id=None)
fn show(value: &Value) -> String {
    match value {
        Value::String(v) => repr(v),
        _ => py_str(Some(value)),
    }
}

// remote_machines.py: def validate_config(document)
fn location_id(item: &Value) -> String {
    if matches!(item, Value::Object(_)) {
        item.get("id").map_or_else(|| repr("<missing>"), show)
    } else {
        repr("<unavailable>")
    }
}

struct Location(String);

impl Location {
    // remote_machines.py: def _invalid(machine_id, field, value, rule, lane_id=None)
    fn invalid(
        &self,
        field: &(impl crate::json::text::Text + ?Sized),
        value: &Value,
        rule: &str,
    ) -> JobError {
        JobError::new(
            "ValueError",
            format!(
                "{}, field {}, value {}: {rule}",
                self.0,
                repr(field),
                show(value)
            ),
        )
    }

    // remote_machines.py: def _fields(value, required, optional, machine_id, field, lane_id=None)
    fn fields(
        &self,
        value: &Value,
        field: &str,
        required: &[&str],
        optional: &[&str],
    ) -> Result<()> {
        let Value::Object(items) = value else {
            return Err(self.invalid(field, value, "must be an object"));
        };
        if let Some(missing) = required.iter().filter(|k| !value.contains_key(*k)).min() {
            return Err(self.invalid(missing, &s("<missing>"), "required field"));
        }
        if let Some((key, value)) = items
            .iter()
            .filter(|(k, _)| {
                !k.as_str().is_some_and(|s| required.contains(&s))
                    && !k.as_str().is_some_and(|s| optional.contains(&s))
            })
            .min_by_key(|(k, _)| repr(k))
        {
            return Err(self.invalid(key, value, "field is not allowed"));
        }
        Ok(())
    }

    // remote_machines.py: def validate_config(document)
    fn identity<'a>(
        &self,
        item: &'a Value,
        seen: &mut BTreeSet<&'a str>,
        duplicate: &str,
    ) -> Result<&'a str> {
        let id = get(item, "id");
        let label = get(item, "label");
        if !matches!(id.as_str(), Some(v) if sample_set_id(v) && v.len() <= 16) {
            return Err(self.invalid("id",id,"must start with a lowercase ASCII letter, followed by up to 15 lowercase ASCII letters, digits, underscores or hyphens"));
        }
        let name = crate::eci_fast_check::values::text(id);
        if !seen.insert(name) {
            return Err(self.invalid("id", id, duplicate));
        }
        if !matches!(label.as_str(), Some(v) if (1..=80).contains(&v.len()) && v.bytes().all(|c| c.is_ascii_alphanumeric() || b" ._-".contains(&c)))
        {
            return Err(self.invalid(
                "label",
                label,
                "must be 1 to 80 ASCII letters, digits, spaces, periods, underscores or hyphens",
            ));
        }
        Ok(name)
    }

    // speculative_config.py: def _invalid_spec(machine_id, field, value, rule, lane_id=None)
    fn spec_error(
        &self,
        field: &(impl crate::json::text::Text + ?Sized),
        value: &Value,
        rule: &str,
    ) -> JobError {
        JobError::new(
            "ValueError",
            format!(
                "{}, speculative field {}, value {}: {rule}",
                self.0,
                repr(field),
                show(value)
            ),
        )
    }

    // speculative_config.py: def _validate_enum_field(spec, machine_id, lane_id, field, allowed)
    fn choice(&self, spec: &Value, name: &str, options: &[&str]) -> Result<()> {
        let value = get(spec, name);
        match value {
            Value::Object(_) | Value::Array(_) => Err(JobError::new(
                "TypeError",
                format!("unhashable type: '{}'", type_name(value)),
            )),
            Value::Null => Ok(()),
            Value::String(v) if v.as_str().is_some_and(|s| options.contains(&s)) => Ok(()),
            _ => {
                let allowed = options.iter().map(repr).collect::<Vec<_>>().join(", ");
                Err(self.spec_error(name, value, &format!("must be one of [{allowed}]")))
            }
        }
    }

    // speculative_config.py: def _validate_nonempty_string(spec, machine_id, lane_id, field)
    fn nonempty(&self, spec: &Value, field: &str) -> Result<()> {
        let value = get(spec, field);
        if value != &Value::Null && !matches!(value,Value::String(v) if !v.is_empty()) {
            return Err(self.spec_error(field, value, "must be a non-empty string"));
        }
        Ok(())
    }

    // speculative_config.py: def _validate_bounded_int(spec, machine_id, lane_id, field, low, high)
    fn bound(&self, spec: &Value, name: &str, default: u8) -> Result<u8> {
        let value = get(spec, name);
        match value {
            Value::Null => return Ok(default),
            Value::Integer(v) => v.parse().ok().filter(|n| (1..=32).contains(n)),
            _ => None,
        }
        .ok_or_else(|| self.spec_error(name, value, "must be an integer from 1 to 32"))
    }

    // speculative_config.py: def validate_speculative(spec, machine_id, lane_id=None)
    fn speculative(&self, spec: &Value) -> Result<()> {
        if spec == &Value::Null {
            return Ok(());
        }
        let Value::Object(items) = spec else {
            return Err(self.spec_error("speculative", spec, "must be an object"));
        };
        let allowed = [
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
        ];
        if let Some((k, v)) = items
            .iter()
            .filter(|(k, _)| !k.as_str().is_some_and(|s| allowed.contains(&s)))
            .min_by_key(|(k, _)| repr(k))
        {
            return Err(self.spec_error(k, v, "field is not allowed"));
        }
        let enabled = spec.get("enabled").unwrap_or(const { &Value::Bool(false) });
        if !matches!(enabled, Value::Bool(_)) {
            return Err(self.spec_error("enabled", enabled, "must be a boolean"));
        }
        self.choice(spec, "backend", &["llama.cpp", "lmstudio-dflash"])?;
        self.choice(spec, "type", &["draft-dflash", "draft-simple"])?;
        self.nonempty(spec, "modelKey")?;
        self.nonempty(spec, "modelPath")?;
        let max = self.bound(spec, "nMax", 32)?;
        if self.bound(spec, "nMin", 1)? > max {
            return Err(self.spec_error("nMin", get(spec, "nMin"), "must not exceed nMax"));
        }
        self.nonempty(spec, "deviceDraft")?;
        let threads = get(spec, "threadsDraft");
        if threads != &Value::Null && !integer(threads, false) {
            return Err(self.spec_error("threadsDraft", threads, "must be an integer >= 1"));
        }
        let layers = get(spec, "gpuLayersDraft");
        if layers != &Value::Null && !integer(layers, true) {
            return Err(self.spec_error("gpuLayersDraft", layers, "must be a nonnegative integer"));
        }
        self.choice(spec, "fallback", &["plain"])?;
        if enabled.truthy() {
            if get(spec, "backend") == &Value::Null {
                return Err(self.spec_error("backend", &Value::Null, "required when enabled"));
            }
            let key = get(spec, "modelKey");
            if key.truthy() == get(spec, "modelPath").truthy() {
                let rule = if key.truthy() {
                    "cannot specify both modelKey and modelPath"
                } else {
                    "exactly one of modelKey or modelPath is required"
                };
                return Err(self.spec_error("modelKey", key, rule));
            }
        }
        Ok(())
    }

    // remote_machines.py: def lane_targets(config)
    fn target<'a>(
        &self,
        machine: &str,
        lane: &'a Value,
        seen: &mut BTreeSet<&'a str>,
        ports: &mut BTreeSet<u16>,
    ) -> Result<Value> {
        self.fields(
            lane,
            "lane",
            &["id", "label", "localPort"],
            &["timeoutSeconds", "contextTokens", "thinking", "speculative"],
        )?;
        let local = get(lane, "localPort");
        let port = match local {
            Value::Integer(v) => v.parse::<u16>().ok().filter(|&n| n >= 1024),
            _ => None,
        }
        .ok_or_else(|| self.invalid("localPort", local, "must be an integer from 1024 to 65535"))?;
        if PROTECTED_PORTS.contains(&port) {
            return Err(self.invalid("localPort", local, "must not be a protected port"));
        }
        let id = self.identity(lane, seen, "lane id must be unique within its machine")?;
        if !ports.insert(port) {
            return Err(self.invalid(
                "localPort",
                local,
                "port must be unique across the registry",
            ));
        }
        let timeout = lane
            .get("timeoutSeconds")
            .unwrap_or(const { &Value::Float(1.5) });
        if !matches!(timeout, Value::Integer(_) | Value::Float(_))
            || !matches!(number(timeout), Ok(seconds) if seconds > 0.0 && seconds <= 6.0)
        {
            return Err(self.invalid(
                "timeoutSeconds",
                timeout,
                "must be a finite number greater than 0 and at most 6",
            ));
        }
        let mut result = Value::object(vec![
            ("id", s(format!("{machine}:{id}"))),
            ("machine", s(machine)),
            ("lane", s(id)),
            ("label", get(lane, "label").clone()),
            ("base", s(format!("http://127.0.0.1:{port}"))),
            ("timeoutSeconds", timeout.clone()),
        ]);
        if let Some(context) = lane.get("contextTokens") {
            if !integer(context, true) {
                return Err(self.invalid(
                    "contextTokens",
                    context,
                    "must be a nonnegative integer",
                ));
            }
            result.set("contextTokens", context.clone());
        }
        if let Some(thinking) = lane.get("thinking") {
            if !matches!(thinking, Value::String(v) if matches!(v.as_str(), Some("on") | Some("off") | Some("unknown")))
            {
                return Err(self.invalid("thinking", thinking, "must be 'on', 'off' or 'unknown'"));
            }
            result.set("thinking", thinking.clone());
        }
        self.speculative(get(lane, "speculative"))?;
        Ok(result)
    }
}

// speculative_config.py: def _validate_speculative_fields(spec, machine_id, lane_id)
fn integer(value: &Value, allow_zero: bool) -> bool {
    matches!(value, Value::Integer(v) if !v.starts_with('-') && (allow_zero || v != "0"))
}

// remote_machines.py: def lane_targets(config)
pub(super) fn lane_targets(config: &Value) -> Result<Value> {
    if config == &Value::Null || get(config, "error").truthy() {
        return Ok(Value::Array(Vec::new()));
    }
    if !matches!(config, Value::Object(_)) {
        return Err(JobError::new(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_name(config)),
        ));
    }
    let root = Location("machine '<unavailable>'".to_owned());
    root.fields(config, "registry", &["schemaVersion", "machines"], &[])?;
    if get(config, "schemaVersion") != &num(1) {
        return Err(root.invalid(
            "schemaVersion",
            get(config, "schemaVersion"),
            "must be integer 1",
        ));
    }
    let machines = get(config, "machines");
    if !matches!(machines,Value::Array(v) if (1..=32).contains(&v.len())) {
        return Err(root.invalid("machines", machines, "must be a list of 1 to 32 machines"));
    }
    let mut seen = BTreeSet::new();
    let mut ports = BTreeSet::new();
    let mut replaced = false;
    let mut targets = Vec::new();
    for machine in crate::eci_fast_check::values::array(machines) {
        let location = Location(format!("machine {}", location_id(machine)));
        location.fields(
            machine,
            "machine",
            &["id", "label", "lanes"],
            &["replaces", "speculative"],
        )?;
        let id = location.identity(machine, &mut seen, "machine id must be unique")?;
        let lanes = get(machine, "lanes");
        if !matches!(lanes,Value::Array(v) if (1..=8).contains(&v.len())) {
            return Err(location.invalid("lanes", lanes, "must be a list of 1 to 8 lanes"));
        }
        if let Some(replaces) = machine.get("replaces") {
            if replaces != &s("legacy-pc") {
                return Err(location.invalid("replaces", replaces, "must be 'legacy-pc'"));
            }
            if replaced {
                return Err(location.invalid(
                    "replaces",
                    replaces,
                    "only one machine may replace legacy-pc",
                ));
            }
            replaced = true;
        }
        location.speculative(get(machine, "speculative"))?;
        let namespace = format!("registry:{id}");
        let mut local = BTreeSet::new();
        for lane in crate::eci_fast_check::values::array(lanes) {
            let site = if lane.get("id") == Some(&Value::Null) {
                Location(location.0.clone())
            } else {
                Location(format!("{}, lane {}", location.0, location_id(lane)))
            };
            targets.push(site.target(&namespace, lane, &mut local, &mut ports)?);
            if targets.len() > 64 {
                return Err(site.invalid(
                    "lanes",
                    &num(targets.len()),
                    "registry must have at most 64 lanes",
                ));
            }
        }
    }
    Ok(Value::Array(targets))
}
