use crate::json::Value;
use crate::process::{self, Outcome};
use std::collections::BTreeMap;
use std::time::Duration;

pub const CEILING_ENV: &str = "AGIW_GPU_WORKING_SET_BYTES";
pub const CEILING_SOURCE: &str = "Metal recommendedMaxWorkingSetSize (read by the app shell)";
const CEILING_MIN: u128 = 1 << 30;
const CEILING_MAX: u128 = 1 << 50;
const MAX_OUTPUT: usize = 1 << 20;

// gpu_probe.py: def _percent(stats: dict[str, int], key: str) -> int | None
pub fn percent(stats: &BTreeMap<String, u128>, key: &str) -> Option<u128> {
    stats.get(key).copied().filter(|value| *value <= 100)
}

// gpu_probe.py: def _bytes(stats: dict[str, int], key: str) -> int | None
pub fn bytes(stats: &BTreeMap<String, u128>, key: &str) -> Option<u128> {
    stats
        .get(key)
        .copied()
        .filter(|value| *value <= CEILING_MAX)
}

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
pub fn parse(output: &str) -> Result<Value, &'static str> {
    let Some(stat_start) = output.find("\"PerformanceStatistics\" = {") else {
        return Err("no GPU performance statistics");
    };
    let body_start = stat_start + "\"PerformanceStatistics\" = {".len();
    let Some(stat_end) = output[body_start..].find('}') else {
        return Err("no GPU performance statistics");
    };
    let body = &output[body_start..body_start + stat_end];
    let mut stats = BTreeMap::new();
    let mut cursor = 0;
    while let Some(offset) = body[cursor..].find('"') {
        let opening = cursor + offset;
        let start = opening + 1;
        let Some(end_offset) = body[start..].find('"') else {
            break;
        };
        let end = start + end_offset;
        let key = &body[start..end];
        if key.is_empty() || key.chars().count() > 64 || !body[end + 1..].starts_with('=') {
            cursor = end;
            continue;
        }
        let digits_start = end + 2;
        let mut digits_end = digits_start;
        let mut value = 0u128;
        let mut count = 0;
        for (offset, character) in body[digits_start..].char_indices() {
            let Some(digit) = crate::python_str::decimal_value(character) else {
                break;
            };
            value = value * 10 + u128::from(digit);
            count += 1;
            digits_end = digits_start + offset + character.len_utf8();
            if count == 20 {
                break;
            }
        }
        if count > 0 {
            stats.insert(key.to_string(), value);
            cursor = digits_end;
        } else {
            cursor = end;
        }
    }
    let model = capture_quoted(output, "\"model\" = \"");
    let cores = capture_digits(output, "\"gpu-core-count\" = ", 4)
        .and_then(|n| (n > 0 && n <= 1024).then_some(n));
    Ok(Value::object(vec![
        ("model", model.map_or(Value::Null, |s| Value::string(&s))),
        (
            "cores",
            cores.map_or(Value::Null, |n| Value::integer(n as i128)),
        ),
        (
            "utilizationPercent",
            number(percent(&stats, "Device Utilization %")),
        ),
        (
            "rendererPercent",
            number(percent(&stats, "Renderer Utilization %")),
        ),
        (
            "tilerPercent",
            number(percent(&stats, "Tiler Utilization %")),
        ),
        (
            "allocatedBytes",
            number(bytes(&stats, "Alloc system memory")),
        ),
        ("inUseBytes", number(bytes(&stats, "In use system memory"))),
    ]))
}

// gpu_probe.py: def working_set_ceiling(environ: Mapping[str, str] | None = None) -> tuple[int | None, str]
pub fn working_set_ceiling(raw: Option<&str>) -> (Option<u128>, &'static str) {
    let Some(raw) = raw else {
        return (None, "unknown: not passed in by the app shell");
    };
    if raw.is_empty()
        || raw.len() > 16
        || raw.starts_with('0')
        || !raw.bytes().all(|byte| byte.is_ascii_digit())
    {
        return (None, "unknown: the app shell passed an invalid value");
    }
    match raw.parse::<u128>() {
        Ok(value) if (CEILING_MIN..=CEILING_MAX).contains(&value) => (Some(value), CEILING_SOURCE),
        _ => (None, "unknown: the app shell passed an invalid value"),
    }
}

// gpu_probe.py: def mac_gpu(runner=subprocess.run, environ: Mapping[str, str] | None = None) -> tuple[dict[str, Any] | None, dict[str, Any]]
pub fn mac_gpu() -> Value {
    let raw = match std::env::var(CEILING_ENV) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotUnicode(_)) => Some(String::new()),
        Err(std::env::VarError::NotPresent) => None,
    };
    mac_gpu_result(run_ioreg().map_err(|_| ()), raw.as_deref())
}

// gpu_probe.py: def mac_gpu(runner=subprocess.run, environ: Mapping[str, str] | None = None) -> tuple[dict[str, Any] | None, dict[str, Any]]
pub fn mac_gpu_result(output: Result<(i32, String), ()>, raw_ceiling: Option<&str>) -> Value {
    let (ceiling, ceiling_source) = working_set_ceiling(raw_ceiling);
    let live = output.and_then(|(status, stdout)| {
        if status != 0 || stdout.chars().count() > MAX_OUTPUT {
            Err(())
        } else {
            parse(&stdout).map_err(|_| ())
        }
    });
    let (gpu, state, age, detail) = match live {
        Ok(mut gpu) => {
            gpu.set("ageSeconds", Value::Float(0.0));
            gpu.set("unifiedMemoryCeilingBytes", number(ceiling));
            gpu.set("unifiedMemoryCeilingSource", Value::string(ceiling_source));
            let detail = format!(
                "GPU utilisation and memory sampled from ioreg; unified-memory ceiling {}",
                if ceiling.is_some() {
                    "from Metal (app shell)"
                } else {
                    ceiling_source
                }
            );
            (Some(gpu), "live", Value::Float(0.0), detail)
        }
        Err(()) if ceiling.is_some() => {
            let gpu = Value::object(vec![
                ("model", Value::Null),
                ("cores", Value::Null),
                ("utilizationPercent", Value::Null),
                ("rendererPercent", Value::Null),
                ("tilerPercent", Value::Null),
                ("allocatedBytes", Value::Null),
                ("inUseBytes", Value::Null),
                ("ageSeconds", Value::Null),
                ("unifiedMemoryCeilingBytes", number(ceiling)),
                ("unifiedMemoryCeilingSource", Value::string(ceiling_source)),
            ]);
            (Some(gpu), "unavailable", Value::Null, "GPU statistics from ioreg unavailable; unified-memory ceiling from Metal (app shell)".to_string())
        }
        Err(()) => (
            None,
            "unavailable",
            Value::Null,
            "GPU statistics unavailable".to_string(),
        ),
    };
    Value::Array(vec![
        gpu.unwrap_or(Value::Null),
        Value::object(vec![
            ("id", Value::string("mac-gpu")),
            ("label", Value::string("Mac GPU")),
            ("state", Value::string(state)),
            ("ageSeconds", age),
            ("detail", Value::string(&detail)),
        ]),
    ])
}

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
fn capture_quoted(output: &str, marker: &str) -> Option<String> {
    let mut cursor = 0;
    while let Some(found) = output[cursor..].find(marker) {
        let start = cursor + found + marker.len();
        if let Some(end_offset) = output[start..].find('"') {
            let end = start + end_offset;
            let value = &output[start..end];
            if (1..=64).contains(&value.chars().count()) {
                return Some(value.to_string());
            }
        }
        cursor = cursor + found + 1;
    }
    None
}

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
fn capture_digits(output: &str, marker: &str, limit: usize) -> Option<u128> {
    let mut cursor = 0;
    while let Some(found) = output[cursor..].find(marker) {
        let start = cursor + found + marker.len();
        let mut value = 0u128;
        let mut count = 0;
        for character in output[start..].chars() {
            let Some(digit) = crate::python_str::decimal_value(character) else {
                break;
            };
            value = value * 10 + u128::from(digit);
            count += 1;
            if count == limit {
                break;
            }
        }
        if count > 0 {
            return Some(value);
        }
        cursor = cursor + found + 1;
    }
    None
}

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
fn number(value: Option<u128>) -> Value {
    value.map_or(Value::Null, |number| Value::integer(number as i128))
}

// gpu_probe.py: def mac_gpu(runner=subprocess.run, environ: Mapping[str, str] | None = None) -> tuple[dict[str, Any] | None, dict[str, Any]]
pub fn run_ioreg() -> std::io::Result<(i32, String)> {
    let argv = [
        "/usr/sbin/ioreg",
        "-r",
        "-d",
        "1",
        "-w",
        "0",
        "-c",
        "IOAccelerator",
    ]
    .map(str::to_string);
    match process::run(&argv, None, &[], Duration::from_millis(1500)) {
        Outcome::Exited {
            code: Some(code),
            stdout,
        } => Ok((code, stdout)),
        Outcome::NotStarted(kind) => Err(std::io::Error::new(kind, "ioreg could not start")),
        Outcome::Undecodable | Outcome::TimedOut | Outcome::Exited { code: None, .. } => Err(
            std::io::Error::new(std::io::ErrorKind::InvalidData, "ioreg output unavailable"),
        ),
    }
}
