use crate::civil_time::from_unix_seconds;
use crate::client_models::fromisoformat;
use crate::eci_fast_check::values::{get, num, s};
use crate::inference_stats::type_name;
use crate::json::{self, Parsed, PyStr, Value};
use crate::mem_guard_common::{filename, number, os_error, py_str, py_unicode};
use crate::python_str::{float_from_str, fsdecode, fsencode, fsencode_with_message};
use crate::suite_lanes_local::{empty_metrics, empty_rate, redact};
use crate::{free_pool_lane, json_bytes, posix_path};
use std::cell::RefCell;
use std::cmp::Reverse;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use Value::{Array, Bool, Float, Null, Object, String as Text};

const TAIL: u64 = 256 * 1024;
const SECOND: i64 = 1_000_000;
const DAY: i64 = 86400 * SECOND;
const CODEX_SCAN: usize = 500;
const CLAUDE_SCAN: usize = 1000;
const NISI_SCAN: usize = 100;

thread_local! {
    static COLLECT_CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

// suite_monitor.py: def run_collector(index, collector)
pub fn install_collect_cancel(flag: Arc<AtomicBool>) {
    COLLECT_CANCEL.with(|slot| *slot.borrow_mut() = Some(flag));
}

// suite_monitor.py: def run_collector(index, collector)
pub fn clear_collect_cancel() {
    COLLECT_CANCEL.with(|slot| *slot.borrow_mut() = None);
}

// suite_monitor.py: def collect_suite(now=None, config=None)
pub fn collect_cancelled() -> bool {
    COLLECT_CANCEL.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    })
}
type Collection = (Vec<Value>, Vec<Value>, Vec<Value>);
type Failure = (&'static str, String);

// suite_lanes_frontier.py: def _home(config)
pub fn home(config: &Value) -> PyStr {
    get(config, "home")
        .as_pystr()
        .filter(|name| !name.is_empty())
        .map_or_else(
            || fsdecode(std::env::home_dir().expect("home directory").as_os_str()),
            posix_path::pure_text,
        )
}

// suite_lanes_frontier.py: def _home(config)
fn path_type(value: &Value) -> Failure {
    let kind = type_name(value);
    ("TypeError",format!("argument should be a str or an os.PathLike object where __fspath__ returns a str, not '{kind}'"))
}

// suite_lanes_frontier.py: def _path(config, key, default)
fn check_path(config: &Value, key: &str) -> Result<(), Failure> {
    let supplied = key.split('.').fold(config, get);
    if let Text(name) = supplied {
        if name.codepoints().any(|code| code == 0) && matches!(key, "codex_dir" | "claude_projects")
        {
            return Err((
                "ValueError",
                "scandir: embedded null character in path".to_owned(),
            ));
        }
        if name.starts_with("/") || name.starts_with("~") {
            return Ok(());
        }
    }
    let base = get(config, "home");
    if base.truthy() && !matches!(base, Text(_)) {
        return Err(path_type(base));
    }
    Ok(())
}

// suite_lanes_frontier.py: def _path(config, key, default)
pub fn path(config: &Value, key: &str, default: &str) -> PyStr {
    let supplied = key.split('.').fold(config, get);
    let mut value = supplied
        .as_pystr()
        .map_or_else(|| posix_path::pure(default).into(), posix_path::pure_text);
    if value.starts_with("~") {
        let first = value.split('/').next().expect("path component");
        if let Some(head) = first.as_str() {
            let expanded = posix_path::try_expanduser_with(head, None, |user| match user {
                None => std::env::home_dir().map(PathBuf::into_os_string),
                Some(_) => agiw_posix_sys::passwd_home(user),
            })
            .unwrap_or_else(|_| first.clone());
            value = posix_path::pure_text(&(expanded + &value.slice(first.len(), value.len())));
        }
    }
    if value.starts_with("/") {
        return value;
    }
    let mut base = home(config);
    if !base.ends_with("/") {
        base.push('/');
    }
    posix_path::pure_text(&(base + &value))
}

// suite_lanes_frontier.py: def _path(config, key, default)
fn existing(name: &PyStr) -> Option<PathBuf> {
    fsencode(name)
        .ok()
        .map(PathBuf::from)
        .filter(|path| path.exists())
}

// suite_lanes_frontier.py: def _safe(value, limit=160)
pub fn safe(value: &Value, limit: usize) -> Value {
    let Text(raw) = value else {
        return Null;
    };
    let mut out = PyStr::new();
    let mut run = false;
    for code in json::text::codepoints(&redact(raw, true)) {
        if matches!(code, 9 | 10 | 13) {
            if !run {
                out.push(' ');
            }
            run = true;
        } else {
            out.push_codepoint(code);
            run = false;
        }
    }
    let text = json::text::take(&out.strip(), limit);
    if text.is_empty() {
        Null
    } else {
        Text(text)
    }
}

// suite_lanes_frontier.py: def _safe(value, limit=160)
fn label(value: &Value, fallback: &str) -> Value {
    match safe(value, 160) {
        Null => s(fallback),
        text => text,
    }
}

// suite_lanes_frontier.py: def _iso(value)
fn utc_micros(micros: i128) -> Result<i64, Failure> {
    if (-62135596800000000..253402300800000000).contains(&micros) {
        Ok(micros as i64)
    } else {
        Err(("OverflowError", "date value out of range".into()))
    }
}

// suite_lanes_frontier.py: def _iso(value)
fn checked_iso(value: &Value) -> Result<Option<i64>, Failure> {
    if let Text(text) = value {
        return text
            .isoformat_text()
            .and_then(|raw| fromisoformat(&raw.replace('Z', "+00:00")))
            .map(|(local, offset)| utc_micros(i128::from(local - offset.unwrap_or(0))))
            .transpose();
    }
    let Some(seconds) =
        number(Some(value)).filter(|n| (-62135596801.0..253402300800.0).contains(n))
    else {
        return Ok(None);
    };
    let micros =
        seconds as i64 * SECOND + (seconds.fract() * SECOND as f64).round_ties_even() as i64;
    Ok(utc_micros(micros.into()).ok())
}

// suite_lanes_frontier.py: def _iso(value)
fn row_time(row: &Value, fields: &[&str]) -> Result<Option<i64>, Failure> {
    let mut value = &Null;
    for field in fields {
        value = get(row, field);
        if value.truthy() {
            break;
        }
    }
    checked_iso(value)
}

// suite_lanes_frontier.py: def _iso(value)
pub fn iso(value: &Value) -> Option<i64> {
    checked_iso(value).ok().flatten()
}

// suite_lanes_frontier.py: def _stamp(value)
pub fn stamp(value: Option<i64>) -> Value {
    let Some(value) = value else {
        return Null;
    };
    let mut output = from_unix_seconds(value.div_euclid(SECOND)).iso();
    let fraction = value.rem_euclid(SECOND);
    if fraction != 0 {
        output.insert_str(output.len() - 1, &format!(".{fraction:06}"));
    }
    Value::string(output)
}

// suite_lanes_frontier.py: def _lane(lane_id, kind, tier, label, state="unknown", reason=None, observed=None, metrics=None, rate=None, usage=None, recent=None, machine="hosted")
pub fn lane(
    id: &str,
    kind: &str,
    tier: usize,
    label: &str,
    state: &str,
    reason: Option<&PyStr>,
) -> Value {
    Value::object(vec![
        ("id", s(id)),
        ("kind", s(kind)),
        ("tier", num(tier)),
        ("label", s(label)),
        ("machine", s("hosted")),
        ("model", Null),
        ("state", s(state)),
        (
            "reason",
            reason.map_or(Null, |text| safe(&Text(text.clone()), 160)),
        ),
        ("observed_at", Null),
        ("age_s", Null),
        ("metrics", empty_metrics()),
        ("rate_limit", empty_rate()),
        ("usage", Null),
        ("recent", Array(vec![])),
    ])
}

// suite_lanes_frontier.py: def _files(path, pattern="*")
fn modified(metadata: &fs::Metadata) -> f64 {
    metadata.mtime() as f64 + metadata.mtime_nsec() as f64 * 1e-9
}

// suite_lanes_frontier.py: def _files(path, pattern="*")
pub fn files(path: &Path, pattern: &str) -> Vec<PathBuf> {
    files_with_pending(path, pattern, None, false, |_, _| {})
}

// Keep the newest `keep` matches so a scan cap does not store every path.
fn files_newest(path: &Path, pattern: &str, keep: usize, files_only: bool) -> Vec<PathBuf> {
    files_with_pending(path, pattern, Some(keep), files_only, |_, _| {})
}

struct Hit {
    mtime: f64,
    order: usize,
    path: PathBuf,
}

fn newer_hit(a: &Hit, b: &Hit) -> std::cmp::Ordering {
    b.mtime.total_cmp(&a.mtime).then(a.order.cmp(&b.order))
}

fn trim_hits(entries: &mut Vec<Hit>, keep: usize) {
    if entries.len() > keep {
        entries.sort_by(newer_hit);
        entries.truncate(keep);
    }
}

// suite_lanes_frontier.py: def _files(path, pattern="*")
fn files_with_pending(
    path: &Path,
    pattern: &str,
    keep: Option<usize>,
    files_only: bool,
    mut observe: impl FnMut(usize, usize),
) -> Vec<PathBuf> {
    let mut pending = vec![path.to_owned()];
    let mut first_new = 0;
    let mut entries = Vec::new();
    let mut order = 0;
    let recursive = pattern.starts_with("**/");
    let suffix = pattern
        .strip_prefix("**/")
        .unwrap_or(pattern)
        .trim_start_matches('*');
    while !pending.is_empty() {
        if collect_cancelled() {
            return vec![];
        }
        observe(pending.len(), entries.len());
        // CPython 3.13 matches newly discovered siblings in scandir order.
        // Older stack entries have already been matched.
        for directory in &pending[first_new..] {
            let Ok(children) = fs::read_dir(directory) else {
                continue;
            };
            for child in children.flatten() {
                if child
                    .file_name()
                    .as_encoded_bytes()
                    .ends_with(suffix.as_bytes())
                {
                    let Ok(metadata) = child.path().metadata() else {
                        return vec![];
                    };
                    if files_only && !metadata.is_file() {
                        continue;
                    }
                    entries.push(Hit {
                        mtime: modified(&metadata),
                        order,
                        path: child.path(),
                    });
                    order += 1;
                    if let Some(limit) = keep {
                        if entries.len() > limit.saturating_mul(2) {
                            trim_hits(&mut entries, limit);
                        }
                    }
                }
            }
        }
        if !recursive {
            break;
        }
        // Discover children only when descending into the last sibling.
        let directory = pending.pop().expect("nonempty stack");
        first_new = pending.len();
        let Ok(children) = fs::read_dir(directory) else {
            continue;
        };
        for child in children.flatten() {
            if child.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(child.path());
            }
        }
    }
    if let Some(limit) = keep {
        trim_hits(&mut entries, limit);
    }
    entries.sort_by(newer_hit);
    entries.into_iter().map(|hit| hit.path).collect()
}

#[test]
// suite_lanes_frontier.py: def _files(path, pattern="*")
fn glob_pending_paths_are_linear_in_sibling_count() {
    const N: usize = 8;
    let root = crate::urandom::mkdtemp("agiw-glob-").unwrap();
    for i in 0..N {
        for j in 0..N {
            fs::create_dir_all(root.join(i.to_string()).join(j.to_string())).unwrap();
        }
    }
    let mut peak = 0;
    let mut pops = 0;
    let matches = files_with_pending(&root, "**/*.jsonl", None, false, |pending, _| {
        peak = peak.max(pending);
        pops += 1;
    });
    fs::remove_dir_all(root).unwrap();
    assert!(matches.is_empty());
    // CPython 3.13.18 select_recursive_step: 73 pops, at most 7 siblings + 8 children.
    assert_eq!(pops, 1 + N + N * N);
    assert_eq!(peak, 2 * N - 1);
}

#[test]
// suite_lanes_frontier.py: def _codex(config, now, errors)
fn newest_scan_keeps_the_cap_and_matches_a_full_sort() {
    let root = crate::urandom::mkdtemp("agiw-cap-").unwrap();
    fs::create_dir(root.join("later")).unwrap();
    for i in 0..40 {
        let path = if i < 36 {
            root.join(format!("{i}.jsonl"))
        } else {
            root.join("later").join(format!("{i}.jsonl"))
        };
        fs::write(&path, b"{}\n").unwrap();
        // Several files share a timestamp so the cap has to keep the full-sort tie order.
        let stamp =
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + (i / 3) as u64);
        fs::File::open(&path).unwrap().set_modified(stamp).unwrap();
    }
    let mut peak_kept = 0;
    let bounded = files_with_pending(&root, "**/*.jsonl", Some(6), false, |_, kept| {
        peak_kept = peak_kept.max(kept);
    });
    let full = files(&root, "**/*.jsonl");
    fs::remove_dir_all(root).unwrap();
    assert_eq!(bounded, full[..6]);
    assert!(peak_kept <= 12, "{peak_kept}");
}

// suite_lanes_frontier.py: def _read_tail(path)
pub fn read_tail(path: &Path) -> io::Result<Vec<u8>> {
    read_tail_bytes(path, false)
}

fn read_tail_bytes(path: &Path, align: bool) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let size = file.seek(SeekFrom::End(0))?;
    let offset = size.saturating_sub(TAIL);
    let look_behind = align && offset != 0;
    file.seek(SeekFrom::Start(offset - u64::from(look_behind)))?;
    let mut previous = [0];
    if look_behind {
        file.read_exact(&mut previous)?;
    }
    let mut result = Vec::new();
    file.take(TAIL).read_to_end(&mut result)?;
    if look_behind {
        // Drop the fragment only if the bounded read began mid-record.
        let start = match previous[0] {
            b'\n' => 0,
            b'\r' => usize::from(result.starts_with(b"\n")),
            _ => result
                .iter()
                .position(|&byte| matches!(byte, b'\r' | b'\n'))
                .map_or(result.len(), |end| {
                    end + if result[end..].starts_with(b"\r\n") {
                        2
                    } else {
                        1
                    }
                }),
        };
        result.drain(..start);
    }
    Ok(result)
}

// suite_lanes_frontier.py: def _tail_covers(path, times, cutoff)
fn modified_before(meta: &fs::Metadata, cutoff: i64) -> bool {
    modified(meta) < cutoff as f64 / SECOND as f64
}

// suite_lanes_frontier.py: def _tail_covers(path, times, cutoff)
fn tail_covers(path: &Path, times: &[i64], cutoff: i64) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if meta.len() == 0 || (modified_before(&meta, cutoff) && times.iter().all(|&t| t < cutoff)) {
        return true;
    }
    let Some(&first) = times.first() else {
        return false;
    };
    // A truncated tail must begin before the cutoff and never cross back over it.
    meta.len() <= TAIL
        || (first < cutoff
            && times
                .windows(2)
                .all(|pair| pair[0] < cutoff || pair[1] >= cutoff))
}

// suite_lanes_frontier.py: def _parsed(lines)
fn parse_row(line: &[u8], frames: usize) -> Result<Option<Value>, Failure> {
    let Ok(text) = json_bytes::decode_unicode(line) else {
        return Ok(None);
    };
    let decoded = match text.as_str() {
        Some(raw) => json::decode_with_hooks(raw, json::LOADS, frames),
        None => {
            // The frame-aware scanner takes &str. Check the same nesting with
            // raw surrogates masked, then decode the original code points.
            let syntax: String = text
                .codepoints()
                .map(|c| char::from_u32(c).unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect();
            json::decode_with_hooks(&syntax, json::LOADS, frames)
                .and_then(|_| json::decode_with_message(&text, json::LOADS, true))
        }
    };
    match decoded {
        Ok(row @ Object(_)) => Ok(Some(row)),
        Err(("RECURSIONERROR", message)) => Err(("RecursionError", message)),
        _ => Ok(None),
    }
}

// suite_lanes_frontier.py: def _parsed(lines)
fn ledger_lines(bytes: &[u8]) -> impl DoubleEndedIterator<Item = &[u8]> {
    bytes.split(|&b| matches!(b, b'\r' | b'\n'))
}

fn parsed(bytes: &[u8]) -> impl DoubleEndedIterator<Item = Result<Value, Failure>> + '_ {
    // CPython 3.13 has two fewer recursion slots inside _parsed than in _ledger_rows.
    ledger_lines(bytes)
        .filter(|line| !line.is_empty())
        .filter_map(|line| parse_row(line, 2).transpose())
}

// suite_lanes_frontier.py: def _records(path)
pub fn records(path: &Path) -> Result<Vec<Value>, Failure> {
    parsed(&read_tail(path).unwrap_or_default()).collect()
}

// suite_lanes_frontier.py: def _ledger_rows(path, errors=None)
pub fn ledger_rows(
    path: &Path,
    mut errors: Option<&mut Vec<Value>>,
) -> Result<(Vec<Value>, bool), Failure> {
    let Ok(bytes) = read_tail_bytes(path, true) else {
        return Ok((vec![], false));
    };
    let mut rest = bytes.as_slice();
    let mut result = Vec::new();
    let mut complete = true;
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|&b| matches!(b, b'\r' | b'\n'))
            .unwrap_or(rest.len());
        let (line, tail) = rest.split_at(end);
        rest = tail
            .strip_prefix(b"\r\n")
            .or_else(|| tail.get(1..))
            .unwrap_or_default();
        if let Some(row) = parse_row(line, 0)? {
            if iso(get(&row, "at")).is_some() {
                result.push(row);
                continue;
            }
        }
        complete = false;
        if let Some(list) = errors.as_deref_mut() {
            list.push(Value::object(vec![
                ("lane", s("ledger")),
                ("error", s("ValueError: invalid ledger row")),
            ]));
        }
    }
    Ok((result, complete))
}

// suite_lanes_frontier.py: def _event_type(obj)
fn first<'a>(obj: &'a Value, fields: &[&str]) -> &'a Value {
    fields
        .iter()
        .map(|name| get(obj, name))
        .find(|v| v.truthy())
        .unwrap_or(const { &Null })
}

// suite_lanes_frontier.py: def _event_type(obj)
pub fn event_type(obj: &Value) -> PyStr {
    let name = first(obj, &["type", "event", "kind"]);
    if name == &Null {
        PyStr::new()
    } else {
        py_unicode(Some(name)).to_lowercase()
    }
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn recent(at: Value, task: Value, outcome: Value, duration: Value) -> Value {
    Value::object(vec![
        ("at", at),
        ("task", task),
        ("outcome", outcome),
        ("duration_s", duration),
    ])
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn route(at: Value, task: Value, lane: Value, tier: usize, outcome: Value) -> Value {
    Value::object(vec![
        ("at", at),
        ("task", task),
        ("lane", lane),
        ("tier", num(tier)),
        ("outcome", outcome),
        ("escalated_from", Null),
    ])
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn sort_recent(rows: &mut Vec<Value>, size: usize) {
    rows.sort_by_cached_key(|row| Reverse(py_str(row.get("at"))));
    rows.truncate(size);
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn is_429(value: &Value) -> bool {
    number(Some(value)) == Some(429.)
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn numeric(value: &Value) -> Option<f64> {
    match value {
        Bool(flag) => Some(u8::from(*flag) as f64),
        _ => number(Some(value)),
    }
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn error(lane: &str, class: &str, message: &str) -> Value {
    let class = if class == "UNICODEENCODEERROR" {
        "UnicodeEncodeError"
    } else {
        class
    };
    let message = std::env::home_dir()
        .as_deref()
        .and_then(Path::to_str)
        .map_or_else(|| message.to_string(), |p| message.replace(p, "~"));
    Value::object(vec![
        ("lane", s(lane)),
        (
            "error",
            label(&Value::string(format!("{class}: {message}")), class),
        ),
    ])
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn reset_at(at: i64, seconds: i64) -> Result<i64, Failure> {
    let days = seconds / 86_400;
    if days > i64::from(i32::MAX) {
        return Err((
            "OverflowError",
            "Python int too large to convert to C int".into(),
        ));
    }
    if days > 999_999_999 {
        return Err((
            "OverflowError",
            format!("days={days}; must have magnitude <= 999999999"),
        ));
    }
    utc_micros(i128::from(at) + i128::from(seconds) * i128::from(SECOND))
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn usage_rate(latest: Option<(i64, Value)>, usage: &mut Value, now: i64) -> Result<Value, Failure> {
    let mut used = Null;
    let mut limited = Null;
    let mut retry = Null;
    let mut reset = None;
    let mut source = Null;
    if let Some((at, rl)) = latest {
        source = s("Codex session metadata");
        let primary = if matches!(get(&rl, "primary"), Object(_)) {
            get(&rl, "primary")
        } else {
            &rl
        };
        let secondary = get(&rl, "secondary");
        let mut next_reset: Option<(i64, Option<i64>)> = None;
        let mut blocking_reset: Option<(i64, Option<i64>)> = None;
        let mut reset_unknown = false;
        let mut absolute_reset = false;
        for (key, item) in [
            ("primary_used_percent", primary),
            ("secondary_used_percent", secondary),
        ] {
            let percent = get(item, "used_percent");
            if let Some(n) = numeric(percent) {
                usage.set(key, percent.clone());
                if numeric(&used).is_none_or(|last| n > last) {
                    used = percent.clone();
                }
            }
            let exhausted = numeric(percent).is_some_and(|n| n >= 100.);
            let window_reset = if let Some(t) = checked_iso(get(item, "resets_at"))? {
                absolute_reset = true;
                Some((t, None))
            } else if let Some(mut n) = numeric(get(item, "resets_in_seconds")) {
                let delay = get(item, "resets_in_seconds");
                if matches!(delay, Value::Integer(_)) {
                    n = n.clamp(f64::MIN, f64::MAX);
                }
                let delay = n.max(0.) as i64;
                if n.is_finite() {
                    reset_at(at, delay).ok().map(|t| (t, Some(delay)))
                } else {
                    None
                }
            } else {
                None
            };
            let Some(window_reset @ (t, _)) = window_reset else {
                reset_unknown |= exhausted;
                continue;
            };
            if next_reset.is_none_or(|old| t < old.0) {
                next_reset = Some(window_reset);
            }
            if exhausted && t > now && blocking_reset.is_none_or(|old| t > old.0) {
                blocking_reset = Some(window_reset);
            }
        }
        if let Some((t, delay)) = blocking_reset.or(next_reset).filter(|_| !reset_unknown) {
            reset = Some(t);
            // Keep the reported delay for relative-only snapshots.
            let remaining = ((t - now) / SECOND).max(0);
            let seconds = if absolute_reset {
                remaining
            } else {
                delay.unwrap_or(remaining)
            };
            retry = Value::integer(i128::from(seconds));
        }
        if numeric(&used).is_some() {
            limited = Bool(reset_unknown || blocking_reset.is_some());
            usage.set("used_percent", used.clone());
        }
    }
    Ok(Value::object(vec![
        ("limited", limited),
        ("retry_after_s", retry),
        ("resets_at", stamp(reset)),
        ("used_percent", used),
        ("source", source),
    ]))
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
pub fn codex(
    config: &Value,
    now: i64,
    errors: &mut Vec<Value>,
) -> Result<(Value, Vec<Value>), Failure> {
    let root = PathBuf::from(fsencode_with_message(&path(config, "codex_dir", ".codex"))?);
    let show = get(config, "codex_show_project_names") == &Bool(true);
    let mut sources = files_newest(&root.join("sessions"), "**/*.jsonl", CODEX_SCAN + 1, false);
    if sources.is_empty() {
        sources = files_newest(&root.join("logs"), "**/*", CODEX_SCAN + 1, true);
    }
    codex_from_files(&sources, show, now, errors)
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
pub fn codex_from_files(
    sources: &[PathBuf],
    show: bool,
    now: i64,
    errors: &mut Vec<Value>,
) -> Result<(Value, Vec<Value>), Failure> {
    let mut runs = 0;
    let mut session_seen = false;
    let mut latest: Option<(i64, Value)> = None;
    let mut routes = Vec::new();
    let mut activity = Vec::new();
    let cutoff = now - DAY;
    // Discovery sorts newest first. Check the first file outside the scan.
    let mut counts_complete = !sources.is_empty()
        && sources.get(500).is_none_or(|path| {
            path.metadata()
                .is_ok_and(|meta| modified_before(&meta, cutoff))
        });
    'files: for source in sources.iter().take(500) {
        if collect_cancelled() {
            counts_complete = false;
            break;
        }
        let mut times = Vec::new();
        let mut session_start = None;
        let mut task_starts = 0;
        let mut outcome = "unknown";
        let mut outcome_at = None;
        let mut cwd = Null;
        // Python parses the entire tail before updating any rate evidence.
        let bytes = read_tail(source).unwrap_or_default();
        let rows = ledger_lines(&bytes).enumerate().filter_map(|(i, line)| {
            if line.trim_ascii().is_empty() {
                return None;
            }
            let row = parse_row(line, 2);
            // A bounded read can start mid-record.
            if matches!(row, Ok(None))
                && !(i == 0 && source.metadata().is_ok_and(|m| m.len() > TAIL))
            {
                counts_complete = false;
            }
            row.transpose()
        });
        let records = match rows.collect::<Result<Vec<_>, _>>() {
            Ok(records) => records,
            Err((class, message)) => {
                counts_complete = false;
                errors.push(error("codex-cli", class, &message));
                continue;
            }
        };
        for obj in records {
            let timestamp = match row_time(&obj, &["timestamp", "time", "created_at"]) {
                Ok(timestamp) => timestamp,
                Err((class, message)) => {
                    counts_complete = false;
                    errors.push(error("codex-cli", class, &message));
                    continue 'files;
                }
            };
            let kind = event_type(&obj);
            let payload = get(&obj, "payload");
            if show && !cwd.truthy() {
                cwd = [
                    get(&obj, "cwd"),
                    get(payload, "cwd"),
                    get(&obj, "working_directory"),
                ]
                .into_iter()
                .find(|v| v.truthy())
                .unwrap_or(&Null)
                .clone();
            }
            let event = py_unicode(payload.get("type")).to_lowercase();
            let task_start = kind == "event_msg" && event == "task_started";
            let Some(t) = timestamp else {
                if kind == "session_meta" || task_start {
                    counts_complete = false;
                }
                continue;
            };
            times.push(t);
            if kind == "session_meta" {
                session_start.get_or_insert(t);
            }
            if task_start && t >= cutoff {
                task_starts += 1;
            }
            let mut rl = obj
                .get("rate_limits")
                .filter(|v| v.truthy())
                .unwrap_or_else(|| get(payload, "rate_limits"));
            if let Some(info) = get(payload, "info").get("rate_limits") {
                if matches!(rl, Object(_)) || matches!(info, Object(_)) {
                    rl = info;
                }
            }
            if matches!(rl, Object(_)) && latest.as_ref().is_none_or(|(old, _)| t > *old) {
                latest = Some((t, rl.clone()));
            }
            let status = rate_limited(&obj) || rate_limited(payload);
            let result = if status {
                "429"
            } else if kind.contains("error") || event.contains("fail") || event.contains("error") {
                "error"
            } else if kind.contains("completed") || kind.ends_with("success") {
                "ok"
            } else {
                continue;
            };
            if outcome_at.is_none_or(|at| t >= at) {
                outcome = result;
                outcome_at = Some(t);
            }
        }
        counts_complete = counts_complete && tail_covers(source, &times, cutoff);
        session_seen = session_seen || times.iter().any(|&t| t >= cutoff);
        let (Some(&start), Some(&last)) = (times.first(), times.last()) else {
            continue;
        };
        runs += if task_starts > 0 {
            task_starts
        } else {
            usize::from(session_start.is_some_and(|t| t >= cutoff))
        };
        let project = cwd
            .as_pystr()
            .and_then(|dir| posix_path::pure_text(dir).split('/').next_back())
            .filter(|name| name != ".")
            .map_or(Null, s);
        let task = label(&project, "Codex run");
        let duration = if last <= start {
            num(0)
        } else {
            let seconds = (last - start) as f64 / SECOND as f64;
            Float(format!("{seconds:.1}").parse().unwrap())
        };
        activity.push(recent(
            stamp(Some(start)),
            task.clone(),
            s(outcome),
            duration,
        ));
        let at = outcome_at.unwrap_or(last);
        if at >= cutoff {
            routes.push(route(stamp(Some(at)), task, s("codex-cli"), 2, s(outcome)));
        }
    }
    sort_recent(&mut activity, 10);
    let observed = stamp(latest.as_ref().map(|(t, _)| *t));
    let runs = if counts_complete { num(runs) } else { Null };
    let mut usage = Value::object(vec![("runs_started_24h", runs)]);
    let rate = usage_rate(latest, &mut usage, now)?;
    let (state, reason) = if get(&rate, "limited") == &Bool(true) {
        ("rate_limited", "Rate limit observed")
    } else if session_seen {
        ("up", "Session activity observed")
    } else if counts_complete {
        ("idle", "No recent session activity")
    } else if !sources.is_empty() {
        ("unknown", "incomplete session ledger")
    } else {
        ("unknown", "no session ledger found")
    };
    let mut result = lane(
        "codex-cli",
        "frontier",
        2,
        "Codex CLI",
        state,
        Some(&PyStr::from(reason)),
    );
    result.set("observed_at", observed);
    result.set("rate_limit", rate);
    result.set("usage", usage);
    result.set("recent", Array(activity));
    Ok((result, routes))
}

// suite_lanes_frontier.py: def _calls_24h(path, rows, now, *, require_status=False)
fn calls_24h(path: &Path, rows: &[Value], now: i64, complete: bool, require_status: bool) -> Value {
    if !complete {
        return Null;
    }
    let cutoff = now - DAY;
    let mut times = Vec::with_capacity(rows.len());
    let mut calls = 0;
    for row in rows {
        if let Some(at) = iso(get(row, "at")) {
            times.push(at);
            if at >= cutoff
                && (!require_status
                    || get(row, "outcome").truthy()
                    || first(row, &STATUS_FIELDS).truthy())
            {
                calls += 1;
            }
        }
    }
    if tail_covers(path, &times, cutoff) {
        num(calls)
    } else {
        Null
    }
}

const STATUS_FIELDS: [&str; 3] = ["status", "http_status", "status_code"];

fn rate_limited(row: &Value) -> bool {
    STATUS_FIELDS.iter().any(|key| is_429(get(row, key))) || get(row, "outcome") == &s("429")
}

// suite_lanes_frontier.py: def _rate_fields(row, now)
pub fn rate_fields(row: &Value, _now: i64) -> Result<(bool, Option<i64>, Option<i64>), Failure> {
    let limited = rate_limited(row);
    let delay = row
        .get("retry_after_s")
        .filter(|v| v.truthy())
        .unwrap_or_else(|| get(row, "retry_after"));
    let seconds = match delay {
        Text(text) => text.as_str().and_then(float_from_str),
        other => numeric(other),
    }
    .filter(|n| n.is_finite())
    .map(|n| n.max(0.) as i64)
    .filter(|&n| n <= 31_536_000);
    let at = row_time(row, &["at", "timestamp"])?;
    let reset = at.zip(seconds).map(|(t, n)| reset_at(t, n)).transpose()?;
    Ok((limited, seconds, reset))
}

// suite_lanes_frontier.py: def _lane_ledger(config, lane_id)
pub fn lane_ledger(config: &Value, lane_id: &str) -> PyStr {
    path(
        config,
        &format!("ledgers.{lane_id}"),
        &format!(".local/state/agiw/lanes/{lane_id}.jsonl"),
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct LedgerState<'a> {
    pub state: &'static str,
    pub latest: &'a Value,
    pub retry: Option<i64>,
    pub reset: Option<i64>,
}

// suite_lanes_frontier.py: def _shared_ledger_state(rows, now)
pub fn shared_ledger_state(rows: &[Value], now: i64) -> Result<Option<LedgerState<'_>>, Failure> {
    let mut ordered = Vec::new();
    for row in rows {
        if let Some(t) = checked_iso(get(row, "at"))? {
            ordered.push((t, row));
        }
    }
    ordered.sort_by_key(|entry| entry.0);
    let Some(&(_, mut latest)) = ordered.last() else {
        return Ok(None);
    };
    if let Some(&(at, row)) = ordered.iter().rev().find(|(_, row)| rate_limited(row)) {
        let (_, retry, reset) = rate_fields(row, now)?;
        let success = ordered.iter().rev().find(|(time, record)| {
            get(record, "outcome") == &s("ok")
                && !rate_limited(record)
                && *time >= reset.unwrap_or(at)
        });
        if let Some((_, recovered)) = success.filter(|_| reset.is_none_or(|t| t <= now)) {
            latest = recovered;
        } else {
            return Ok(Some(LedgerState {
                state: "rate_limited",
                latest,
                retry,
                reset,
            }));
        }
    }
    let state = if get(latest, "outcome") == &s("ok") {
        "up"
    } else {
        "idle"
    };
    Ok(Some(LedgerState {
        state,
        latest,
        retry: None,
        reset: None,
    }))
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn ledger_outcome(row: &Value, default: &str) -> Value {
    if rate_limited(row) {
        return s("429");
    }
    let outcome = get(row, "outcome");
    if outcome.truthy() {
        return safe(outcome, 160);
    }
    let status = first(row, &STATUS_FIELDS);
    if !status.truthy() {
        return s(default);
    }
    if !matches!(status, Text(_)) {
        safe(&Value::string(py_str(Some(status))), 160)
    } else {
        safe(status, 160)
    }
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
pub fn ledger_recent(rows: &[Value]) -> Value {
    let mut ordered: Vec<_> = rows.iter().collect();
    ordered.sort_by_cached_key(|row| Reverse(iso(get(row, "at"))));
    Array(
        ordered
            .into_iter()
            .take(10)
            .map(|row| {
                recent(
                    stamp(iso(get(row, "at"))),
                    label(get(row, "task"), "run"),
                    ledger_outcome(row, "unknown"),
                    Null,
                )
            })
            .collect(),
    )
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
pub fn collect_frontier_lanes(now: f64, config: &Value) -> Result<Collection, Failure> {
    collect_frontier_lanes_with(now, config, ledger_rows)
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
pub fn collect_frontier_lanes_with(
    now: f64,
    config: &Value,
    read_ledger: impl Fn(&Path, Option<&mut Vec<Value>>) -> Result<(Vec<Value>, bool), Failure>,
) -> Result<Collection, Failure> {
    let now = iso(&Float(now)).expect("valid UTC time");
    let mut errors = Vec::new();
    let (cli, mut routes) =
        match check_path(config, "codex_dir").and_then(|()| codex(config, now, &mut errors)) {
            Ok(result) => result,
            Err((class, message)) => {
                errors.push(error("codex-cli", class, &message));
                (
                    lane("codex-cli", "frontier", 2, "Codex CLI", "unknown", None),
                    Vec::new(),
                )
            }
        };
    let mut lanes = vec![cli];
    for (id, name, tier) in [
        ("codex-free-pool", "Codex Free Pool", 2),
        ("gemini-neon", "Gemini Neon", 2),
        ("mythos", "Mythos", 3),
        ("astra", "Astra", 3),
    ] {
        let pool = id == "codex-free-pool";
        check_path(config, &format!("ledgers.{id}"))
            .map_err(|(_, message)| ("TYPEERROR", message))?;
        let ledger = fsencode(&lane_ledger(config, id)).ok().map(PathBuf::from);
        let (rows, complete) = ledger
            .as_deref()
            .filter(|file| file.exists())
            .map(|file| read_ledger(file, Some(&mut errors)))
            .transpose()?
            .unwrap_or_default();
        let (Some(file), Some(state)) = (ledger.as_deref(), shared_ledger_state(&rows, now)?)
        else {
            let (state, reason) = if ledger.as_deref().is_some_and(Path::exists) {
                ("unknown", "no valid ledger rows")
            } else if pool && !get(config, "free_pool_caller").truthy() {
                ("unavailable", "no caller on this machine")
            } else if tier == 3 {
                ("unknown","no wrapper or ledger on this machine; reached via Claude Code/Codex model selection")
            } else {
                ("unknown", "no ledger found")
            };
            lanes.push(lane(
                id,
                "frontier",
                tier,
                name,
                state,
                Some(&PyStr::from(reason)),
            ));
            continue;
        };
        for row in &rows {
            let at = row_time(row, &["at", "timestamp"])?;
            let task = label(
                get(row, "task"),
                if pool { "Free pool route" } else { name },
            );
            routes.push(route(
                stamp(at),
                task,
                s(id),
                tier,
                ledger_outcome(row, "observed"),
            ));
        }
        let limited = state.state == "rate_limited";
        let reason = if pool && limited {
            "429 observed"
        } else {
            "ledger metadata observed"
        };
        let mut row = lane(
            id,
            "frontier",
            tier,
            name,
            state.state,
            Some(&PyStr::from(reason)),
        );
        row.set("observed_at", stamp(iso(get(state.latest, "at"))));
        row.set(
            "rate_limit",
            Value::object(vec![
                ("limited", Bool(limited)),
                (
                    "retry_after_s",
                    state.retry.map_or(Null, |n| Value::integer(n as i128)),
                ),
                ("resets_at", stamp(state.reset)),
                (
                    "source",
                    s(if pool {
                        "free-pool ledger"
                    } else {
                        "configured ledger"
                    }),
                ),
            ]),
        );
        let calls = calls_24h(file, &rows, now, complete, pool);
        row.set("usage", Value::object(vec![("calls_24h", calls)]));
        if !pool {
            row.set("recent", ledger_recent(&rows));
        }
        lanes.push(row);
    }
    Ok((lanes, routes, errors))
}

// suite_lanes_frontier.py: def _claude(config, now, errors)
pub fn claude(config: &Value, now: i64, errors: &mut Vec<Value>) -> Result<Value, Failure> {
    let base = PathBuf::from(fsencode_with_message(&path(
        config,
        "claude_projects",
        ".claude/projects",
    ))?);
    let sources = files_newest(&base, "**/*.jsonl", CLAUDE_SCAN, false);
    Ok(claude_from_files(&sources, now, errors, |path| {
        path.metadata().map(|meta| modified(&meta))
    }))
}

// suite_lanes_frontier.py: def _record_time(obj)
fn claude_times(path: &Path) -> Result<(Option<i64>, Option<i64>), Failure> {
    let bytes = read_tail(path).unwrap_or_default();
    let record_time = |row: &Value| row_time(row, &["timestamp", "created_at"]);
    // Both searches stop early. An unread middle line cannot raise an error.
    let first = match parsed(&bytes).next() {
        Some(row) => record_time(&row?)?,
        None => return Ok((None, None)),
    };
    for row in parsed(&bytes).rev() {
        if let Some(at) = record_time(&row?)? {
            return Ok((first, Some(at)));
        }
    }
    Ok((first, None))
}

// suite_lanes_frontier.py: def _claude(config, now, errors)
pub fn claude_from_files(
    sources: &[PathBuf],
    now: i64,
    errors: &mut Vec<Value>,
    read_mtime: impl Fn(&Path) -> io::Result<f64>,
) -> Value {
    let mut starts = Vec::new();
    let mut recent_at = Vec::new();
    let mut active = 0;
    let mut checked = 0;
    for path in sources.iter().take(1000) {
        if collect_cancelled() {
            break;
        }
        let seconds = match read_mtime(path) {
            Ok(seconds) => seconds,
            Err(e) => {
                let (class, message) = file_error(path, e);
                errors.push(error("claude-code", class, &message));
                continue;
            }
        };
        let Some(mtime) = iso(&Float(seconds)) else {
            let year = from_unix_seconds(seconds.floor() as i64).year;
            errors.push(error(
                "claude-code",
                "ValueError",
                &format!("year {year} is out of range"),
            ));
            continue;
        };
        checked += 1;
        if mtime >= now - 600 * SECOND {
            active += 1;
        }
        match claude_times(path) {
            Ok((first, newest)) => {
                starts.extend(first);
                recent_at.extend(newest);
            }
            Err((class, message)) => errors.push(error("claude-code", class, &message)),
        }
    }
    let (state, reason) = if sources.is_empty() {
        ("unknown", "no session ledger found")
    } else if checked == 0 {
        ("unknown", "no session ledger could be read")
    } else if active > 0 {
        ("up", "active session files observed")
    } else {
        ("idle", "No recent session activity")
    };
    let mut result = lane(
        "claude-code",
        "agent",
        2,
        "Claude Code",
        state,
        Some(&PyStr::from(reason)),
    );
    recent_at.sort_by_key(|&t| Reverse(t));
    result.set("observed_at", stamp(starts.into_iter().max()));
    result.set(
        "usage",
        Value::object(vec![(
            "active_sessions",
            if checked > 0 { num(active) } else { Null },
        )]),
    );
    result.set(
        "recent",
        Array(
            recent_at
                .into_iter()
                .take(8)
                .map(|t| recent(stamp(Some(t)), s("Claude session"), s("unknown"), Null))
                .collect(),
        ),
    );
    result
}

// suite_lanes_frontier.py: def _jev(config, now, errors)
pub fn jev(
    config: &Value,
    _now: i64,
    _errors: &mut Vec<Value>,
) -> Result<(Value, Vec<Value>), Failure> {
    let source = path(config, "jev_ledger", ".local/state/agiw/lanes/jev.jsonl");
    let (rows, _) = existing(&source)
        .map(|file| ledger_rows(&file, None))
        .transpose()?
        .unwrap_or_default();
    check_path(config, "jev_executable")?;
    let exists = existing(&path(config, "jev_executable", "bin/agiw-jev")).is_some();
    let mut activity = Vec::new();
    let mut routes = Vec::new();
    let mut tasks = Vec::new();
    for row in &rows {
        let at = stamp(row_time(row, &["at", "timestamp", "created_at"])?);
        let raw = py_unicode(Some(first(row, &["kind", "event", "phase", "verb"]))).to_lowercase();
        let kind = ["triage", "pre", "post"]
            .into_iter()
            .find(|name| raw.contains(*name))
            .unwrap_or("record");
        let result = first(row, &["outcome", "result"]);
        let outcome = match result {
            Text(v)
                if matches!(
                    v.as_str(),
                    Some("ok" | "error" | "429" | "timeout" | "success" | "failed")
                ) =>
            {
                result.clone()
            }
            _ if get(row, "error").truthy() => s("error"),
            _ => s("unknown"),
        };
        if at != Null {
            activity.push(recent(
                at.clone(),
                Value::string(format!("Jev {kind}")),
                outcome.clone(),
                Null,
            ));
        }
        let target = safe(first(row, &["lane", "route"]), 160);
        if target.truthy() && kind == "triage" {
            routes.push(route(at.clone(), s("Jev routing"), target, 0, outcome));
        }
        if at != Null && (raw.contains("pre") || raw.contains("post")) {
            let outcome = if let (Some(flagged), Some(ok)) =
                (number(row.get("flagged")), number(row.get("ok")))
            {
                s(if flagged > 0. {
                    "error"
                } else if ok > 0. {
                    "ok"
                } else {
                    "observed"
                })
            } else if result.truthy() {
                safe(result, 160)
            } else {
                s("observed")
            };
            tasks.push(route(
                at,
                label(get(row, "id"), "Jev task"),
                s("jev"),
                0,
                outcome,
            ));
        }
    }
    routes.extend(tasks);
    sort_recent(&mut activity, 8);
    let (state, reason) = if rows.is_empty() {
        ("unknown", "no ledger found")
    } else {
        ("up", "ledger observed")
    };
    let mut result = lane("jev", "tool", 0, "Jev", state, Some(&PyStr::from(reason)));
    result.set(
        "observed_at",
        activity.first().map_or(Null, |row| get(row, "at").clone()),
    );
    result.set(
        "usage",
        Value::object(vec![
            ("records", num(rows.len())),
            ("executable_present", Bool(exists)),
        ]),
    );
    result.set("recent", Array(activity));
    Ok((result, routes))
}

// suite_lanes_frontier.py: def _nisi(config, now, errors)
fn nisi_version(executable: &PyStr) -> Option<Value> {
    let resolved = fs::canonicalize(PathBuf::from(fsencode(executable).ok()?)).ok()?;
    let pkg = resolved.parent()?.parent()?.join("package.json");
    let bytes = fs::read(pkg).ok()?;
    let Parsed::Value(data @ Object(_)) = json_bytes::loads(&bytes, json::LOADS) else {
        return None;
    };
    let Text(raw) = get(&data, "version") else {
        return None;
    };
    let mut parts = 0;
    let mut digits = 0;
    for code in raw.codepoints() {
        if code == 46 {
            if digits == 0 || digits > 3 {
                return None;
            }
            parts += 1;
            digits = 0;
        } else if (48..=57).contains(&code) {
            digits += 1;
        } else {
            return None;
        }
    }
    if parts == 2 && (1..=3).contains(&digits) {
        Some(s(raw.as_str().expect("version")))
    } else {
        None
    }
}

// suite_lanes_frontier.py: def _nisi(config, now, errors)
pub fn nisi(config: &Value, _now: i64, errors: &mut Vec<Value>) -> Value {
    let search = match get(config, "path") {
        Text(p) => p.clone(),
        Null => std::env::var_os("PATH")
            .map_or_else(|| free_pool_lane::CS_PATH.into(), |p| fsdecode(&p)),
        _ => PyStr::new(),
    };
    let found = free_pool_lane::which_text("nisi", &search);
    let executable = found.is_some();
    let version = found.as_ref().and_then(nisi_version);
    let reports = path(config, "nisi_reports", ".local/state/nisi/reports");
    let mut activity = Vec::new();
    for report in existing(&reports)
        .into_iter()
        .flat_map(|dir| files_newest(&dir, "**/*", NISI_SCAN, false))
        .take(100)
        .filter(|p| p.is_file())
    {
        if collect_cancelled() {
            break;
        }
        let bytes = read_tail(&report).unwrap_or_default();
        let first = parsed(&bytes).next();
        if let Some(result) = first {
            let row = match result {
                Ok(row) => row,
                Err((class, message)) => {
                    errors.push(error("nisi", class, &message));
                    continue;
                }
            };
            match row_time(&row, &["at", "timestamp", "created_at"]) {
                Ok(Some(at)) => activity.push(recent(
                    stamp(Some(at)),
                    s("Nisi run"),
                    ledger_outcome(&row, "unknown"),
                    Null,
                )),
                Ok(None) => {}
                Err((class, message)) => errors.push(error("nisi", class, &message)),
            }
        }
    }
    let reason = if !activity.is_empty() {
        "report metadata observed"
    } else if executable {
        "executable found; no recent reports"
    } else {
        "nisi executable not found"
    };
    let mut result = lane(
        "nisi",
        "tool",
        0,
        "Nisi",
        "unknown",
        Some(&PyStr::from(reason)),
    );
    result.set(
        "observed_at",
        activity.first().map_or(Null, |row| get(row, "at").clone()),
    );
    result.set(
        "usage",
        Value::object(vec![
            ("recent_runs", num(activity.len())),
            ("version", version.unwrap_or(Null)),
        ]),
    );
    activity.truncate(8);
    result.set("recent", Array(activity));
    result
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn file_error(path: &Path, err: io::Error) -> Failure {
    let class = match err.kind() {
        io::ErrorKind::NotFound => "FileNotFoundError",
        io::ErrorKind::PermissionDenied => "PermissionError",
        io::ErrorKind::IsADirectory => "IsADirectoryError",
        io::ErrorKind::NotADirectory => "NotADirectoryError",
        _ => "OSError",
    };
    (class, os_error(&err, Some(filename(path)), None).text())
}

mod toml;
pub(crate) use toml::project_field;

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn suite_version(root: &Path, config: &Value) -> Result<Value, Failure> {
    let source = match get(config, "repo_dir") {
        Text(value) if !value.is_empty() => {
            let path =
                fsencode_with_message(value).map_err(|(_, msg)| ("UnicodeEncodeError", msg))?;
            crate::eci_tuning::expand(Path::new(&path), std::env::home_dir().as_deref())
                .map_err(|e| (e.class, e.to_string()))?
                .join("pyproject.toml")
        }
        value if value.truthy() => return Err(path_type(value)),
        _ => root.join("pyproject.toml"),
    };
    if source.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(("ValueError", "embedded null byte".into()));
    }
    let bytes = fs::read(&source).map_err(|e| file_error(&source, e))?;
    let text = crate::python_str::utf8_decode(&bytes).map_err(|msg| ("UnicodeDecodeError", msg))?;
    match toml::project_field_at(&crate::python_str::universal_newlines(&text), "version", 2)? {
        Null => Ok(s("1.1.0")),
        version => Ok(version),
    }
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
pub fn collect_tool_lanes(root: &Path, now: f64, config: &Value) -> Collection {
    let now = iso(&Float(now)).expect("valid UTC time");
    let mut errors = Vec::new();
    let search = get(config, "path");
    let nisi_result = if !matches!(search, Text(_)) && search.truthy() {
        Err((
            "TypeError",
            format!(
                "expected str, bytes or os.PathLike object, not {}",
                type_name(search)
            ),
        ))
    } else {
        check_path(config, "nisi_reports")
    };
    let nisi = match nisi_result {
        Ok(()) => nisi(config, now, &mut errors),
        Err((class, message)) => {
            errors.push(error("nisi", class, &message));
            lane("nisi", "tool", 0, "Nisi", "unknown", None)
        }
    };
    let (jev, routes) =
        match check_path(config, "jev_ledger").and_then(|_| jev(config, now, &mut errors)) {
            Ok(result) => result,
            Err((class, message)) => {
                errors.push(error("jev", class, &message));
                (lane("jev", "tool", 0, "Jev", "unknown", None), Vec::new())
            }
        };
    let claude = match check_path(config, "claude_projects")
        .and_then(|()| claude(config, now, &mut errors))
    {
        Ok(result) => result,
        Err((class, message)) => {
            errors.push(error("claude-code", class, &message));
            lane("claude-code", "agent", 2, "Claude Code", "unknown", None)
        }
    };
    let suite = match suite_version(root, config) {
        Ok(version) => {
            let mut row = lane(
                "agiw-suite",
                "tool",
                0,
                "AGIW Suite",
                "up",
                Some(&PyStr::from("observer source version")),
            );
            row.set("usage", Value::object(vec![("version", version)]));
            row
        }
        Err((class, message)) => {
            errors.push(error("agiw-suite", class, &message));
            lane("agiw-suite", "tool", 0, "AGIW Suite", "unknown", None)
        }
    };
    (vec![nisi, jev, claude, suite], routes, errors)
}
