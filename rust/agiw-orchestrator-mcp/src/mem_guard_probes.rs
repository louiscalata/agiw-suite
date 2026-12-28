use crate::json::{self, Parsed, Value};
use crate::mem_guard_common::{
    bytes_or_none, checked_number_in, clean_text, int_in, number, read_small_json, schema_one,
    Error, GIB,
};
use crate::mem_guard_consumers::{decorate_consumers, group_rows};
use crate::process::Outcome;
use crate::python_str::{decimal_value, isspace, lstrip, splitlines, strip};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

pub const STATE_KEYS: [&str; 9] = [
    "pressure",
    "availablePercent",
    "ramBytes",
    "swapUsedBytes",
    "swapTotalBytes",
    "compressedBytes",
    "wiredBytes",
    "vmFreeBytes",
    "gpuAllocBytes",
];
pub const LEVEL_FILE_MAX: usize = 4 << 10;

// mem_guard_probes.py: def parse_vm_stat(text, page_size=None)
fn digits(text: &str, max: usize) -> Option<(i128, &str)> {
    let mut value = 0;
    let mut end = 0;
    for ch in text.chars().take(max) {
        let Some(digit) = decimal_value(ch) else {
            break;
        };
        value = value * 10 + i128::from(digit);
        end += ch.len_utf8();
    }
    (end != 0).then_some((value, &text[end..]))
}

// mem_guard_probes.py: def parse_vm_stat(text, page_size=None)
fn vm_line(text: &str) -> Option<(&str, i128)> {
    let colon = text.as_bytes().iter().take(64).position(|&b| b == b':')?;
    let name = text[..colon].strip_prefix('"').unwrap_or(&text[..colon]);
    let name = name.strip_suffix('"').unwrap_or(name);
    if !name.starts_with(|c: char| c.is_ascii_alphabetic())
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || matches!(b, b' ' | b'-'))
        || name.len() > 61
    {
        return None;
    }
    let tail = &text[colon + 1..];
    if !tail.starts_with(isspace) {
        return None;
    }
    let (count, rest) = digits(lstrip(tail), 20)?;
    let end = rest
        .strip_prefix('.')
        .unwrap_or(rest)
        .trim_start_matches(|c| c != '\n' && isspace(c));
    (end.is_empty() || end.starts_with('\n')).then_some((strip(name), count))
}

// mem_guard_probes.py: def parse_vm_stat(text, page_size=None)
pub fn parse_vm_stat(text: &str, page_size: Option<i128>) -> Result<Value, &'static str> {
    vm_stat_with_fallback(text, || page_size)
}

// mem_guard_probes.py: def parse_vm_stat(text, page_size=None)
fn vm_stat_with_fallback(
    text: &str,
    fallback: impl FnOnce() -> Option<i128>,
) -> Result<Value, &'static str> {
    let page = text
        .match_indices("page size of ")
        .find_map(|(at, marker)| {
            let (page, rest) = digits(&text[at + marker.len()..], 7)?;
            rest.starts_with(" bytes").then_some(page)
        })
        .or_else(fallback)
        .filter(|&p| (4096..=65536).contains(&p) && p & (p - 1) == 0)
        .ok_or("VALUEERROR")?;
    let mut vm = Value::object(vec![
        ("pageSize", Value::integer(page)),
        ("compressedBytes", Value::Null),
        ("wiredBytes", Value::Null),
        ("freeBytes", Value::Null),
        ("swapInBytes", Value::Null),
        ("swapOutBytes", Value::Null),
    ]);
    let mut remaining = text;
    while !remaining.is_empty() {
        let parsed = vm_line(remaining);
        remaining = remaining.split_once('\n').map_or("", |(_, tail)| tail);
        let Some((name, count)) = parsed else {
            continue;
        };
        let field = match name {
            "Pages occupied by compressor" => "compressedBytes",
            "Pages wired down" => "wiredBytes",
            "Pages free" => "freeBytes",
            "Swapins" => "swapInBytes",
            "Swapouts" => "swapOutBytes",
            _ => continue,
        };
        vm.set(
            field,
            if count < 1 << 40 {
                Value::integer(count * page)
            } else {
                Value::Null
            },
        );
    }
    Ok(vm)
}

// mem_guard_probes.py: def parse_swapusage_text(text)
fn swap_part(text: &str) -> Option<(&str, u64, &str)> {
    let body = lstrip(lstrip(text).strip_prefix('=')?);
    let rest = body.trim_start_matches(|c| c == '.' || decimal_value(c).is_some());
    let digits = &body[..body.len() - rest.len()];
    if digits.is_empty() {
        return None;
    }
    let unit = match rest.as_bytes().first() {
        Some(b'K') => 1 << 10,
        Some(b'M') => 1 << 20,
        Some(b'G') => 1 << 30,
        Some(b'T') => 1 << 40,
        _ => return Some((digits, 1, rest)),
    };
    Some((digits, unit, &rest[1..]))
}

// mem_guard_probes.py: def parse_swapusage_text(text)
fn swap_bytes(digits: &str, unit: u64) -> Result<i128, &'static str> {
    let ascii: String = digits
        .chars()
        .map(|ch| match decimal_value(ch) {
            Some(d) => char::from(b'0' + d as u8),
            None => ch,
        })
        .collect();
    let scaled = ascii.parse::<f64>().map_err(|_| "VALUEERROR")? * unit as f64;
    if !scaled.is_finite() {
        return Err("OVERFLOWERROR");
    }
    Ok(scaled.round_ties_even() as i128)
}

// mem_guard_probes.py: def parse_swapusage_text(text)
pub fn parse_swapusage_text(text: &str) -> Result<(i128, i128), &'static str> {
    let (a, unit_a, b, unit_b) = text
        .match_indices("total")
        .find_map(|(at, marker)| {
            let (a, unit_a, rest) = swap_part(&text[at + marker.len()..])?;
            if !rest.starts_with(isspace) {
                return None;
            }
            let (b, unit_b, _) = swap_part(lstrip(rest).strip_prefix("used")?)?;
            Some((a, unit_a, b, unit_b))
        })
        .ok_or("VALUEERROR")?;
    let total = swap_bytes(a, unit_a)?;
    let used = swap_bytes(b, unit_b)?;
    if total > 1 << 50 || used > total + (1 << 20) {
        return Err("VALUEERROR");
    }
    Ok((total, used.min(total)))
}

// mem_guard_probes.py: def parse_xsw_usage(raw)
pub fn parse_xsw_usage(raw: &[u8]) -> Result<(i128, i128), &'static str> {
    if raw.len() < 32 {
        return Err("VALUEERROR");
    }
    let total = u64::from_ne_bytes(raw[..8].try_into().expect("total"));
    let used = u64::from_ne_bytes(raw[16..24].try_into().expect("used"));
    if used > total || total > 1 << 50 {
        return Err("VALUEERROR");
    }
    Ok((i128::from(total), i128::from(used)))
}

// mem_guard_probes.py: def parse_ps(text)
pub fn parse_ps(text: &str) -> Vec<(i128, i128, String)> {
    splitlines(text)
        .into_iter()
        .take(20000)
        .filter_map(|line| {
            let (pid, tail) = digits(lstrip(line), 10)?;
            if !tail.starts_with(isspace) {
                return None;
            }
            let (rss, tail) = digits(lstrip(tail), 12)?;
            if !tail.starts_with(isspace) {
                return None;
            }
            let mut comm = strip(tail);
            if comm.is_empty() {
                let (at, _) = tail.char_indices().next_back()?;
                if at == 0 {
                    return None;
                }
                comm = &tail[at..];
            }
            Some((pid, rss * 1024, comm.to_string()))
        })
        .collect()
}

// mem_guard_probes.py: def parse_simctl_booted(text)
pub fn parse_simctl_booted(text: &str) -> Result<Vec<String>, &'static str> {
    let data = match json::loads(text, json::LOADS) {
        Parsed::Value(data @ Value::Object(_)) => data,
        Parsed::Value(_) => return Err("ATTRIBUTEERROR"),
        Parsed::Invalid => return Err("JSONDECODEERROR"),
        Parsed::TooDeep => return Err("RECURSIONERROR"),
    };
    let Some(devices) = data.get("devices").filter(|v| v.truthy()) else {
        return Ok(Vec::new());
    };
    let Value::Object(runtimes) = devices else {
        return Err("ATTRIBUTEERROR");
    };
    let mut names = Vec::new();
    for (_, group) in runtimes {
        let Value::Array(devices) = group else {
            continue;
        };
        for device in devices {
            if !matches!(device.get("state"), Some(Value::String(state)) if state == "Booted") {
                continue;
            }
            let name = clean_text(device.get("name"), 60);
            if !name.is_empty() {
                names.push(name);
                if names.len() == 16 {
                    return Ok(names);
                }
            }
        }
    }
    Ok(names)
}

// mem_guard_probes.py: def _level_fields(source)
pub fn level_fields(source: &Value) -> Value {
    let pressure = int_in(source.get("pressure"), 1, 4).filter(|&p| p != 3);
    let available = int_in(source.get("availablePercent"), 0, 100);
    let ram = int_in(source.get("ramBytes"), GIB / 4, 1 << 50);
    let used = bytes_or_none(source.get("swapUsedBytes"));
    let total = bytes_or_none(source.get("swapTotalBytes"));
    Value::object(vec![
        ("pressure", pressure.map_or(Value::Null, Value::integer)),
        (
            "availablePercent",
            available.map_or(Value::Null, Value::integer),
        ),
        ("ramBytes", ram.map_or(Value::Null, Value::integer)),
        ("swapUsedBytes", used.map_or(Value::Null, Value::integer)),
        ("swapTotalBytes", total.map_or(Value::Null, Value::integer)),
    ])
}

// mem_guard_probes.py: def read(self)
fn has_level(fields: &Value) -> bool {
    ["pressure", "availablePercent"]
        .iter()
        .any(|key| !matches!(fields.get(key), None | Some(Value::Null)))
}

// mem_guard_probes.py: def write(self, state)
pub fn level_record(state: &Value, now: f64, pid: i128) -> Option<Value> {
    if !matches!(state.get("levelSource"), Some(Value::String(source)) if source == "sysctl")
        || !now.is_finite()
    {
        return None;
    }
    let mut fields = level_fields(state);
    if !has_level(&fields) {
        return None;
    }
    let mut record = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("source", Value::string("sysctl")),
        (
            "writtenAt",
            Value::Float(format!("{now:.3}").parse().expect("rounded timestamp")),
        ),
        ("pid", Value::integer(pid)),
    ]);
    if let Value::Object(entries) = &mut fields {
        for (key, value) in entries.drain(..) {
            record.set(&key, value);
        }
    }
    Some(record)
}

// mem_guard_probes.py: def read(self)
pub fn read_level(raw: &Value, now: f64, max_age: f64) -> Result<Option<Value>, Error> {
    read_level_with(raw, || now, max_age)
}

// mem_guard_probes.py: def read(self)
fn read_level_with(
    raw: &Value,
    clock: impl FnOnce() -> f64,
    max_age: f64,
) -> Result<Option<Value>, Error> {
    if !schema_one(raw.get("schemaVersion"))
        || !matches!(raw.get("source"), Some(Value::String(source)) if source == "sysctl")
    {
        return Ok(None);
    }
    let Some(written) = checked_number_in(raw.get("writtenAt"), 0.0, (1_i64 << 40) as f64)? else {
        return Ok(None);
    };
    let age = clock() - written;
    if !(-1.0..=max_age).contains(&age) {
        return Ok(None);
    }
    let mut fields = level_fields(raw);
    if !has_level(&fields) {
        return Ok(None);
    }
    fields.set("ageSeconds", Value::Float(age.max(0.0)));
    Ok(Some(fields))
}

// mem_guard_probes.py: def read(self)
pub fn parse_level_file(
    data: &[u8],
    regular: bool,
    owner: u32,
    uid: u32,
    mode: u32,
    now: f64,
    max_age: f64,
) -> Result<Option<Value>, Error> {
    if mode & 0o077 != 0 {
        return Ok(None);
    }
    let Some(raw) = read_small_json(data, LEVEL_FILE_MAX, regular, owner, uid) else {
        return Ok(None);
    };
    read_level(&raw, now, max_age)
}

// mem_guard_probes.py: def _cli(self, name)
fn cli_output(text: &str) -> Option<&str> {
    (text.chars().take(4097).count() <= 4096).then(|| strip(text))
}

// mem_guard_probes.py: def _int(self, name)
fn raw_int(raw: &[u8]) -> Option<i128> {
    match raw.len() {
        4 => Some(i128::from(i32::from_ne_bytes(
            raw.try_into().expect("four bytes"),
        ))),
        8 => Some(i128::from(u64::from_ne_bytes(
            raw.try_into().expect("eight bytes"),
        ))),
        _ => None,
    }
}

// mem_guard_probes.py: def _int(self, name)
fn text_int(text: &str) -> Option<i128> {
    let (value, rest) = digits(text.strip_prefix('-').unwrap_or(text), 20)?;
    rest.is_empty()
        .then_some(if text.starts_with('-') { -value } else { value })
}

// mem_guard_probes.py: def _int(self, name)
pub fn sysctl_int(raw: &[u8], text: &str) -> Option<i128> {
    raw_int(raw).or_else(|| text_int(cli_output(text)?))
}

// mem_guard_probes.py: def page_size(self)
pub fn page_size(value: Option<i128>) -> Option<i128> {
    value.filter(|size| (4096..=65536).contains(size))
}

// mem_guard_probes.py: def swap(self)
pub fn swap(raw: &[u8], text: &str) -> Result<Option<(i128, i128)>, &'static str> {
    swap_with_fallback(raw, || cli_output(text))
}

// mem_guard_probes.py: def swap(self)
fn swap_with_fallback<T: AsRef<str>>(
    raw: &[u8],
    cli: impl FnOnce() -> Option<T>,
) -> Result<Option<(i128, i128)>, &'static str> {
    if let Ok(pair) = parse_xsw_usage(raw) {
        return Ok(Some(pair));
    }
    let Some(text) = cli() else {
        return Ok(None);
    };
    match parse_swapusage_text(text.as_ref()) {
        Ok(pair) => Ok(Some(pair)),
        Err("VALUEERROR") => Ok(None),
        Err(code) => Err(code),
    }
}

// mem_guard_probes.py: def _memory_pressure_percent(self)
fn memory_pressure_match(text: &str) -> Option<i128> {
    text.match_indices("System-wide memory free percentage:")
        .find_map(|(at, marker)| {
            let (value, rest) = digits(lstrip(&text[at + marker.len()..]), 3)?;
            rest.starts_with('%').then_some(value)
        })
}

// mem_guard_probes.py: def _memory_pressure_percent(self)
pub fn memory_pressure_percent(text: &str) -> Option<i128> {
    memory_pressure_match(text).filter(|&percent| percent <= 100)
}

// mem_guard_probes.py: def _fallback(self, state)
fn fallback(state: &mut Value, level: Option<&Value>, memory_pressure: Option<i128>) {
    if let Some(level) = level.filter(|record| has_level(record)) {
        let age = number(level.get("ageSeconds")).expect("validated level age");
        for key in &STATE_KEYS[..5] {
            if state.get(key) == Some(&Value::Null) {
                state.set(key, level.get(key).cloned().unwrap_or(Value::Null));
            }
        }
        state.set("levelSource", Value::string("level-file"));
        state.set(
            "levelAgeSeconds",
            Value::Float(format!("{age:.1}").parse().expect("rounded age")),
        );
    } else if let Some(percent) = memory_pressure.filter(|p| (0..=100).contains(p)) {
        state.set("availablePercent", Value::integer(percent));
        state.set("levelSource", Value::string("memory_pressure"));
    }
}

// mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
pub fn read(probes: &Value, level: Option<&Value>, memory_pressure: Option<i128>) -> Value {
    let fields = level_fields(probes);
    let mut state = Value::object(
        STATE_KEYS
            .into_iter()
            .map(|key| (key, fields.get(key).cloned().unwrap_or(Value::Null)))
            .collect(),
    );
    state.set(
        "sampledAt",
        probes.get("sampledAt").cloned().unwrap_or(Value::Null),
    );
    if has_level(&state) {
        state.set("levelSource", Value::string("sysctl"));
    } else {
        state.set("levelSource", Value::Null);
        fallback(&mut state, level, memory_pressure);
    }
    if let Some(vm) = probes.get("vmStat").filter(|vm| vm.truthy()) {
        for key in [
            "compressedBytes",
            "wiredBytes",
            "swapInBytes",
            "swapOutBytes",
        ] {
            state.set(key, vm.get(key).cloned().unwrap_or(Value::Null));
        }
        state.set(
            "vmStatSampledAt",
            probes
                .get("vmStatSampledAt")
                .cloned()
                .unwrap_or(Value::Null),
        );
    }
    state.set(
        "vmFreeBytes",
        probes.get("vmFreeBytes").cloned().unwrap_or(Value::Null),
    );
    state.set(
        "gpuAllocBytes",
        bytes_or_none(probes.get("gpuAllocBytes")).map_or(Value::Null, Value::integer),
    );
    state
}

pub struct LevelFile {
    pub path: std::path::PathBuf,
    max_age: f64,
    clock: fn() -> f64,
    uid: u32,
}

impl LevelFile {
    // mem_guard_probes.py: def __init__(self, path=None, *, max_age=DEFAULTS["level_file_max_age_seconds"], clock=None, uid=None)
    pub fn new(path: std::path::PathBuf, max_age: f64, clock: fn() -> f64, uid: u32) -> LevelFile {
        LevelFile {
            path,
            max_age,
            clock,
            uid,
        }
    }

    // mem_guard_probes.py: def write(self, state)
    pub fn write(&self, state: &Value) -> Result<bool, crate::mem_guard_common::Error> {
        use std::os::unix::fs::OpenOptionsExt;
        let pid = i128::from(std::process::id());
        let Some(record) = level_record(state, (self.clock)(), pid) else {
            return Ok(false);
        };
        let directory = self.path.parent().expect("level file has a parent");
        match crate::mem_guard_common::ensure_private_dir(directory, self.uid) {
            Err(error @ crate::mem_guard_common::Error::RegistryError(_)) => return Err(error),
            Err(_) => return Ok(false),
            Ok(()) => {}
        }
        let name = self
            .path
            .file_name()
            .expect("level file name")
            .to_string_lossy();
        let Ok(suffix) = crate::urandom::token_hex(4) else {
            return Ok(false);
        };
        let tmp = directory.join(format!(".{name}.{pid}.{suffix}.tmp"));
        let Ok(mut file) = std::fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(agiw_posix_sys::O_NOFOLLOW)
            .open(&tmp)
        else {
            return Ok(false);
        };
        let written = crate::mem_guard_common::dumps(&record)
            .is_ok_and(|bytes| crate::mem_guard_common::write_all(&mut file, &bytes).is_ok());
        drop(file);
        let replaced = written && std::fs::rename(&tmp, &self.path).is_ok();
        let cleaned = match std::fs::remove_file(&tmp) {
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            Ok(()) => true,
        };
        Ok(replaced && cleaned)
    }

    // mem_guard_probes.py: def read(self)
    pub fn read(&self) -> Result<Option<Value>, Error> {
        use std::os::unix::fs::OpenOptionsExt;
        let Ok(file) = std::fs::File::options()
            .read(true)
            .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
            .open(&self.path)
        else {
            return Ok(None);
        };
        self.read_from(file)
    }

    // mem_guard_probes.py: def read(self)
    pub fn read_from(&self, mut file: std::fs::File) -> Result<Option<Value>, Error> {
        use std::io::Read;
        use std::os::unix::fs::MetadataExt;
        let Ok(info) = file.metadata() else {
            return Ok(None);
        };
        if !info.is_file()
            || info.uid() != self.uid
            || info.mode() & 0o077 != 0
            || info.size() > LEVEL_FILE_MAX as u64
        {
            return Ok(None);
        }
        let mut data = [0; LEVEL_FILE_MAX + 1];
        let Ok(n) = file.read(&mut data) else {
            return Ok(None);
        };
        let Some(raw) = read_small_json(&data[..n], LEVEL_FILE_MAX, true, info.uid(), self.uid)
        else {
            return Ok(None);
        };
        drop(file);
        read_level_with(&raw, self.clock, self.max_age)
    }
}

pub const VM_PATH: &str = "/System/Volumes/VM";
const PS_ENV: [(&str, &str); 3] = [
    ("LC_ALL", "C"),
    ("TZ", "UTC0"),
    ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
];
const OUTPUT_MAX: usize = 8 << 20;
const VM_STAT_EVERY: f64 = 5.0;
const VM_FREE_EVERY: f64 = 10.0;
const CONSUMERS_EVERY: f64 = 10.0;
const SIMULATORS_EVERY: f64 = 30.0;
const CLI_RETRY: f64 = 30.0;

type Runner = dyn Fn(&[&str], Duration, Option<&[(&str, &str)]>) -> Outcome + Send + Sync;
type Sysctl = dyn Fn(&str, usize) -> Option<Vec<u8>> + Send + Sync;
type Statvfs = dyn Fn(&Path) -> std::io::Result<u128> + Send + Sync;
type Clock = dyn Fn() -> f64 + Send + Sync;

pub struct ProbeOptions {
    pub runner: Box<Runner>,
    pub sysctl: Box<Sysctl>,
    pub statvfs: Box<Statvfs>,
    pub clock: Box<Clock>,
    pub wall: Box<Clock>,
    pub vm_path: PathBuf,
    pub background: bool,
    pub level_file: Option<LevelFile>,
    pub memory_pressure: bool,
}

// CPython 3.13, Modules/timemodule.c: time_time
pub fn wall_seconds(now: SystemTime) -> f64 {
    crate::civil_time::unix_nanos(now) as f64 / 1_000_000_000.0
}

impl Default for ProbeOptions {
    // mem_guard_probes.py: def __init__(self, *, sysctl=None, runner=None, statvfs=None, clock=None, wall=None, vm_path=VM_PATH, background=False, level_file=None, memory_pressure=False)
    fn default() -> Self {
        static START: OnceLock<Instant> = OnceLock::new();
        Self {
            runner: Box::new(|args, timeout, env| {
                crate::process::run_interruptible(args, timeout, env)
            }),
            sysctl: Box::new(agiw_posix_sys::sysctl_by_name),
            statvfs: Box::new(agiw_posix_sys::statvfs_available),
            clock: Box::new(|| START.get_or_init(Instant::now).elapsed().as_secs_f64()),
            wall: Box::new(|| wall_seconds(SystemTime::now())),
            vm_path: PathBuf::from(VM_PATH),
            background: false,
            level_file: None,
            memory_pressure: false,
        }
    }
}

type Sample<T> = (f64, Option<T>);
type Slot<T> = fn(&mut Cache) -> &mut Option<Sample<T>>;

#[derive(Default)]
struct Cache {
    ram: Option<i128>,
    page: Option<i128>,
    cli_failed: HashMap<&'static str, f64>,
    pending: HashSet<&'static str>,
    vm_stat: Option<Sample<Value>>,
    vm_free: Option<Sample<u128>>,
    ps: Option<Sample<Arc<[Value]>>>,
    simulators: Option<Sample<Vec<String>>>,
}

#[derive(Clone, Default)]
// mem_guard_probes.py: class Probes
pub struct Probes {
    options: Arc<ProbeOptions>,
    cache: Arc<Mutex<Cache>>,
}

impl Probes {
    // mem_guard_probes.py: def __init__(self, *, sysctl=None, runner=None, statvfs=None, clock=None, wall=None, vm_path=VM_PATH, background=False, level_file=None, memory_pressure=False)
    pub fn new(options: ProbeOptions) -> Self {
        Self {
            options: Arc::new(options),
            cache: Arc::default(),
        }
    }

    // mem_guard.py: def _run(runner, args, timeout, env=None)
    fn run(&self, args: &[&str], seconds: u64, env: Option<&[(&str, &str)]>) -> Option<String> {
        match (self.options.runner)(args, Duration::from_secs(seconds), env) {
            Outcome::Exited {
                code: Some(0),
                stdout,
                ..
            } if stdout.chars().take(OUTPUT_MAX + 1).count() <= OUTPUT_MAX => Some(stdout),
            _ => None,
        }
    }

    // mem_guard_probes.py: def _raw(self, name, size)
    fn raw(&self, name: &str, size: usize) -> Option<Vec<u8>> {
        (self.options.sysctl)(name, size).filter(|bytes| !bytes.is_empty())
    }

    // mem_guard_probes.py: def _cli(self, name)
    fn retry<T>(&self, name: &'static str, attempt: impl FnOnce() -> Option<T>) -> Option<T> {
        let now = (self.options.clock)();
        let failed = self
            .cache
            .lock()
            .expect("probe cache")
            .cli_failed
            .get(name)
            .copied();
        if failed.is_some_and(|at| now - at < CLI_RETRY) {
            return None;
        }
        let value = attempt();
        let mut cache = self.cache.lock().expect("probe cache");
        if value.is_some() {
            cache.cli_failed.remove(name);
        } else {
            cache.cli_failed.insert(name, now);
        }
        value
    }

    // mem_guard_probes.py: def _cli(self, name)
    fn cli(&self, name: &'static str) -> Option<String> {
        self.retry(name, || {
            let out = self.run(&["/usr/sbin/sysctl", "-n", name], 2, None)?;
            cli_output(&out).map(str::to_owned)
        })
    }

    // mem_guard_probes.py: def _int(self, name)
    fn int(&self, name: &'static str) -> Option<i128> {
        self.raw(name, 8)
            .and_then(|raw| raw_int(&raw))
            .or_else(|| text_int(&self.cli(name)?))
    }

    // mem_guard_probes.py: def pressure(self)
    pub fn pressure(&self) -> Option<i128> {
        self.int("kern.memorystatus_vm_pressure_level")
            .filter(|value| matches!(value, 1 | 2 | 4))
    }

    // mem_guard_probes.py: def available_percent(self)
    pub fn available_percent(&self) -> Option<i128> {
        self.int("kern.memorystatus_level")
            .filter(|value| (0..=100).contains(value))
    }

    // mem_guard_probes.py: def ram_bytes(self)
    pub fn ram_bytes(&self) -> Option<i128> {
        if let Some(ram) = self.cache.lock().expect("probe cache").ram {
            return Some(ram);
        }
        let ram = self
            .int("hw.memsize")
            .filter(|n| (GIB / 4..=1 << 50).contains(n))?;
        self.cache.lock().expect("probe cache").ram = Some(ram);
        Some(ram)
    }

    // mem_guard_probes.py: def page_size(self)
    pub fn page_size(&self) -> Option<i128> {
        if let Some(page) = self.cache.lock().expect("probe cache").page {
            return Some(page);
        }
        let page = page_size(self.int("hw.pagesize"))?;
        self.cache.lock().expect("probe cache").page = Some(page);
        Some(page)
    }

    // mem_guard_probes.py: def swap(self)
    pub fn swap(&self) -> Result<Option<(i128, i128)>, &'static str> {
        let raw = self.raw("vm.swapusage", 32);
        swap_with_fallback(raw.as_deref().unwrap_or_default(), || {
            self.cli("vm.swapusage")
        })
    }

    // mem_guard_probes.py: def _memory_pressure_percent(self)
    fn memory_pressure_percent(&self) -> Option<i128> {
        self.retry("memory_pressure", || {
            memory_pressure_match(&self.run(&["/usr/bin/memory_pressure", "-Q"], 2, None)?)
        })
        .filter(|&value| value <= 100)
    }

    // mem_guard_probes.py: def _cached(self, key, every, fn)
    fn cached<T: Clone + 'static>(
        &self,
        key: &'static str,
        every: f64,
        slot: Slot<T>,
        probe: fn(&Self) -> Option<T>,
    ) -> Sample<T> {
        let now = (self.options.clock)();
        let mut cache = self.cache.lock().expect("probe cache");
        let hit = slot(&mut cache);
        if let Some((at, value)) = hit {
            if (0.0..every).contains(&(now - *at)) {
                return (*at, value.clone());
            }
        }
        if self.options.background {
            let latest = hit.clone().unwrap_or((now, None));
            if cache.pending.insert(key) {
                drop(cache);
                self.refresh(key, slot, probe);
            }
            return latest;
        }
        drop(cache);
        let sample = (now, probe(self));
        *slot(&mut self.cache.lock().expect("probe cache")) = Some(sample.clone());
        sample
    }

    // mem_guard_probes.py: def _refresh(self, key, fn)
    fn refresh<T: 'static>(&self, key: &'static str, slot: Slot<T>, probe: fn(&Self) -> Option<T>) {
        let probes = self.clone();
        let worker = std::thread::Builder::new()
            .name(format!("mem-guard-{key}"))
            .spawn(move || {
                // Never keep serving cached safety readings after a failed refresh.
                if crate::catch_panic(|| {
                    let value = probe(&probes);
                    let at = (probes.options.clock)();
                    let mut cache = probes.cache.lock().expect("probe cache");
                    *slot(&mut cache) = Some((at, value));
                    cache.pending.remove(key);
                })
                .is_err()
                {
                    std::process::exit(1);
                }
            });
        if worker.is_err() {
            self.cache.lock().expect("probe cache").pending.remove(key);
        }
    }

    // mem_guard_probes.py: def settle(self, timeout=5.0)
    pub fn settle(&self, timeout: f64) -> bool {
        let start = Instant::now();
        while start.elapsed().as_secs_f64() < timeout {
            if self.cache.lock().expect("probe cache").pending.is_empty() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    // mem_guard_probes.py: def vm_stat(self)
    fn vm_sample(&self) -> Sample<Value> {
        self.cached(
            "vm_stat",
            VM_STAT_EVERY,
            |cache| &mut cache.vm_stat,
            |probes| {
                let out = probes.run(&["/usr/bin/vm_stat"], 2, None)?;
                vm_stat_with_fallback(&out, || probes.page_size()).ok()
            },
        )
    }

    // mem_guard_probes.py: def vm_stat(self)
    pub fn vm_stat(&self) -> Option<Value> {
        self.vm_sample().1
    }

    // mem_guard_probes.py: def vm_free(self)
    pub fn vm_free(&self) -> Option<u128> {
        self.cached(
            "vm_free",
            VM_FREE_EVERY,
            |cache| &mut cache.vm_free,
            |probes| {
                [probes.options.vm_path.as_path(), Path::new("/")]
                    .into_iter()
                    .find_map(|path| (probes.options.statvfs)(path).ok())
            },
        )
        .1
    }

    // mem_guard_probes.py: def _ps_rows(self)
    fn ps_rows(&self) -> Option<Vec<(i128, i128, String)>> {
        let out = self.run(&["/bin/ps", "-axo", "pid=,rss=,comm="], 2, Some(&PS_ENV))?;
        Some(parse_ps(&out))
    }

    // mem_guard_probes.py: def simulators(self)
    pub fn simulators(&self) -> Option<Vec<String>> {
        self.cached(
            "simulators",
            SIMULATORS_EVERY,
            |cache| &mut cache.simulators,
            |probes| {
                let out = probes.run(
                    &[
                        "/usr/bin/xcrun",
                        "simctl",
                        "list",
                        "devices",
                        "booted",
                        "-j",
                    ],
                    5,
                    None,
                )?;
                parse_simctl_booted(&out).ok()
            },
        )
        .1
    }

    // mem_guard_probes.py: def consumers(self, models=None, gpu_alloc_bytes=None)
    pub fn consumers(
        &self,
        models: Option<&[Value]>,
        gpu_alloc_bytes: Option<&Value>,
    ) -> Option<Vec<Value>> {
        let base = self
            .cached(
                "ps",
                CONSUMERS_EVERY,
                |cache| &mut cache.ps,
                |probes| Some(group_rows(&probes.ps_rows()?, 3).into()),
            )
            .1?;
        let sims = if base
            .iter()
            .any(|row| matches!(row.get("group"), Some(Value::String(s)) if s == "ios-simulator"))
        {
            self.simulators().map(|names| {
                names
                    .into_iter()
                    .map(crate::json::PyStr::from)
                    .collect::<Vec<_>>()
            })
        } else {
            None
        };
        Some(decorate_consumers(
            &base,
            models,
            sims.as_deref(),
            gpu_alloc_bytes,
        ))
    }

    // mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
    pub fn read(&self, gpu_alloc_bytes: Option<&Value>) -> Value {
        let sampled_at = (self.options.wall)();
        let pressure = self.pressure();
        let available = self.available_percent();
        let ram = self.ram_bytes();
        let swap = match self.swap() {
            Ok(value) => value,
            Err("OVERFLOWERROR") => None,
            Err(code) => panic!("unexpected swap error: {code}"),
        };
        let mut level = None;
        let mut percent = None;
        if pressure.is_none() && available.is_none() {
            match self
                .options
                .level_file
                .as_ref()
                .map_or(Ok(None), LevelFile::read)
            {
                Ok(None) if self.options.memory_pressure => {
                    percent = self.memory_pressure_percent()
                }
                Ok(value) => level = value,
                Err(_) => {}
            }
        }
        let (at, vm) = self.vm_sample();
        let free = self.vm_free();
        let fields = Value::object(vec![
            ("sampledAt", Value::Float(sampled_at)),
            ("pressure", pressure.map_or(Value::Null, Value::integer)),
            (
                "availablePercent",
                available.map_or(Value::Null, Value::integer),
            ),
            ("ramBytes", ram.map_or(Value::Null, Value::integer)),
            (
                "swapTotalBytes",
                swap.map_or(Value::Null, |(total, _)| Value::integer(total)),
            ),
            (
                "swapUsedBytes",
                swap.map_or(Value::Null, |(_, used)| Value::integer(used)),
            ),
            ("vmStat", vm.unwrap_or(Value::Null)),
            ("vmStatSampledAt", Value::Float(at)),
            (
                "vmFreeBytes",
                free.map_or(Value::Null, |n| Value::Integer(n.to_string())),
            ),
            (
                "gpuAllocBytes",
                gpu_alloc_bytes.cloned().unwrap_or(Value::Null),
            ),
        ]);
        read(&fields, level.as_ref(), percent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_swapusage_digits_overflow() {
        let text = format!("total = {} used = 0", "9".repeat(400));
        assert_eq!(parse_swapusage_text(&text), Err("OVERFLOWERROR"));
        assert_eq!(swap(&[], &text), Err("OVERFLOWERROR"));

        let text = format!("total = {} used = 0", "9".repeat(20));
        assert_eq!(parse_swapusage_text(&text), Err("VALUEERROR"));
        assert_eq!(swap(&[], &text), Ok(None));
    }
}
