use crate::json::{PyStr, Value};
use crate::mem_guard_common::{
    bytes_or_none, checked_number_in, gb, int_in, number, py_unicode, Error, GIB,
};

pub const HEAVY_BYTES: i128 = 2 * GIB;
pub const CONFIG_MAX: usize = 16 << 10;
pub const SWAP_TREND_MIN_SECONDS: f64 = 5.0;
pub const SWAP_TREND_MAX_SECONDS: f64 = 15.0;
pub const SWAP_TREND_MAX_AGE_SECONDS: f64 = 1.0;
pub const SWAP_TREND_MAX_SWAPINS_BYTES: i128 = 1 << 20;
pub const SWAP_TREND_MIN_AVAILABLE_PERCENT: f64 = 50.0;
pub const SWAP_TREND_MIN_VM_FREE_GIB: f64 = 20.0;
pub const MAX_PAUSE_SECONDS: f64 = 1200.0;

const SETTINGS: [(&str, f64, f64, f64); 16] = [
    ("critical_available_percent", 10.0, 0.0, 100.0),
    ("tight_available_percent", 20.0, 0.0, 100.0),
    ("watch_available_percent", 35.0, 0.0, 100.0),
    ("critical_swap_fraction", 0.5, 0.0, 4.0),
    ("tight_swap_fraction", 0.25, 0.0, 4.0),
    ("watch_swap_fraction", 0.1, 0.0, 4.0),
    ("tight_compressor_fraction", 0.4, 0.0, 1.0),
    ("watch_compressor_fraction", 0.25, 0.0, 1.0),
    ("critical_vm_free_gib", 10.0, 0.0, 1024.0),
    ("floor_gib", 4.0, 0.0, 1024.0),
    ("floor_fraction", 0.1, 0.0, 0.9),
    ("pause_after_seconds", 10.0, 1.0, 3600.0),
    ("resume_after_seconds", 30.0, 1.0, 3600.0),
    ("max_pause_seconds", MAX_PAUSE_SECONDS, 60.0, 86400.0),
    ("notify_cooldown_seconds", 300.0, 0.0, 86400.0),
    ("level_file_max_age_seconds", 3.0, 1.0, 600.0),
];

// mem_guard_policy.py: def default_config()
pub fn default_config() -> Value {
    let mut result = Value::object(
        SETTINGS
            .iter()
            .map(|&(key, default, _, _)| (key, Value::Float(default)))
            .collect(),
    );
    result.set("notifications", Value::Bool(true));
    result.set("notes", Value::Array(Vec::new()));
    result
}

// mem_guard_policy.py: def load_config(path=None, *, uid=None)
pub fn config_from_record(
    raw: &Value,
    regular: bool,
    owner: u32,
    uid: u32,
    size: usize,
) -> Result<Value, Error> {
    let why = if !regular {
        "not a regular file"
    } else if owner != uid {
        "not owned by you"
    } else if size > CONFIG_MAX {
        "larger than 16 KiB"
    } else {
        return load_config(Some(raw));
    };
    Ok(config_ignored(why))
}

// mem_guard_policy.py: def load_config(path=None, *, uid=None)
fn config_ignored(why: impl Into<PyStr>) -> Value {
    let mut result = default_config();
    result.set(
        "notes",
        Value::Array(vec![Value::string(
            PyStr::from("config ignored: ") + &why.into(),
        )]),
    );
    result
}

// mem_guard_policy.py: def load_config(path=None, *, uid=None)
pub fn load_config(raw: Option<&Value>) -> Result<Value, Error> {
    let mut result = default_config();
    let mut notes = Vec::new();
    let Some(raw) = raw else { return Ok(result) };
    if let Value::Object(fields) = raw {
        for (key, value) in fields {
            if key == "notifications" {
                if matches!(value, Value::Bool(_)) {
                    result.set(key, value.clone());
                } else {
                    notes.push(Value::string("config value notifications ignored"));
                }
            } else if let Some(&(key, _, low, high)) = SETTINGS.iter().find(|s| s.0 == key) {
                if let Some(n) = checked_number_in(Some(value), low, high)? {
                    result.set(key, Value::Float(n));
                } else {
                    notes.push(Value::string(format!(
                        "config value {key} ignored (out of range)"
                    )));
                }
            }
        }
    } else {
        notes.push(Value::string("config ignored: not a JSON object"));
    }
    result.set("notes", Value::Array(notes));
    Ok(result)
}

// mem_guard_policy.py: def load_config(path=None, *, uid=None)
pub fn config_read_error(why: &str) -> Value {
    let note = crate::mem_guard_common::clean_text(Some(&Value::string(why)), 80);
    config_ignored(if note.is_empty() { "unreadable" } else { &note })
}

// mem_guard_policy.py: def load_config(path=None, *, uid=None)
pub fn load_config_file(path: &std::path::Path, uid: u32) -> Result<Value, Error> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Component;
    const ELOOP: i32 = if cfg!(target_os = "linux") { 40 } else { 62 };
    let file = match std::fs::File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(default_config()),
        Err(error) => {
            let name = match path.components().next_back() {
                Some(Component::Normal(name)) => crate::python_str::fsdecode(name),
                Some(Component::ParentDir) => "..".into(),
                _ => "".into(),
            };
            let why = if error.raw_os_error() == Some(ELOOP) {
                "a symlink"
            } else {
                "unreadable"
            };
            return Ok(config_ignored(name + " is " + why));
        }
    };
    let describe = |error: std::io::Error| {
        config_read_error(&crate::mem_guard_common::os_error(&error, None, None).text())
    };
    let info = match file.metadata() {
        Ok(info) => info,
        Err(error) => return Ok(describe(error)),
    };
    let mut data = Vec::new();
    if info.is_file() && info.uid() == uid && info.size() <= CONFIG_MAX as u64 {
        if let Err(error) = file.take(CONFIG_MAX as u64 + 1).read_to_end(&mut data) {
            return Ok(describe(error));
        }
    }
    let size = data.len().max(info.size() as usize);
    if !info.is_file() || info.uid() != uid || size > CONFIG_MAX {
        return config_from_record(&Value::Null, info.is_file(), info.uid(), uid, size);
    }
    match crate::python_str::utf8_decode(&data)
        .and_then(|text| crate::json::loads_with_message(&text))
    {
        Ok(raw) => load_config(Some(&raw)),
        Err(why) => Ok(config_read_error(&why)),
    }
}

// mem_guard_policy.py: def _cfg(cfg)
pub fn cfg(overrides: Option<&Value>) -> Value {
    let mut merged = default_config();
    if let Some(Value::Object(fields)) = overrides {
        for (key, value) in fields {
            merged.set(key, value.clone());
        }
    }
    merged
}

// mem_guard_policy.py: def _cfg(cfg)
pub(crate) fn setting(cfg: &Value, key: &str) -> f64 {
    number(cfg.get(key)).expect("numeric memory policy setting")
}

#[derive(Clone, Copy, Debug)]
pub struct SwapEvidence<'a> {
    pub first: &'a Value,
    pub second: &'a Value,
    pub window_seconds: f64,
    pub age_seconds: f64,
}

// mem_guard_policy.py: def _swap_sample_eligible(state, cfg)
pub fn swap_sample_eligible(state: &Value, cfg: &Value) -> Result<bool, Error> {
    if !matches!(state.get("levelSource"), Some(Value::String(s)) if s == "sysctl") {
        return Ok(false);
    }
    let (Some(ram), Some(swap), Some(avail), Some(vm_free), Some(1)) = (
        int_in(state.get("ramBytes"), 1, 1 << 52),
        bytes_or_none(state.get("swapUsedBytes")),
        checked_number_in(state.get("availablePercent"), 0.0, 100.0)?,
        bytes_or_none(state.get("vmFreeBytes")),
        int_in(state.get("pressure"), 1, 4),
    ) else {
        return Ok(false);
    };
    let fraction = swap as f64 / ram as f64;
    Ok(
        avail >= SWAP_TREND_MIN_AVAILABLE_PERCENT.max(setting(cfg, "watch_available_percent"))
            && vm_free as f64
                >= SWAP_TREND_MIN_VM_FREE_GIB.max(2.0 * setting(cfg, "critical_vm_free_gib"))
                    * GIB as f64
            && setting(cfg, "tight_swap_fraction") <= fraction
            && fraction < setting(cfg, "critical_swap_fraction")
            && bytes_or_none(state.get("swapInBytes")).is_some()
            && bytes_or_none(state.get("swapOutBytes")).is_some()
            && checked_number_in(state.get("vmStatSampledAt"), 0.0, (1_i64 << 40) as f64)?
                .is_some(),
    )
}

// mem_guard_policy.py: def _swap_only_tight(state, cfg)
pub fn swap_only_tight(state: &Value, cfg: &Value) -> Result<bool, Error> {
    if !swap_sample_eligible(state, cfg)? {
        return Ok(false);
    }
    let mut without = state.clone();
    without.set("swapUsedBytes", Value::Null);
    Ok(matches!(
        classify_with_config(&without, cfg, None)?.0,
        "ok" | "watch"
    ))
}

// mem_guard_policy.py: def _quiet_swap_evidence(state, cfg, evidence)
pub fn quiet_swap_evidence(
    state: &Value,
    cfg: &Value,
    evidence: Option<&SwapEvidence<'_>>,
) -> Result<bool, Error> {
    let Some(e) = evidence else {
        return Ok(false);
    };
    if !std::ptr::eq(e.second, state)
        || !(SWAP_TREND_MIN_SECONDS..=SWAP_TREND_MAX_SECONDS).contains(&e.window_seconds)
        || !(0.0..=SWAP_TREND_MAX_AGE_SECONDS).contains(&e.age_seconds)
        || !swap_sample_eligible(e.first, cfg)?
        || !swap_only_tight(state, cfg)?
        || e.first.get("ramBytes") != state.get("ramBytes")
        || number(state.get("vmStatSampledAt")) <= number(e.first.get("vmStatSampledAt"))
    {
        return Ok(false);
    }
    let delta = |key| {
        bytes_or_none(state.get(key)).expect("eligible second sample")
            - bytes_or_none(e.first.get(key)).expect("eligible first sample")
    };
    Ok(delta("swapUsedBytes") <= 0
        && (0..=SWAP_TREND_MAX_SWAPINS_BYTES).contains(&delta("swapInBytes"))
        && delta("swapOutBytes") == 0)
}

#[derive(Default)]
struct Hits {
    critical: Vec<String>,
    tight: Vec<String>,
    watch: Vec<String>,
}

// mem_guard_policy.py: def _rule_pressure(pressure, hits)
fn rule_pressure(pressure: Option<i128>, hits: &mut Hits) {
    match pressure {
        Some(4) => hits.critical.push("macOS memory pressure: critical".into()),
        Some(2) => hits.tight.push("macOS memory pressure: warning".into()),
        _ => {}
    }
}

// mem_guard_policy.py: def _rule_available(avail, cfg, hits)
fn rule_available(avail: Option<f64>, cfg: &Value, hits: &mut Hits) {
    if let Some(avail) = avail {
        let text = format!("only {avail:.0}% of memory available");
        if avail < setting(cfg, "critical_available_percent") {
            hits.critical.push(text);
        } else if avail < setting(cfg, "tight_available_percent") {
            hits.tight.push(text);
        } else if avail < setting(cfg, "watch_available_percent") {
            hits.watch.push(text);
        }
    }
}

// mem_guard_policy.py: def _rule_swap(swap, ram, s, cfg, swap_evidence, hits)
fn rule_swap(
    swap: Option<i128>,
    ram: Option<i128>,
    state: &Value,
    cfg: &Value,
    evidence: Option<&SwapEvidence<'_>>,
    hits: &mut Hits,
) -> Result<(), Error> {
    if let (Some(swap), Some(ram)) = (swap, ram) {
        let fraction = swap as f64 / ram as f64;
        let text = format!(
            "swap {} ({:.0}% of RAM)",
            gb(Some(swap as f64)),
            fraction * 100.0
        );
        if fraction >= setting(cfg, "critical_swap_fraction") {
            hits.critical.push(text);
        } else if fraction >= setting(cfg, "tight_swap_fraction") {
            if quiet_swap_evidence(state, cfg, evidence)? {
                hits.watch
                    .push(text + " (no swap growth or swapouts during fresh confirmation)");
            } else {
                hits.tight.push(text);
            }
        } else if fraction >= setting(cfg, "watch_swap_fraction") {
            hits.watch.push(text);
        }
    }
    Ok(())
}

// mem_guard_policy.py: def _rule_compressor(compressed, ram, pressure, avail, cfg, hits)
fn rule_compressor(
    compressed: Option<i128>,
    ram: Option<i128>,
    pressure: Option<i128>,
    avail: Option<f64>,
    cfg: &Value,
    hits: &mut Hits,
) {
    if let (Some(compressed), Some(ram)) = (compressed, ram) {
        let fraction = compressed as f64 / ram as f64;
        let text = format!(
            "compressor {} ({:.0}% of RAM)",
            gb(Some(compressed as f64)),
            fraction * 100.0
        );
        let corroborated = pressure.is_some_and(|p| p >= 2)
            || avail.is_some_and(|a| a < setting(cfg, "watch_available_percent"));
        let tight = fraction >= setting(cfg, "tight_compressor_fraction");
        if tight && corroborated {
            hits.tight.push(text);
        } else if tight || fraction >= setting(cfg, "watch_compressor_fraction") {
            hits.watch.push(text);
        }
    }
}

// mem_guard_policy.py: def _rule_vm_free(vm_free, cfg, hits)
fn rule_vm_free(vm_free: Option<i128>, cfg: &Value, hits: &mut Hits) {
    if let Some(free) =
        vm_free.filter(|&v| (v as f64) < setting(cfg, "critical_vm_free_gib") * GIB as f64)
    {
        hits.critical
            .push(format!("VM volume has only {} free", gb(Some(free as f64))));
    }
}

// mem_guard_policy.py: def _source_reason(s, level, reasons)
pub fn source_reason(state: &Value, level: &str, reasons: &mut Vec<PyStr>) -> Result<(), Error> {
    if level == "unknown" {
        return Ok(());
    }
    match state.get("levelSource") {
        Some(Value::String(s)) if s == "level-file" => {
            let age = checked_number_in(state.get("levelAgeSeconds"), 0.0, 86400.0)?.map(|v| format!(" ({v:.0} s old)")).unwrap_or_default();
            reasons.push(format!("read from the monitor's level file{age}: this process cannot read the kernel's memory sysctls").into());
        }
        Some(Value::String(s)) if s == "memory_pressure" => reasons.push("availability from memory_pressure -Q: this process cannot read the kernel's pressure level or swap (no fresh level file)".into()),
        _ => {}
    }
    Ok(())
}

// mem_guard_policy.py: def classify(state, cfg=None, *, swap_evidence=None)
pub fn classify(
    state: &Value,
    overrides: Option<&Value>,
    evidence: Option<&SwapEvidence<'_>>,
) -> Result<(&'static str, Vec<PyStr>), Error> {
    classify_with_config(state, &cfg(overrides), evidence)
}

// mem_guard_policy.py: def classify(state, cfg=None, *, swap_evidence=None)
pub(crate) fn classify_with_config(
    state: &Value,
    cfg: &Value,
    evidence: Option<&SwapEvidence<'_>>,
) -> Result<(&'static str, Vec<PyStr>), Error> {
    let pressure = int_in(state.get("pressure"), 1, 4).filter(|&n| n != 3);
    let avail = checked_number_in(state.get("availablePercent"), 0.0, 100.0)?;
    let ram = int_in(state.get("ramBytes"), 1, 1 << 52);
    let mut hits = Hits::default();
    rule_pressure(pressure, &mut hits);
    rule_available(avail, cfg, &mut hits);
    rule_swap(
        bytes_or_none(state.get("swapUsedBytes")),
        ram,
        state,
        cfg,
        evidence,
        &mut hits,
    )?;
    rule_compressor(
        bytes_or_none(state.get("compressedBytes")),
        ram,
        pressure,
        avail,
        cfg,
        &mut hits,
    );
    rule_vm_free(bytes_or_none(state.get("vmFreeBytes")), cfg, &mut hits);

    let mut reasons = Vec::new();
    let level = if pressure.is_none() && avail.is_none() {
        reasons.push("memory state unknown: macOS pressure and availability unreadable".into());
        "unknown"
    } else if !hits.critical.is_empty() {
        "critical"
    } else if !hits.tight.is_empty() {
        "tight"
    } else if !hits.watch.is_empty() {
        "watch"
    } else {
        "ok"
    };
    reasons.extend(hits.critical.into_iter().map(PyStr::from));
    reasons.extend(hits.tight.into_iter().map(PyStr::from));
    reasons.extend(hits.watch.into_iter().map(PyStr::from));
    match cfg.get("notes") {
        Some(Value::Array(notes)) => reasons.extend(notes.iter().map(|n| py_unicode(Some(n)))),
        Some(Value::String(notes)) => reasons.extend(crate::json::text::characters(notes)),
        Some(Value::Object(notes)) => reasons.extend(notes.iter().map(|(k, _)| k.clone())),
        _ => {}
    }
    source_reason(state, level, &mut reasons)?;
    Ok((level, reasons))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub allowed: bool,
    pub level: &'static str,
    pub reason: String,
    pub available_bytes: Option<i128>,
    pub kind: &'static str,
    pub need_bytes: i128,
    pub suggestion: Option<String>,
}

impl Decision {
    // mem_guard_policy.py: def to_dict(self)
    pub fn to_dict(&self) -> Value {
        Value::object(vec![
            ("allowed", Value::Bool(self.allowed)),
            ("level", Value::string(self.level)),
            ("reason", Value::string(&self.reason)),
            (
                "availableBytes",
                self.available_bytes.map_or(Value::Null, Value::integer),
            ),
            ("kind", Value::string(self.kind)),
            ("needBytes", Value::integer(self.need_bytes)),
            (
                "suggestion",
                self.suggestion
                    .as_deref()
                    .map_or(Value::Null, Value::string),
            ),
        ])
    }
}

// mem_guard_policy.py: def _kind_and_need(need_bytes, kind)
pub fn kind_and_need(
    need_bytes: &Value,
    kind: Option<&str>,
) -> Result<(&'static str, i128), Error> {
    let Some(size) = checked_number_in(Some(need_bytes), 0.0, (1_i64 << 50) as f64)? else {
        return Ok(("heavy", HEAVY_BYTES));
    };
    let size = size as i128;
    let heavy = size >= HEAVY_BYTES || kind == Some("heavy");
    Ok((if heavy { "heavy" } else { "light" }, size))
}

// mem_guard_policy.py: def admit(need_bytes, kind=None, state=None, cfg=None, *, swap_evidence=None)
pub fn admit(
    need_bytes: &Value,
    kind: Option<&str>,
    state: &Value,
    overrides: Option<&Value>,
    evidence: Option<&SwapEvidence<'_>>,
) -> Decision {
    let Ok((kind, need)) = kind_and_need(need_bytes, kind) else {
        return failed_admission("heavy", HEAVY_BYTES);
    };
    if state.truthy() && !matches!(state, Value::Object(_))
        || overrides.is_some_and(|v| v.truthy() && !matches!(v, Value::Object(_)))
    {
        return failed_admission(kind, need);
    }
    admit_with_config(need, kind, state, &cfg(overrides), evidence)
        .unwrap_or_else(|_| failed_admission(kind, need))
}

// mem_guard_policy.py: def admit(need_bytes, kind=None, state=None, cfg=None, *, swap_evidence=None)
pub(crate) fn failed_admission(kind: &'static str, need: i128) -> Decision {
    let allowed = kind == "light";
    let outcome = if allowed { "admitted" } else { "refused" };
    Decision {
        allowed,
        level: "unknown",
        reason: format!(
            "memory state unknown; {kind} work ({}) {outcome}",
            gb(Some(need as f64))
        ),
        available_bytes: None,
        kind,
        need_bytes: need,
        suggestion: None,
    }
}

// mem_guard_policy.py: def _admit(need_bytes, kind, state, cfg, swap_evidence=None)
fn admit_with_config(
    need: i128,
    kind: &'static str,
    state: &Value,
    cfg: &Value,
    evidence: Option<&SwapEvidence<'_>>,
) -> Result<Decision, Error> {
    let (level, reasons) = classify_with_config(state, cfg, evidence)?;
    let ram = int_in(state.get("ramBytes"), 1, 1 << 52);
    let percent = checked_number_in(state.get("availablePercent"), 0.0, 100.0)?;
    let available = percent
        .zip(ram)
        .map(|(p, r)| (p * r as f64 / 100.0) as i128);
    let floor = (setting(cfg, "floor_gib") * GIB as f64)
        .max(setting(cfg, "floor_fraction") * ram.unwrap_or(0) as f64);
    let fits = available.is_some_and(|a| (a - need) as f64 >= floor);
    let what = format!("{kind} work ({})", gb(Some(need as f64)));
    let why = reasons.first().and_then(PyStr::as_str).unwrap_or(level);
    let decide = |allowed, reason| Decision {
        allowed,
        level,
        reason,
        available_bytes: available,
        kind,
        need_bytes: need,
        suggestion: None,
    };
    let headroom = || {
        let a = available.expect("measured headroom");
        format!(
            "{} available, {what} would leave {} (floor {})",
            gb(Some(a as f64)),
            gb(Some((a - need).max(0) as f64)),
            gb(Some(floor))
        )
    };
    Ok(match level {
        "critical" => decide(
            false,
            format!("memory is critical ({why}); {what} refused until it recovers"),
        ),
        "tight" if kind == "heavy" => {
            decide(false, format!("memory is tight ({why}); {what} refused"))
        }
        "tight" if available.is_none() => decide(
            true,
            format!("memory is tight ({why}) and the available amount is unknown; {what} admitted"),
        ),
        "tight" if fits => decide(
            true,
            format!("memory is tight ({why}) but {}; admitted", headroom()),
        ),
        "tight" => decide(
            false,
            format!("memory is tight ({why}); {}; refused", headroom()),
        ),
        "watch" | "unknown" => {
            let prefix = if level == "unknown" {
                "memory state unknown".into()
            } else {
                format!("memory needs watching ({why})")
            };
            if kind == "light" {
                decide(true, format!("{prefix}; {what} admitted"))
            } else if available.is_none() {
                decide(
                    false,
                    format!("{prefix}; {what} refused until memory can be measured"),
                )
            } else if fits {
                decide(true, format!("{prefix}; {}; admitted", headroom()))
            } else {
                decide(false, format!("{prefix}; {}; refused", headroom()))
            }
        }
        "ok" if available.is_none() && kind == "light" => decide(
            true,
            format!("memory ok but the available amount is unknown; {what} admitted"),
        ),
        "ok" if available.is_none() => decide(
            false,
            format!("the available amount is unknown; {what} refused"),
        ),
        "ok" if fits => decide(true, format!("memory ok; {}; admitted", headroom())),
        "ok" => decide(false, format!("{}; refused", headroom())),
        _ => unreachable!("classified level"),
    })
}
