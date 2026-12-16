use crate::json::{self, Parsed, Value};
use crate::mem_guard_common::{
    bytes_or_none, clean_text, int_in, number, number_in, read_small_json, schema_one, GIB,
};
use crate::python_str::{decimal_value, isspace, lstrip, splitlines, strip};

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
    let header = text
        .match_indices("page size of ")
        .find_map(|(at, marker)| {
            let (page, rest) = digits(&text[at + marker.len()..], 7)?;
            rest.starts_with(" bytes").then_some(page)
        });
    let page = header
        .or(page_size)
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
    assert!(scaled.is_finite(), "float overflow in vm.swapusage");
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
    let fields = level_fields(state);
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
    if let Value::Object(entries) = fields {
        for (key, value) in entries {
            record.set(&key, value);
        }
    }
    Some(record)
}

// mem_guard_probes.py: def read(self)
pub fn read_level(raw: &Value, now: f64, max_age: f64) -> Option<Value> {
    if !schema_one(raw.get("schemaVersion"))
        || !matches!(raw.get("source"), Some(Value::String(source)) if source == "sysctl")
    {
        return None;
    }
    let age = now - number_in(raw.get("writtenAt"), 0.0, (1_i64 << 40) as f64)?;
    if !(-1.0..=max_age).contains(&age) {
        return None;
    }
    let mut fields = level_fields(raw);
    if !has_level(&fields) {
        return None;
    }
    fields.set("ageSeconds", Value::Float(age.max(0.0)));
    Some(fields)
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
) -> Option<Value> {
    if mode & 0o077 != 0 {
        return None;
    }
    let raw = read_small_json(data, LEVEL_FILE_MAX, regular, owner, uid)?;
    read_level(&raw, now, max_age)
}

// mem_guard_probes.py: def _cli(self, name)
fn cli_output(text: &str) -> Option<&str> {
    (text.chars().take(4097).count() <= 4096).then(|| strip(text))
}

// mem_guard_probes.py: def _int(self, name)
pub fn sysctl_int(raw: &[u8], text: &str) -> Option<i128> {
    match raw.len() {
        4 => Some(i128::from(i32::from_ne_bytes(
            raw.try_into().expect("four bytes"),
        ))),
        8 => Some(i128::from(u64::from_ne_bytes(
            raw.try_into().expect("eight bytes"),
        ))),
        _ => {
            let text = cli_output(text)?;
            let (value, rest) = digits(text.strip_prefix('-').unwrap_or(text), 20)?;
            rest.is_empty()
                .then_some(if text.starts_with('-') { -value } else { value })
        }
    }
}

// mem_guard_probes.py: def page_size(self)
pub fn page_size(value: Option<i128>) -> Option<i128> {
    value.filter(|size| (4096..=65536).contains(size))
}

// mem_guard_probes.py: def swap(self)
pub fn swap(raw: &[u8], text: &str) -> Option<(i128, i128)> {
    parse_xsw_usage(raw)
        .ok()
        .or_else(|| parse_swapusage_text(cli_output(text)?).ok())
}

// mem_guard_probes.py: def _memory_pressure_percent(self)
pub fn memory_pressure_percent(text: &str) -> Option<i128> {
    text.match_indices("System-wide memory free percentage:")
        .find_map(|(at, marker)| {
            let (value, rest) = digits(lstrip(&text[at + marker.len()..]), 3)?;
            rest.starts_with('%').then_some(value)
        })
        .filter(|&percent| percent <= 100)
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
        use std::io::Write;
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
        let tmp = directory.join(format!(
            ".{name}.{pid}.{}.tmp",
            crate::urandom::token_hex(4)
        ));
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
            .is_ok_and(|bytes| file.write_all(&bytes).is_ok());
        drop(file);
        let replaced = written && std::fs::rename(&tmp, &self.path).is_ok();
        let cleaned = match std::fs::remove_file(&tmp) {
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            Ok(()) => true,
        };
        Ok(replaced && cleaned)
    }

    // mem_guard_probes.py: def read(self)
    pub fn read(&self) -> Option<Value> {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let file = std::fs::File::options()
            .read(true)
            .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
            .open(&self.path)
            .ok()?;
        let info = file.metadata().ok()?;
        let mut data = Vec::new();
        if info.is_file() && info.size() <= LEVEL_FILE_MAX as u64 {
            file.take(LEVEL_FILE_MAX as u64 + 1)
                .read_to_end(&mut data)
                .ok()?;
        }
        parse_level_file(
            &data,
            info.is_file(),
            info.uid(),
            self.uid,
            info.mode(),
            (self.clock)(),
            self.max_age,
        )
    }
}
