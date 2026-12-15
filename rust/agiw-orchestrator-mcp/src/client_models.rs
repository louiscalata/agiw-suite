use crate::json::{self, Parsed, Value};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

const MODEL_MAX: usize = 160;
const MIN_TIME: f64 = 946_684_800.0;
const MAX_TIME: f64 = 4_102_444_800.0;

// client_models.py: def _model(value: Any) -> str | None
pub fn model(value: &Value) -> Option<String> {
    let Value::String(text) = value else {
        return None;
    };
    if text.is_empty() || text.len() > MODEL_MAX {
        return None;
    }
    let mut chars = text.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        || !chars.all(|c| c.is_ascii_alphanumeric() || "._:/+-".contains(c))
    {
        return None;
    }
    Some(text.clone())
}

// client_models.py: def _timestamp(value: Any) -> float | None
pub fn timestamp(value: &Value) -> Option<f64> {
    let raw = match value {
        Value::Integer(text) => text.parse::<f64>().ok()?,
        Value::Float(number) => *number,
        Value::String(text) => return parse_iso_timestamp(text),
        _ => return None,
    };
    let result = if raw > 1e11 { raw / 1000.0 } else { raw };
    (result.is_finite() && (MIN_TIME..=MAX_TIME).contains(&result)).then_some(result)
}

// client_models.py: def _timestamp(value: Any) -> float | None
fn parse_iso_timestamp(text: &str) -> Option<f64> {
    let normalized = text.replace('Z', "+00:00");
    let split = normalized.find(['T', 't', ' ']).unwrap_or(normalized.len());
    let (date, clock) = normalized.split_at(split);
    let clock = clock.trim_start_matches(['T', 't', ' ']);
    let mut date_parts = date.split('-');
    let year = date_parts.next()?.parse::<i64>().ok()?;
    let month = date_parts.next()?.parse::<u32>().ok()?;
    let day = date_parts.next()?.parse::<u32>().ok()?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    let mut rest = clock;
    let mut offset = 0i64;
    if let Some(index) = clock.rfind(['+', '-']) {
        if index > 0 {
            let sign = if clock.as_bytes()[index] == b'+' {
                1
            } else {
                -1
            };
            let zone = &clock[index + 1..];
            let (hours, minutes) = zone.split_once(':').unwrap_or((zone, "0"));
            let hours = hours.parse::<i64>().ok()?;
            let minutes = minutes.parse::<i64>().ok()?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            offset = sign * (hours * 3600 + minutes * 60);
            rest = &clock[..index];
        }
    }
    let mut parts = rest.split(':');
    let hour = parts.next().unwrap_or("0").parse::<i64>().ok()?;
    let minute = parts.next().unwrap_or("0").parse::<i64>().ok()?;
    let second_text = parts.next().unwrap_or("0");
    if parts.next().is_some() || hour > 23 || minute > 59 {
        return None;
    }
    let second = second_text.parse::<f64>().ok()?;
    if !(0.0..60.0).contains(&second) {
        return None;
    }
    let local_or_utc =
        days as f64 * 86_400.0 + hour as f64 * 3600.0 + minute as f64 * 60.0 + second;
    // Naive datetime.timestamp() uses the host local timezone; this crate is Unix-only.
    let utc = if clock.contains(['+', '-']) {
        local_or_utc - offset as f64
    } else {
        let iso = text.replace('T', " ").replace('Z', "");
        let iso = iso.get(..19).unwrap_or(&iso);
        let output = std::process::Command::new("date")
            .args(["-j", "-f", "%Y-%m-%d %H:%M:%S", iso, "+%s"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8(output.stdout)
            .ok()?
            .trim()
            .parse::<f64>()
            .ok()?
            + (second.fract())
    };
    (utc.is_finite() && (MIN_TIME..=MAX_TIME).contains(&utc)).then_some(utc)
}

// Howard Hinnant, chrono-Compatible Low-Level Date Algorithms: days_from_civil(Int y, unsigned m, unsigned d)
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let adjusted = year - i64::from(month <= 2);
    let era = adjusted.div_euclid(400);
    let yoe = adjusted - era * 400;
    let mp = i64::from(month) + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era
        .checked_mul(146_097)?
        .checked_add(doe)?
        .checked_sub(719_468)?;
    (1..=31).contains(&day).then_some(days)
}

// client_models.py: def normalize_claude_subagent_hook(payload: dict[str, Any], observed_at: dt.datetime) -> dict[str, Any]
pub fn normalize_claude_subagent_hook(
    payload: &Value,
    observed_at: &str,
) -> Result<Value, &'static str> {
    let event = match payload.get("hook_event_name") {
        Some(Value::String(name)) if name == "SubagentStart" => "start",
        Some(Value::String(name)) if name == "SubagentStop" => "terminal",
        _ => return Err("VALUEERROR"),
    };
    let owner = valid_id(payload.get("session_id")).ok_or("VALUEERROR")?;
    let agent = valid_id(payload.get("agent_id")).ok_or("VALUEERROR")?;
    let agent_type = match payload.get("agent_type") {
        None => "",
        Some(Value::String(text)) if text.chars().count() <= 80 => text,
        _ => return Err("VALUEERROR"),
    };
    if !observed_at.ends_with('Z')
        && !observed_at
            .rfind(['+', '-'])
            .is_some_and(|index| index > 10)
    {
        return Err("VALUEERROR");
    }
    let when = timestamp(&Value::String(observed_at.to_string())).ok_or("VALUEERROR")?;
    let formatted = format_iso_utc(when);
    Ok(Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("client", Value::string("claude-code")),
        ("event", Value::string(event)),
        ("observedAt", Value::string(&formatted)),
        ("ownerSessionId", Value::string(owner)),
        ("agentId", Value::string(agent)),
        ("agentType", Value::string(agent_type)),
    ]))
}

// client_models.py: _SUBAGENT_ID.fullmatch(value)
fn valid_id(value: Option<&Value>) -> Option<&str> {
    let Some(Value::String(text)) = value else {
        return None;
    };
    let mut chars = text.chars();
    if text.len() > 160
        || !chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        || !chars.all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c))
    {
        return None;
    }
    Some(text)
}

// CPython 3.13, Lib/datetime.py: def datetime.isoformat(self, sep='T', timespec='auto')
fn format_iso_utc(seconds: f64) -> String {
    let whole = seconds.floor() as i64;
    let days = whole.div_euclid(86_400);
    let rem = whole.rem_euclid(86_400);
    let (year, month, day) = crate::civil_time::civil_from_days(days);
    let base = format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    );
    if seconds.fract() == 0.0 {
        format!("{base}Z")
    } else {
        format!(
            "{base}.{:.6}Z",
            (seconds.fract() * 1_000_000.0).round() as u32
        )
    }
}

// client_models.py: def _subagent_unknown(reason: str, *, age: float | None = None, complete: bool = False, owner: str | None = None) -> dict[str, Any]
pub fn subagent_unknown(
    reason: &str,
    age: Option<f64>,
    complete: bool,
    owner: Option<&str>,
) -> Value {
    Value::object(vec![
        ("state", Value::string("unknown")),
        ("active", Value::Null),
        ("observedOpenCount", Value::Null),
        ("ownerSessionId", owner.map_or(Value::Null, Value::string)),
        ("sampledAt", Value::Null),
        ("ageSeconds", age.map_or(Value::Null, Value::Float)),
        ("source", Value::string("claude-code-hooks-v1")),
        ("complete", Value::Bool(complete)),
        ("reason", Value::string(reason)),
    ])
}

// client_models.py: def _read_subagent_feed(path: Path) -> list[dict[str, Any]]
pub fn read_subagent_feed(path: &Path) -> Result<Vec<Value>, &'static str> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    const MAX: u64 = 128 * 1024;
    const NOFOLLOW: i32 = if cfg!(target_os = "macos") {
        0x100 | 0x4
    } else {
        0x20000 | 0x800
    };
    let before = fs::symlink_metadata(path).map_err(|_| "OSError")?;
    if !before.file_type().is_file()
        || before.nlink() != 1
        || before.len() > MAX
        || before.mode() & 0o077 != 0
        || before.uid() != unsafe_uid()
    {
        return Err("VALUEERROR");
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(NOFOLLOW)
        .open(path)
        .map_err(|_| "OSError")?;
    let opened = file.metadata().map_err(|_| "OSError")?;
    if (opened.dev(), opened.ino()) != (before.dev(), before.ino()) {
        return Err("VALUEERROR");
    }
    let mut raw = Vec::new();
    file.take(MAX + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "OSError")?;
    let after = fs::symlink_metadata(path).map_err(|_| "OSError")?;
    if raw.len() as u64 > MAX
        || (
            before.dev(),
            before.ino(),
            before.len(),
            before.mtime(),
            before.mtime_nsec(),
        ) != (
            after.dev(),
            after.ino(),
            after.len(),
            after.mtime(),
            after.mtime_nsec(),
        )
    {
        return Err("VALUEERROR");
    }
    let text = std::str::from_utf8(&raw).map_err(|_| "UNICODEERROR")?;
    let lines: Vec<_> = text.lines().collect();
    if lines.len() > 256 {
        return Err("VALUEERROR");
    }
    lines
        .into_iter()
        .map(|line| match json::loads(line, json::LOADS_UNIQUE) {
            Parsed::Value(value @ Value::Object(_)) => Ok(value),
            Parsed::Value(_) => Err("VALUEERROR"),
            Parsed::Invalid | Parsed::TooDeep => Err("VALUEERROR"),
        })
        .collect()
}

// CPython 3.13, Modules/posixmodule.c: geteuid()
fn unsafe_uid() -> u32 {
    std::env::var("UID")
        .ok()
        .and_then(|id| id.parse().ok())
        .or_else(|| {
            std::process::Command::new("id")
                .args(["-u"])
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok()?.trim().parse().ok())
        })
        .unwrap_or(u32::MAX)
}

// client_models.py: def collect_claude_subagents(now: float, *, feed_path: Path | None = None, owner_session_id: str | None = None, source_complete: bool = False) -> dict[str, Any]
pub fn collect_claude_subagents(
    now: f64,
    feed_path: Option<&Path>,
    owner: Option<&str>,
    complete: bool,
) -> Value {
    let (Some(path), Some(owner)) = (feed_path, owner) else {
        return subagent_unknown("unconfigured", None, false, None);
    };
    if !valid_id(Some(&Value::string(owner))).is_some() {
        return subagent_unknown("invalid-owner", None, false, None);
    }
    if !complete {
        return subagent_unknown("partial-source", None, false, Some(owner));
    }
    let records = match read_subagent_feed(path) {
        Ok(records) => records,
        Err(_) => return subagent_unknown("unavailable-or-invalid-feed", None, false, Some(owner)),
    };
    let mut relevant = Vec::new();
    for record in records {
        if !matches!(&record, Value::Object(fields) if fields.len() == 7)
            || !matches!(record.get("schemaVersion"),Some(Value::Integer(n)) if n == "1")
            || record.get("client") != Some(&Value::string("claude-code"))
            || !matches!(record.get("event"),Some(Value::String(s)) if s == "start" || s == "terminal")
            || valid_id(record.get("ownerSessionId")).is_none()
            || valid_id(record.get("agentId")).is_none()
            || !matches!(record.get("agentType"),Some(Value::String(s)) if s.chars().count() <= 80)
        {
            return subagent_unknown("malformed-event", None, false, Some(owner));
        }
        let Some(Value::String(at)) = record.get("observedAt") else {
            return subagent_unknown("malformed-event", None, false, Some(owner));
        };
        if !at.ends_with('Z') && !at.rfind(['+', '-']).is_some_and(|index| index > 10) {
            return subagent_unknown("malformed-event", None, false, Some(owner));
        }
        let Some(when) = timestamp(&Value::String(at.clone())) else {
            return subagent_unknown("malformed-event", None, false, Some(owner));
        };
        if record.get("ownerSessionId") == Some(&Value::string(owner)) {
            relevant.push((when, record));
        }
    }
    if relevant.is_empty() {
        return subagent_unknown("missing-events", None, true, Some(owner));
    }
    let latest = relevant
        .iter()
        .map(|(when, _)| *when)
        .fold(f64::NEG_INFINITY, f64::max);
    let age = round_python((now - latest).max(0.0));
    if now < latest {
        return subagent_unknown("clock-skew", Some(latest - now), true, Some(owner));
    }
    if age > 30.0 {
        return subagent_unknown("stale-source", Some(age), true, Some(owner));
    }
    relevant.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut agents: Vec<String> = Vec::new();
    for (_, record) in relevant {
        let Some(Value::String(id)) = record.get("agentId") else {
            unreachable!()
        };
        match record.get("event") {
            Some(Value::String(event)) if event == "start" => {
                if agents.contains(id) {
                    return subagent_unknown("inconsistent-events", Some(age), true, Some(owner));
                }
                agents.push(id.clone());
            }
            _ => {
                if !agents.contains(id) {
                    return subagent_unknown("inconsistent-events", Some(age), true, Some(owner));
                }
                agents.retain(|found| found != id);
            }
        }
    }
    Value::object(vec![
        (
            "state",
            Value::string(if agents.is_empty() {
                "known"
            } else {
                "unknown"
            }),
        ),
        (
            "active",
            if agents.is_empty() {
                Value::integer(0)
            } else {
                Value::Null
            },
        ),
        ("observedOpenCount", Value::integer(agents.len() as i128)),
        ("ownerSessionId", Value::string(owner)),
        ("sampledAt", Value::Float(now)),
        ("ageSeconds", Value::Float(age)),
        ("source", Value::string("claude-code-hooks-v1")),
        ("complete", Value::Bool(true)),
        (
            "reason",
            if agents.is_empty() {
                Value::Null
            } else {
                Value::string("unmatched-start-no-child-process-witness")
            },
        ),
    ])
}

// CPython 3.13, Objects/floatobject.c: double round(double x, int ndigits)
fn round_python(value: f64) -> f64 {
    if value >= 1e15 {
        return value;
    }
    let bits = value.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, power) = if exponent == 0 {
        (fraction, -1074)
    } else {
        ((1u64 << 52) | fraction, exponent - 1023 - 52)
    };
    let product = u128::from(mantissa) * 125;
    let shift = power + 3;
    let rounded = if shift >= 0 {
        product.checked_shl(shift as u32).unwrap_or(u128::MAX)
    } else {
        let right = (-shift) as u32;
        if right >= 128 {
            0
        } else {
            let q = product >> right;
            let rem = product - (q << right);
            let half = 1u128 << (right - 1);
            q + u128::from(rem > half || (rem == half && q % 2 == 1))
        }
    };
    rounded as f64 / 1000.0
}

// client_models.py: def _project(client: str, observations: list[tuple], now: float) -> tuple[dict, dict]
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Integer(text) => text.parse().ok(),
        Value::Float(number) => Some(*number),
        _ => None,
    }
}

// client_models.py: def _is_windows_reparse_point(path: Path) -> bool
pub fn is_windows_reparse_point(_path: &Path) -> bool {
    false
}

// client_models.py: def _roots() -> dict[str, Path]
pub fn roots(home: &Path) -> BTreeMap<String, PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    BTreeMap::from([
        ("codex".to_string(), home.join(".codex/sessions")),
        ("claude".to_string(), home.join(".claude/projects")),
        ("opencode".to_string(), data.join("opencode/opencode.db")),
        (
            "cursor".to_string(),
            if cfg!(target_os = "macos") {
                home.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb")
            } else {
                config.join("Cursor/User/globalStorage/state.vscdb")
            },
        ),
    ])
}

// client_models.py: def _safe(path: Path, root: Path, *, directory: bool = False) -> bool
pub fn safe(path: &Path, root: &Path, directory: bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    if !path.starts_with(root) {
        return false;
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut current = root.to_path_buf();
    let Ok(root_meta) = fs::symlink_metadata(&current) else {
        return false;
    };
    if root_meta.file_type().is_symlink()
        || root_meta.uid() != unsafe_uid()
        || root_meta.mode() & 0o022 != 0
    {
        return false;
    }
    for component in relative.components() {
        current.push(component.as_os_str());
        let Ok(meta) = fs::symlink_metadata(&current) else {
            return false;
        };
        if meta.file_type().is_symlink()
            || meta.uid() != unsafe_uid()
            || meta.mode() & 0o022 != 0
            || is_windows_reparse_point(&current)
        {
            return false;
        }
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if directory {
        meta.is_dir()
    } else {
        meta.is_file() && meta.nlink() == 1
    }
}

// client_models.py: def _recent_files(root: Path, *, codex: bool, deadline: float) -> list[Path]
pub fn recent_files(root: &Path, codex: bool, deadline: f64) -> Vec<PathBuf> {
    let started = Instant::now();
    if !safe(root, root, true) {
        return Vec::new();
    }
    let mut directories = Vec::new();
    if codex {
        for back in 0..4 {
            let format = format!("-v-{back}d");
            if let Ok(output) = std::process::Command::new("date")
                .args([format.as_str(), "+%Y/%m/%d"])
                .output()
            {
                if let Ok(day) = String::from_utf8(output.stdout) {
                    directories.push(root.join(day.trim()));
                }
            }
        }
    } else if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.take(128) {
            if started.elapsed().as_secs_f64() >= deadline {
                break;
            }
            if let Ok(entry) = entry {
                if safe(&entry.path(), root, true) {
                    directories.push(entry.path());
                }
            }
        }
    } else {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    for directory in directories {
        if started.elapsed().as_secs_f64() >= deadline || !safe(&directory, root, true) {
            break;
        }
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.take(256) {
            if started.elapsed().as_secs_f64() >= deadline {
                break;
            }
            if let Ok(entry) = entry {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "jsonl") && safe(&path, root, false) {
                    if let Ok(meta) = fs::symlink_metadata(&path) {
                        if let Ok(modified) = meta.modified() {
                            let stamp = modified
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_or(0.0, |d| d.as_secs_f64());
                            candidates.push((stamp, path));
                        }
                    }
                }
            }
        }
    }
    candidates.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    candidates
        .into_iter()
        .take(4)
        .map(|(_, path)| path)
        .collect()
}

// client_models.py: def _tail_records(path: Path, root: Path, limit: int = _MAX_TAIL) -> list[dict[str, Any]]
pub fn tail_records(path: &Path, root: &Path, limit: usize) -> Vec<Value> {
    use std::io::Seek;
    if !safe(path, root, false) {
        return Vec::new();
    }
    let Ok(mut file) = OpenOptions::new().read(true).open(path) else {
        return Vec::new();
    };
    let Ok(size) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    if file
        .seek(std::io::SeekFrom::Start(size.saturating_sub(limit as u64)))
        .is_err()
    {
        return Vec::new();
    }
    let mut raw = Vec::new();
    if file.take(limit as u64).read_to_end(&mut raw).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&raw);
    let mut lines: Vec<_> = text.split('\n').collect();
    if size > limit as u64 && !lines.is_empty() {
        lines.remove(0);
    }
    lines
        .into_iter()
        .filter(|line| !line.is_empty() && line.len() <= 256 * 1024)
        .filter_map(|line| match json::loads(line, json::LOADS) {
            Parsed::Value(value @ Value::Object(_)) => Some(value),
            _ => None,
        })
        .collect()
}

// client_models.py: def _codex_turn_contexts(records: list[dict[str, Any]]) -> list[tuple[str, float, str]]
pub fn codex_turn_contexts(records: &[Value]) -> Vec<(String, f64, String)> {
    records
        .iter()
        .filter_map(|record| {
            if record.get("type") != Some(&Value::string("turn_context")) {
                return None;
            }
            let payload = record.get("payload")?;
            let found = model(payload.get("model")?)?;
            let when = timestamp(record.get("timestamp")?)?;
            Some((found, when, "codex-turn-context".to_string()))
        })
        .collect()
}

// client_models.py: def _file_observations(root: Path, client: str, deadline: float) -> list[tuple[str, float, str]]
pub fn file_observations(root: &Path, client: &str, deadline: f64) -> Vec<(String, f64, String)> {
    let mut found = Vec::new();
    for path in recent_files(root, client == "codex", deadline) {
        let records = tail_records(&path, root, 512 * 1024);
        if client == "codex" {
            if !records
                .iter()
                .any(|r| r.get("type") == Some(&Value::string("turn_context")))
            {
                found.extend(codex_turn_contexts(&tail_records(
                    &path,
                    root,
                    8 * 1024 * 1024,
                )));
                continue;
            }
            found.extend(codex_turn_contexts(&records));
        } else {
            for record in records {
                if record.get("type") != Some(&Value::string("assistant")) {
                    continue;
                }
                let Some(message) = record.get("message") else {
                    continue;
                };
                let Some(found_model) = message.get("model").and_then(model) else {
                    continue;
                };
                let Some(when) = record.get("timestamp").and_then(timestamp) else {
                    continue;
                };
                found.push((found_model, when, "claude-assistant-record".to_string()));
            }
        }
    }
    found
}

// client_models.py: def _project(client: str, observations: list[tuple], now: float) -> tuple[dict, dict]
pub fn project(client: &str, observations: &[Vec<Value>], now: f64) -> (Value, Value) {
    let label = match client {
        "codex" => "Codex",
        "claude" => "Claude",
        "opencode" => "OpenCode",
        "cursor" => "Cursor",
        "grok" => "Grok",
        _ => panic!("unknown client label"),
    };
    let mut items: Vec<_> = observations
        .iter()
        .filter_map(|item| {
            let (Some(Value::String(_)), Some(when), Some(Value::String(_))) =
                (item.first(), item.get(1).and_then(number), item.get(2))
            else {
                panic!("invalid project observation")
            };
            assert!(item.len() == 3 || item.len() == 4, "observation arity");
            let state = if item.len() == 3 {
                "observed"
            } else {
                match &item[3] {
                    Value::String(s) => s.as_str(),
                    _ => panic!("observation state"),
                }
            };
            (when <= now).then_some((item, when, state))
        })
        .collect();
    let observed_exists = items.iter().any(|item| item.2 == "observed");
    if observed_exists {
        items.retain(|item| item.2 == "observed");
    }
    items.sort_by(|left, right| {
        right
            .1
            .partial_cmp(&left.1)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut seen = Vec::new();
    let mut models = Vec::new();
    for (fields, when, _) in items {
        let Value::String(model) = &fields[0] else {
            unreachable!()
        };
        let Value::String(source_name) = &fields[2] else {
            unreachable!()
        };
        if seen.contains(model) {
            continue;
        }
        seen.push(model.clone());
        let diff = now - when;
        let age = if diff <= 0.0 {
            Value::integer(0)
        } else {
            Value::Float(round_python(diff))
        };
        models.push(Value::object(vec![
            ("id", Value::string(model)),
            (
                "modelState",
                Value::string(if observed_exists {
                    "observed"
                } else {
                    "configured"
                }),
            ),
            ("observedAt", Value::Float(when)),
            ("ageSeconds", age),
            ("activity", Value::string("unknown")),
            ("source", Value::string(source_name)),
        ]));
        if models.len() == 3 {
            break;
        }
    }
    let top = models.first();
    let state = top
        .and_then(|row| row.get("modelState"))
        .unwrap_or(&Value::Null);
    let is_observed = matches!(state, Value::String(text) if text == "observed");
    let is_configured = matches!(state, Value::String(text) if text == "configured");
    let detail = if is_observed {
        "Recorded model identity; current activity unknown"
    } else if is_configured {
        "Saved session choice; current activity unknown"
    } else {
        "No bounded model metadata available"
    };
    let top_value = |key: &str| {
        top.and_then(|row| row.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let row = Value::object(vec![
        ("id", Value::string(client)),
        ("label", Value::string(label)),
        ("model", top_value("id")),
        (
            "modelState",
            if is_observed {
                Value::string("observed")
            } else if is_configured {
                Value::string("configured")
            } else {
                Value::string("unknown")
            },
        ),
        ("observedAt", top_value("observedAt")),
        ("ageSeconds", top_value("ageSeconds")),
        ("activity", Value::string("unknown")),
        ("source", top_value("source")),
        ("detail", Value::string(detail)),
        ("models", Value::Array(models.clone())),
    ]);
    let source = Value::object(vec![
        ("id", Value::string(&format!("{client}-metadata"))),
        ("label", Value::string(&format!("{label} metadata"))),
        (
            "state",
            Value::string(if top.is_some() {
                "recorded"
            } else {
                "unavailable"
            }),
        ),
        ("ageSeconds", top_value("ageSeconds")),
        ("detail", Value::string(detail)),
    ]);
    (row, source)
}
