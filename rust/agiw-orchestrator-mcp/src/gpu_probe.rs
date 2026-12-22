use crate::json::Value;
use crate::process::{self, Outcome};
use crate::python_str::decimal_value;
use std::collections::HashMap;
use std::time::Duration;

const IOREG: &str = "/usr/sbin/ioreg";
pub const CEILING_ENV: &str = "AGIW_GPU_WORKING_SET_BYTES";
pub const CEILING_SOURCE: &str = "Metal recommendedMaxWorkingSetSize (read by the app shell)";
const CEILING_MIN: i128 = 1 << 30;
const CEILING_MAX: i128 = 1 << 50;
const MAX_OUTPUT: usize = 1 << 20;

// gpu_probe.py: def _percent(stats: dict[str, int], key: str) -> int | None
pub fn percent(stats: &HashMap<&str, i128>, key: &str) -> Option<i128> {
    stats.get(key).copied().filter(|n| (0..=100).contains(n))
}

// gpu_probe.py: def _bytes(stats: dict[str, int], key: str) -> int | None
pub fn bytes(stats: &HashMap<&str, i128>, key: &str) -> Option<i128> {
    stats
        .get(key)
        .copied()
        .filter(|n| (0..=1 << 50).contains(n))
}

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
fn digits(text: &str, limit: usize) -> Option<i128> {
    text.chars()
        .take(limit)
        .map_while(decimal_value)
        .map(i128::from)
        .reduce(|value, digit| value * 10 + digit)
}

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
fn statistics(body: &str) -> HashMap<&str, i128> {
    let mut stats = HashMap::new();
    let mut parts = body.split('"').skip(1).peekable();
    while let Some(key) = parts.next() {
        if !(1..=64).contains(&key.chars().count()) {
            continue;
        }
        if let Some(value) = parts
            .peek()
            .and_then(|tail| tail.strip_prefix('='))
            .and_then(|text| digits(text, 20))
        {
            stats.insert(key, value);
            parts.next();
        }
    }
    stats
}

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
fn gpu_fields(model: Option<&str>, cores: Option<i128>, stats: &HashMap<&str, i128>) -> Value {
    let number = |value: Option<i128>| value.map_or(Value::Null, Value::integer);
    Value::object(vec![
        ("model", model.map_or(Value::Null, Value::string)),
        ("cores", number(cores)),
        (
            "utilizationPercent",
            number(percent(stats, "Device Utilization %")),
        ),
        (
            "rendererPercent",
            number(percent(stats, "Renderer Utilization %")),
        ),
        (
            "tilerPercent",
            number(percent(stats, "Tiler Utilization %")),
        ),
        (
            "allocatedBytes",
            number(bytes(stats, "Alloc system memory")),
        ),
        ("inUseBytes", number(bytes(stats, "In use system memory"))),
    ])
}

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
pub fn parse(output: &str) -> Result<Value, &'static str> {
    let (body, _) = output
        .split_once("\"PerformanceStatistics\" = {")
        .and_then(|(_, rest)| rest.split_once('}'))
        .ok_or("VALUEERROR")?;
    let model = output
        .match_indices("\"model\" = \"")
        .find_map(|(at, prefix)| {
            let (name, _) = output[at + prefix.len()..].split_once('"')?;
            (1..=64).contains(&name.chars().count()).then_some(name)
        });
    let cores = output
        .match_indices("\"gpu-core-count\" = ")
        .find_map(|(at, prefix)| digits(&output[at + prefix.len()..], 4))
        .filter(|n| (1..=1024).contains(n));
    Ok(gpu_fields(model, cores, &statistics(body)))
}

// gpu_probe.py: def working_set_ceiling(environ: Mapping[str, str] | None = None) -> tuple[int | None, str]
pub fn working_set_ceiling(
    environ: Option<&HashMap<String, String>>,
) -> (Option<i128>, &'static str) {
    let process_value;
    let raw = match environ {
        Some(mapping) => mapping.get(CEILING_ENV).map(String::as_str),
        None => {
            process_value = std::env::var_os(CEILING_ENV);
            process_value
                .as_ref()
                .map(|value| value.to_str().unwrap_or(""))
        }
    };
    let Some(raw) = raw else {
        return (None, "unknown: not passed in by the app shell");
    };
    if (1..=16).contains(&raw.len())
        && !raw.starts_with('0')
        && raw.bytes().all(|byte| byte.is_ascii_digit())
    {
        let value = raw.parse::<i128>().expect("at most 16 ASCII digits");
        if (CEILING_MIN..=CEILING_MAX).contains(&value) {
            return (Some(value), CEILING_SOURCE);
        }
    }
    (None, "unknown: the app shell passed an invalid value")
}

// gpu_probe.py: def mac_gpu(runner=subprocess.run, environ: Mapping[str, str] | None = None) -> tuple[dict[str, Any] | None, dict[str, Any]]
fn mac_gpu_result(
    outcome: &Outcome,
    (ceiling, ceiling_source): (Option<i128>, &str),
) -> (Option<Value>, Value) {
    let parsed = match outcome {
        Outcome::Exited {
            code: Some(0),
            stdout,
            ..
        } if stdout.chars().count() <= MAX_OUTPUT => parse(stdout).ok(),
        _ => None,
    };
    let live = parsed.is_some();
    let age = if live { Value::Float(0.0) } else { Value::Null };
    let detail = if live {
        let origin = if ceiling.is_some() {
            "from Metal (app shell)"
        } else {
            ceiling_source
        };
        format!("GPU utilisation and memory sampled from ioreg; unified-memory ceiling {origin}")
    } else if ceiling.is_some() {
        "GPU statistics from ioreg unavailable; unified-memory ceiling from Metal (app shell)"
            .to_string()
    } else {
        "GPU statistics unavailable".to_string()
    };
    let gpu = parsed
        .or_else(|| ceiling.map(|_| gpu_fields(None, None, &HashMap::new())))
        .map(|mut gpu| {
            gpu.set("ageSeconds", age.clone());
            gpu.set(
                "unifiedMemoryCeilingBytes",
                ceiling.map_or(Value::Null, Value::integer),
            );
            gpu.set("unifiedMemoryCeilingSource", Value::string(ceiling_source));
            gpu
        });
    let source = Value::object(vec![
        ("id", Value::string("mac-gpu")),
        ("label", Value::string("Mac GPU")),
        (
            "state",
            Value::string(if live { "live" } else { "unavailable" }),
        ),
        ("ageSeconds", age),
        ("detail", Value::string(detail)),
    ]);
    (gpu, source)
}

// gpu_probe.py: def mac_gpu(runner=subprocess.run, environ: Mapping[str, str] | None = None) -> tuple[dict[str, Any] | None, dict[str, Any]]
pub fn mac_gpu_with(
    runner: impl FnOnce(&[String], Duration) -> Outcome,
    environ: Option<&HashMap<String, String>>,
) -> (Option<Value>, Value) {
    let ceiling = working_set_ceiling(environ);
    let argv = [IOREG, "-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"].map(String::from);
    mac_gpu_result(&runner(&argv, Duration::from_millis(1500)), ceiling)
}

// gpu_probe.py: def mac_gpu(runner=subprocess.run, environ: Mapping[str, str] | None = None) -> tuple[dict[str, Any] | None, dict[str, Any]]
pub fn mac_gpu() -> (Option<Value>, Value) {
    mac_gpu_with(
        |argv, timeout| run_ioreg(argv, timeout, std::env::vars_os()),
        None,
    )
}

// gpu_probe.py: def mac_gpu(runner=subprocess.run, environ=None)
pub(crate) fn run_ioreg(
    argv: &[String],
    timeout: Duration,
    env: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Outcome {
    let argv = argv
        .iter()
        .map(std::ffi::OsString::from)
        .collect::<Vec<_>>();
    process::run_os(&argv, None, &env.collect::<Vec<_>>(), timeout)
}
