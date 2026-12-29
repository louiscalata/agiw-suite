use crate::argparse::{self, ArgumentParser, Help, Kind, Type};
use crate::eci_fast_check::values::{array, at, get, int, number, pairs, pytext, s, text};
use crate::http_client::illegal_header_value;
use crate::inference_stats::type_name;
use crate::json::{
    self, PyStr, Value as Json,
    Value::{Array, Bool, Float, Null},
};
use crate::machine_state::{json_key, Key};
use crate::mem_guard_common::{filename, os_error, py_str};
use crate::py_int::PyInt;
use crate::python_str::{
    decimal_value, float_from_str, fsdecode, int_from_str, is_word, isspace, repr, splitlines,
    strip, universal_newlines, utf8_decode,
};
use crate::secret_scan::{self, TextRefusal};
use crate::{civil_time, client_models::fromisoformat, json_bytes, posix_path, sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_KEY_ENV_PATH: &str = "~/.config/agiw/codex-api-free-pool.env";
pub const LEDGER_NAME: &str = "free-pool-usage-utcday.jsonl";
pub const CREDIT_LEDGER_NAME: &str = "credit-ledger.jsonl";
pub const CREDIT_STATE_NAME: &str = "free-pool-credit-state.json";
pub const EXIT_USAGE: u8 = 2;
pub const EXIT_API: u8 = 4;
pub const EXIT_EMPTY: u8 = 5;
pub const EXIT_MODEL: u8 = 6;
pub const EXIT_PAYER: u8 = 7;
pub const EXIT_GATE: u8 = 8;
pub const EXIT_CREDIT: u8 = 9;
pub const EXIT_BUDGET: u8 = 10;
pub const EXIT_TIMEOUT: u8 = 11;
pub const ENDPOINT: &str = "https://api.openai.com/v1/responses";
const SOURCE_REASON: &str = "Linear, Notion or Granola content";
const UNSORTED: json::Dumps = json::Dumps {
    sort_keys: false,
    ..json::DUMPS_DEFAULT_SORTED
};

#[derive(Debug, PartialEq)]
pub struct Refused {
    pub class: &'static str,
    pub message: PyStr,
    pub code: &'static str,
    pub exit_code: u8,
    pub detail: Json,
}
pub type Outcome<T> = Result<T, Refused>;

impl Refused {
    // free_pool_call.py: def __init__(self, code, exit_code, **detail)
    fn new(code: &'static str, exit_code: u8) -> Self {
        Self {
            class: "REFUSED",
            message: code.into(),
            code,
            exit_code,
            detail: Json::object(vec![]),
        }
    }

    // free_pool_call.py: def __init__(self, code, exit_code, **detail)
    fn with(mut self, field: &str, value: Json) -> Self {
        self.detail.set(field, value);
        self
    }

    // free_pool_call.py: def __init__(self, code, exit_code, **detail)
    fn reason(self, why: impl Into<PyStr>) -> Self {
        self.with("reason", s(why))
    }

    // free_pool_call.py: def main(argv=None)
    fn input(class: &'static str, message: impl Into<PyStr>) -> Self {
        let name = match class {
            "VALUEERROR" => "ValueError",
            "TYPEERROR" | "OVERFLOWERROR" => {
                return Self {
                    class,
                    message: message.into(),
                    ..Self::new(class, 1)
                }
            }
            "JSONDECODEERROR" => "JSONDecodeError",
            "UNICODEDECODEERROR" => "UnicodeDecodeError",
            "UNICODEENCODEERROR" => "UnicodeEncodeError",
            "FILENOTFOUNDERROR" => "FileNotFoundError",
            "FILEEXISTSERROR" => "FileExistsError",
            "PERMISSIONERROR" => "PermissionError",
            "ISADIRECTORYERROR" => "IsADirectoryError",
            "NOTADIRECTORYERROR" => "NotADirectoryError",
            "OSERROR" => "OSError",
            _ => panic!("unexpected input error: {class}"),
        };
        Self {
            class,
            message: message.into(),
            ..Self::new("INPUT_UNAVAILABLE", EXIT_USAGE).with("error", s(name))
        }
    }

    // free_pool_call.py: def main(argv=None)
    fn file(path: &Path, error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::InvalidInput
            && path.as_os_str().as_encoded_bytes().contains(&0)
        {
            return Self::input("VALUEERROR", "embedded null byte");
        }
        let e = os_error(&error, Some(filename(path)), None);
        Self::input(e.code(), e.text())
    }
}

// free_pool_call.py: def gate(names, text, meta)
fn field(v: &Json, k: &str) -> PyStr {
    get(v, k).as_pystr().cloned().unwrap_or_default()
}

// free_pool_call.py: def _credit_error(status, body)
fn string_or_empty(v: &Json) -> String {
    if v.truthy() {
        py_str(Some(v))
    } else {
        String::new()
    }
}

// free_pool_call.py: def output_text(data)
fn items(v: &Json) -> &[Json] {
    if v.truthy() {
        array(v)
    } else {
        &[]
    }
}

// free_pool_call.py: def load_machine(cfg, path=None)
fn float(v: &Json) -> f64 {
    match v {
        Bool(b) => f64::from(*b),
        _ => number(v).expect("OverflowError"),
    }
}

// free_pool_call.py: def load_machine(cfg, path=None)
fn parsed_float(v: &Json) -> Outcome<f64> {
    match v {
        Json::String(t) => t.as_str().and_then(float_from_str).ok_or_else(|| {
            Refused::input(
                "VALUEERROR",
                format!("could not convert string to float: {}", repr(t)),
            )
        }),
        _ => Ok(float(v)),
    }
}

// free_pool_call.py: def request_caps(cfg, key)
fn integer(v: &Json) -> i128 {
    match v {
        Json::Integer(t) => int_from_str(t).expect("ValueError"),
        Bool(b) => i128::from(*b),
        Float(x) if x.is_finite() => *x as i128,
        _ => panic!("TypeError"),
    }
}

// free_pool_call.py: def request_caps(cfg, key)
fn parsed_integer(v: &Json) -> Outcome<i128> {
    match v {
        Json::String(t) => t.as_str().and_then(int_from_str).ok_or_else(|| {
            Refused::input(
                "VALUEERROR",
                format!("invalid literal for int() with base 10: {}", repr(t)),
            )
        }),
        _ => Ok(integer(v)),
    }
}

// free_pool_call.py: def content_gate(prompt_path, text, meta)
fn update(v: &mut Json, fields: &Json) {
    for (k, item) in pairs(fields) {
        v.set(k, item.clone());
    }
}

// free_pool_call.py: def _contains_secret(text)
fn extended_secret(t: &str) -> bool {
    if t.contains("lin_api_") {
        return true;
    }
    for (prefix, min) in [
        ("ntn_", 20),
        ("ghp_", 16),
        ("gho_", 16),
        ("ghs_", 16),
        ("ghu_", 16),
        ("ghr_", 16),
        ("github_pat_", 16),
    ] {
        if t.match_indices(prefix).any(|(start, _)| {
            t[start + prefix.len()..]
                .bytes()
                .take(min)
                .take_while(|b| b.is_ascii_alphanumeric() || (*b == b'_' && prefix != "ntn_"))
                .count()
                == min
        }) {
            return true;
        }
    }
    let component = |x: &str| {
        x.bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            .count()
    };
    t.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.'))
        .any(|word| {
            word.split('.').zip(word.split('.').skip(1)).any(|(a, b)| {
                a.find("eyJ").is_some_and(|at| a.len() - at >= 23) && component(b) >= 20
            })
        })
}

// free_pool_call.py: def _contains_secret(text)
fn scan(t: &PyStr, logs: bool) -> Option<TextRefusal> {
    let mut extended = false;
    let masked = t.map_utf8(|run| {
        extended |= extended_secret(run);
        let mut masked = run.to_owned();
        for prefix in ["ghp_", "gho_", "ghs_", "github_pat_"] {
            if masked.contains(prefix) {
                masked = masked.replace(prefix, &format!("G{}", &prefix[1..]));
            }
        }
        masked
    });
    if extended {
        Some(TextRefusal::SecretValue)
    } else if logs {
        secret_scan::check_text(masked)
    } else {
        secret_scan::contains_secret(&masked).then_some(TextRefusal::SecretValue)
    }
}

// free_pool_call.py: def _contains_secret(text)
pub fn contains_secret(t: impl Into<PyStr>) -> bool {
    scan(&t.into(), false).is_some()
}

pub use crate::secret_scan::is_log_line;

// free_pool_call.py: def check_name(name)
pub fn check_name(name: impl Into<PyStr>) -> Outcome<()> {
    let name = name.into();
    let mut chars = name
        .codepoints()
        .rev()
        .skip_while(|code| matches!(code, 32 | 46))
        .take_while(|code| !matches!(code, 47 | 92))
        .collect::<Vec<_>>();
    chars.reverse();
    let base = chars.into_iter().collect::<PyStr>().to_lowercase();
    if base.is_empty() {
        return Ok(());
    }
    if !matches!(
        base.as_str(),
        Some(".env.example" | ".env.sample" | ".env.template")
    ) && (matches!(
        base.as_str(),
        Some(".env" | ".netrc" | ".npmrc" | ".pypirc" | "auth.json")
    ) || base.contains(".keychain")
        || [".env.", "id_rsa", "id_ed25519", "credentials", "secrets"]
            .iter()
            .any(|p| base.starts_with(p))
        || [".pem", ".key", ".p12", ".pfx", ".token"]
            .iter()
            .any(|p| base.ends_with(p)))
    {
        return Err(Refused::new("SECRET_FILE_REFUSED", EXIT_GATE));
    }
    if [".log", ".rawlog", ".log.txt", ".log.gz"]
        .iter()
        .any(|p| base.ends_with(p))
    {
        return Err(Refused::new("RAW_LOG_REFUSED", EXIT_GATE));
    }
    if contains_secret(name) {
        return Err(Refused::new("SECRET_VALUE_REFUSED", EXIT_GATE));
    }
    Ok(())
}

// free_pool_call.py: def check_text(text)
fn share_url(t: &str) -> bool {
    let folded: String = t
        .chars()
        .map(|c| match c {
            'İ' | 'ı' => 'i',
            'ſ' => 's',
            'K' => 'k',
            _ => c.to_ascii_lowercase(),
        })
        .collect();
    for prefix in ["https://", "http://"] {
        for (pos, _) in folded.match_indices(prefix) {
            let start = pos + prefix.len();
            let tail = &folded[start..];
            for (at, c) in tail.char_indices() {
                if (at == 0 || (at >= 2 && tail.as_bytes()[at - 1] == b'.'))
                    && [
                        "linear.app",
                        "notion.so",
                        "notion.site",
                        "notion.com",
                        "granola.so",
                        "granola.ai",
                    ]
                    .iter()
                    .any(|domain| {
                        tail[at..]
                            .strip_prefix(domain)
                            .is_some_and(|rest| !rest.chars().next().is_some_and(is_word))
                    })
                {
                    return true;
                }
                if !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-') {
                    break;
                }
            }
        }
    }
    false
}

// free_pool_call.py: def check_text(text)
pub fn check_text(t: impl Into<PyStr>) -> Outcome<()> {
    let t = t.into();
    if t.strip().is_empty() {
        return Err(Refused::new("EMPTY_REFUSED", EXIT_GATE));
    }
    if t.codepoints().nth(400_000).is_some() {
        return Err(Refused::new("SIZE_REFUSED", EXIT_GATE));
    }
    let (scalar, points) = json::text::Text::parts(&t);
    if share_url(scalar)
        || points.split(|&c| char::from_u32(c).is_none()).any(|run| {
            share_url(
                &run.iter()
                    .copied()
                    .filter_map(char::from_u32)
                    .collect::<String>(),
            )
        })
    {
        return Err(Refused::new("SOURCE_REFUSED", EXIT_GATE).reason(SOURCE_REASON));
    }
    match scan(&t, true) {
        Some(TextRefusal::SecretValue) => Err(Refused::new("SECRET_VALUE_REFUSED", EXIT_GATE)),
        Some(TextRefusal::RawLog) => Err(Refused::new("RAW_LOG_REFUSED", EXIT_GATE)),
        None => Ok(()),
    }
}

// free_pool_call.py: def canon_project(name)
pub fn canon_project(name: &str) -> Option<&'static str> {
    let key = name
        .split(isspace)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace(['_', '-'], " ");
    match key.as_str() {
        "nisi" => Some("nisi"),
        "jaryo" => Some("jaryo"),
        "opos" | "old phone os" | "oldphoneos" => Some("opos"),
        "agiw suite" | "agiwsuite" => Some("agiw-suite"),
        _ => None,
    }
}

// free_pool_call.py: def gate(names, text, meta)
fn security_kind(meta: &Json) -> bool {
    matches!(
        field(meta, "kind").to_lowercase().as_str(),
        Some("security" | "security_review" | "pentest" | "vulnerability")
    )
}

// free_pool_call.py: def _screen_receipt_text(value)
fn screen_receipt_text(value: &Json) -> Outcome<()> {
    if matches!(value, Null | Bool(false)) {
        return Ok(());
    }
    let text = py_str(Some(value));
    if !strip(&text).is_empty() && contains_secret(text) {
        return Err(Refused::new("SECRET_VALUE_REFUSED", EXIT_GATE));
    }
    Ok(())
}

// free_pool_call.py: def _drop_secret(value)
fn drop_secret(value: Json) -> Json {
    match &value {
        Json::String(text) if contains_secret(text) => Null,
        Json::Array(list) => Json::Array(list.iter().cloned().map(drop_secret).collect()),
        Json::Object(pairs) => Json::Object(
            pairs
                .iter()
                .map(|(key, item)| (key.clone(), drop_secret(item.clone())))
                .collect(),
        ),
        _ => value,
    }
}

// free_pool_call.py: def _base_row(cfg, machine, req, key)
fn screen_receipt_fields(machine: &Json, req: &Json) -> Outcome<()> {
    for value in [
        get(machine, "machine_id"),
        get(req, "source"),
        get(req, "lane"),
        get(req, "kind"),
        get(req, "project"),
    ] {
        screen_receipt_text(value)?;
    }
    Ok(())
}

// free_pool_call.py: def gate(names, text, meta)
pub fn gate<T: Into<PyStr> + Copy>(names: &[T], prompt: Option<T>, meta: &Json) -> Outcome<()> {
    if matches!(
        field(meta, "source").strip().to_lowercase().as_str(),
        Some("linear" | "notion" | "granola")
    ) {
        return Err(Refused::new("SOURCE_REFUSED", EXIT_GATE).reason(SOURCE_REASON));
    }
    if get(meta, "security").truthy() || security_kind(meta) {
        return Err(Refused::new("SECURITY_REFUSED", EXIT_GATE)
            .reason("security work stays off the free pool"));
    }
    for key in ["source", "lane", "kind", "project"] {
        screen_receipt_text(get(meta, key))?;
    }
    for name in names {
        check_name(*name)?;
    }
    if let Some(t) = prompt {
        check_text(t)?;
    }
    Ok(())
}

// free_pool_call.py: def content_gate(prompt_path, text, meta)
pub fn content_gate(path: &str, t: &str, meta: &Json) -> (bool, Json) {
    if let Err(e) = gate(&[path], Some(t), meta) {
        let mut result = Json::object(vec![("precheck", s("refuse")), ("reason", s(e.code))]);
        update(&mut result, &e.detail);
        return (false, result);
    }
    (
        true,
        Json::object(vec![
            ("precheck", s("pass")),
            (
                "project",
                get(meta, "project")
                    .as_str()
                    .and_then(canon_project)
                    .map_or(Null, s),
            ),
        ]),
    )
}

// free_pool_call.py: def load_task_json(path)
fn read_text(path: &Path) -> Outcome<String> {
    let data = fs::read(path).map_err(|e| Refused::file(path, e))?;
    let value =
        utf8_decode(&data).map_err(|message| Refused::input("UNICODEDECODEERROR", message))?;
    Ok(universal_newlines(&value))
}

// free_pool_call.py: def load_task_json(path)
fn parse(t: &str) -> Outcome<Json> {
    json::loads_with_message(t).map_err(|message| {
        let class = json::decode(t, json::LOADS).unwrap_err();
        Refused::input(class, message)
    })
}

// free_pool_call.py: def load_task_json(path)
pub fn load_task_json(path: Option<&Path>) -> Outcome<Json> {
    if let Some(p) = path.filter(|p| !p.as_os_str().is_empty()) {
        parse(&read_text(p)?)
    } else {
        Ok(Json::object(vec![]))
    }
}

// free_pool_call.py: def load_routing(path=None)
pub fn load_routing(path: &Path) -> Outcome<Json> {
    let cfg = load_task_json(Some(path))?;
    let models = at(&cfg, "models");
    let groups = at(&cfg, "groups");
    for (key, entry) in pairs(models) {
        let group = pytext(at(entry, "group"));
        if !groups.contains_key(group) {
            return Err(Refused::input(
                "VALUEERROR",
                PyStr::from("model ") + key + " names unknown group " + group,
            ));
        }
    }
    for (kind, order) in pairs(at(&cfg, "routes")) {
        for key in array(order).iter().map(pytext) {
            if !models.contains_key(key) {
                return Err(Refused::input(
                    "VALUEERROR",
                    PyStr::from("route ") + kind + " names unknown model " + key,
                ));
            }
        }
    }
    Ok(cfg)
}

// free_pool_call.py: def _free_pool_key(machine)
pub fn expanduser(value: impl Into<PyStr>, home: Option<&Path>) -> PyStr {
    let value = value.into();
    if !value.starts_with("~") {
        return value;
    }
    let home = home.map_or_else(|| PyStr::from("~"), |p| fsdecode(p.as_os_str()));
    posix_path::try_expanduser_text(&value, Some(&home)).unwrap_or(value)
}

// free_pool_call.py: def _local_path(value)
pub fn local_path(value: impl Into<PyStr>, here: &str, home: Option<&Path>) -> PyStr {
    let mut value = expanduser(value, home);
    if !value.starts_with("/") && !here.is_empty() {
        let separator = if here.ends_with('/') { "" } else { "/" };
        value = PyStr::from(here) + separator + &value;
    }
    posix_path::pure_text(&value)
}

// free_pool_call.py: def load_machine(cfg, path=None)
pub fn load_machine(cfg: &Json, path: &Path, here: &str, home: Option<&Path>) -> Outcome<Json> {
    let mut machine = load_task_json(path.is_file().then_some(path))?;
    let fleet = get(cfg, "fleet");
    let mid = machine
        .get("machine_id")
        .filter(|v| v.truthy())
        .cloned()
        .unwrap_or_else(|| s("unknown"));
    let share = get(fleet, "split")
        .get(pytext(&mid))
        .or_else(|| fleet.get("default_share"))
        .map_or(Ok(0.15), parsed_float)?;
    machine.set("machine_id", mid);
    machine.set("share", Float(share));
    for (k, default) in [
        ("receipts_dir", "receipts"),
        ("disabled_file", "free-pool-disabled.json"),
    ] {
        let value = machine
            .get(k)
            .filter(|v| v.truthy())
            .map_or_else(|| PyStr::from(default), |v| pytext(v).clone());
        machine.set(k, Json::string(local_path(value, here, home)));
    }
    machine.set(
        "extra_ledgers",
        Array(
            items(get(&machine, "extra_ledgers"))
                .iter()
                .map(|p| Json::string(local_path(pytext(p), here, home)))
                .collect(),
        ),
    );
    Ok(machine)
}

// free_pool_call.py: def model_base(model_id)
fn date_suffix(mid: &PyStr) -> Option<usize> {
    let mut chars = mid.codepoints().rev();
    let suffix = "00-00-0000-";
    for expected in suffix.chars() {
        let c = char::from_u32(chars.next()?)?;
        if (expected == '-' && c != '-') || (expected == '0' && decimal_value(c).is_none()) {
            return None;
        }
    }
    Some(mid.len() - suffix.len())
}

// free_pool_call.py: def model_base(model_id)
pub fn model_base(model: impl Into<PyStr>) -> PyStr {
    let mid = model.into().strip().to_lowercase();
    match date_suffix(&mid) {
        Some(end) => mid.slice(0, end),
        None => mid,
    }
}

// free_pool_call.py: def hard_block_reason(cfg, model_id)
pub fn hard_block_reason(cfg: &Json, model: impl Into<PyStr>) -> Option<PyStr> {
    let mid = model.into().strip().to_lowercase();
    let blocks = get(cfg, "hard_blocks");
    if items(get(blocks, "substrings"))
        .iter()
        .any(|p| mid.contains(pytext(p)))
        || items(get(blocks, "prefixes"))
            .iter()
            .map(pytext)
            .any(|p| mid.codepoints().take(p.len()).eq(p.codepoints()))
    {
        let reason = blocks
            .get("reason")
            .map_or_else(|| PyStr::from("billed"), |v| pytext(v).clone());
        return Some(mid + " is hard-blocked (" + &reason + ")");
    }
    None
}

// free_pool_call.py: def _served_ok(entry, served)
fn listed(entry: &Json, mid: &PyStr) -> bool {
    entry.get("listed_id") == Some(&s(mid))
        || items(get(entry, "listed_snapshots")).contains(&s(mid))
}

// free_pool_call.py: def resolve_model(cfg, requested)
pub fn resolve_model(cfg: &Json, requested: impl Into<PyStr>) -> Outcome<PyStr> {
    let mid = requested.into().strip().to_lowercase();
    let refused = || Refused::new("MODEL_REFUSED", EXIT_MODEL);
    if let Some(reason) = hard_block_reason(cfg, &mid) {
        return Err(refused().reason(reason));
    }
    let models = at(cfg, "models");
    let mut key = if models.contains_key(&mid) {
        mid.clone()
    } else {
        model_base(&mid)
    };
    if !models.contains_key(&key) {
        let Some((k, _)) = pairs(models)
            .iter()
            .find(|(_, m)| m.get("listed_id") == Some(&s(&mid)))
        else {
            return Err(refused().reason(mid + " is not on the complimentary-token list"));
        };
        key = k.clone();
    }
    if date_suffix(&mid).is_some() && !listed(at(models, &key), &mid) {
        return Err(refused().reason(mid + " is not the listed snapshot of " + &key));
    }
    Ok(key)
}

// free_pool_call.py: def classify_group(cfg, model_id)
pub fn classify_group(cfg: &Json, model: impl Into<PyStr>) -> PyStr {
    let mid = model.into().strip().to_lowercase();
    let models = at(cfg, "models");
    models
        .get(&mid)
        .or_else(|| models.get(&model_base(&mid)))
        .or_else(|| {
            pairs(models)
                .iter()
                .find(|(_, v)| listed(v, &mid))
                .map(|(_, v)| v)
        })
        .map_or_else(
            || "unlisted_other".into(),
            |m| pytext(at(m, "group")).clone(),
        )
}

// free_pool_call.py: def normalize_group(cfg, name)
pub fn normalize_group(cfg: &Json, name: impl Into<PyStr>) -> PyStr {
    let name = name.into();
    for (group, entry) in pairs(at(cfg, "groups")) {
        if group == &name || items(get(entry, "legacy_names")).contains(&s(&name)) {
            return group.clone();
        }
    }
    name
}

// free_pool_call.py: def request_caps(cfg, key)
pub fn request_caps(cfg: &Json, key: impl Into<PyStr>) -> Outcome<(i128, i128)> {
    let entry = at(at(cfg, "models"), &key.into());
    let default = get(get(cfg, "limits"), "default_request_caps");
    let cap = |k, base| {
        entry
            .get(k)
            .or_else(|| default.get(k))
            .map_or(Ok(base), parsed_integer)
    };
    Ok((
        cap("max_total_tokens", 2900)?,
        cap("max_output_tokens", 1000)?,
    ))
}

pub type UnixNanos = i128;

// free_pool_call.py: def utc_now()
pub fn utc_now() -> UnixNanos {
    utc_at(SystemTime::now())
}

// free_pool_call.py: def utc_now()
pub fn utc_at(now: SystemTime) -> UnixNanos {
    match now.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_nanos() as i128,
        Err(early) => -(early.duration().as_nanos() as i128),
    }
}

// free_pool_call.py: def utc_day(now=None)
pub fn utc_day(now: UnixNanos) -> String {
    civil_time::from_unix_seconds(now.div_euclid(1_000_000_000) as i64).day_text()
}

// free_pool_call.py: def utc_now()
fn iso(now: UnixNanos) -> String {
    let mut date = civil_time::from_unix_seconds(now.div_euclid(1_000_000_000) as i64).iso();
    date.pop();
    let micros = now.rem_euclid(1_000_000_000) / 1000;
    if micros != 0 {
        date.push_str(&format!(".{micros:06}"));
    }
    date + "+00:00"
}

// free_pool_call.py: def _row_day(row)
fn strptime_pair(field: char, value: &str) -> Option<u32> {
    let mut chars = value.chars();
    let first = chars.next()?;
    let (tens, units) = match chars.next() {
        None => ('0', first),
        Some(c) if first == ' ' && matches!(field, 'd' | 'H') => ('0', c),
        Some(c) if first.is_ascii_digit() => (first, c),
        _ => return None,
    };
    let unicode_units = matches!(
        (field, tens),
        ('d', '1' | '2') | ('H', '0' | '1') | ('M' | 'S', '0'..='5')
    );
    if chars.next().is_some() || (!unicode_units && !units.is_ascii_digit()) {
        return None;
    }
    Some(10 * decimal_value(tens)? + decimal_value(units)?)
}

// free_pool_call.py: def _row_day(row)
fn strptime_stamp(stamp: &str) -> Option<(i64, Option<i64>)> {
    let (date, time) = stamp.split_once(['T', 't'])?;
    let (year, rest) = date.split_once('-')?;
    if year.chars().count() != 4 {
        return None;
    }
    let (month, day) = rest.split_once('-')?;
    let (hour, rest) = time.split_once(':')?;
    let (minute, rest) = rest.split_once(':')?;
    let (second, zone) = rest.split_at_checked(rest.find(['+', '-', 'Z'])?)?;
    let month = strptime_pair('m', month)?;
    let day = strptime_pair('d', day)?;
    let hour = strptime_pair('H', hour)?;
    let minute = strptime_pair('M', minute)?;
    let second = strptime_pair('S', second)?;
    if zone != "Z" {
        let offset = zone.strip_prefix(['+', '-'])?;
        let (hms, fraction) = offset.split_once('.').unwrap_or((offset, ""));
        match hms.chars().take(9).collect::<Vec<_>>().as_slice() {
            [_, _, '0'..='5', _] | [_, _, ':', '0'..='5', _] if hms == offset => {}
            [_, _, '0'..='5', _, '0'..='5', _] | [_, _, ':', '0'..='5', _, ':', '0'..='5', _]
                if hms == offset || (1..=6).contains(&fraction.chars().count()) => {}
            _ => return None,
        }
    }
    let normalized = format!("{year}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{zone}");
    let ascii: String = normalized
        .chars()
        .map(|c| match c {
            'T' | 'Z' | '+' | '-' | ':' | '.' => Some(c),
            _ => char::from_digit(decimal_value(c)?, 10),
        })
        .collect::<Option<_>>()?;
    fromisoformat(&ascii)
}

// free_pool_call.py: def _row_day(row)
pub fn row_day(row: &Json) -> Outcome<Json> {
    let day = get(row, "utc_day");
    if day.truthy() {
        return Ok(day.clone());
    }
    let stamp = if get(row, "at").truthy() {
        get(row, "at")
    } else {
        get(row, "time")
    };
    let Some((wall, offset)) = stamp.as_pystr().and_then(|stamp| {
        stamp
            .as_str()
            .and_then(strptime_stamp)
            .or_else(|| fromisoformat(&stamp.isoformat_text()?))
    }) else {
        return Ok(Null);
    };
    let utc = civil_time::from_unix_seconds((wall - offset.unwrap_or(0)).div_euclid(1_000_000));
    if !(1..=9999).contains(&utc.year) {
        return Err(Refused {
            class: "OVERFLOWERROR",
            message: "date value out of range".into(),
            ..Refused::new("OVERFLOWERROR", 1)
        });
    }
    Ok(s(utc.day_text()))
}

// free_pool_call.py: def _read_rows(path)
pub fn read_rows(path: &Path) -> Outcome<Vec<Json>> {
    read_rows_for_day(path, &utc_day(utc_now()))
}

fn read_rows_for_day(path: &Path, day: &str) -> Outcome<Vec<Json>> {
    let unavailable = |_| Refused::new("BUDGET_UNAVAILABLE", EXIT_BUDGET);
    let mut file = match fs::File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unavailable(e)),
        Ok(file) => file,
    };
    let mut data = Vec::new();
    file.read_to_end(&mut data).map_err(unavailable)?;
    let (rows, damaged) = ledger_rows(&data);
    if damaged != 0 {
        let modified = file
            .metadata()
            .and_then(|m| m.modified())
            .map_err(unavailable)?;
        if utc_day(utc_at(modified)).as_str() >= day {
            return Err(Refused::new("BUDGET_UNAVAILABLE", EXIT_BUDGET));
        }
    }
    Ok(rows)
}

fn ledger_rows(data: &[u8]) -> (Vec<Json>, usize) {
    let mut rows = Vec::new();
    let mut damaged = 0;
    for (index, line) in data
        .split(|b| matches!(b, b'\r' | b'\n'))
        .filter(|line| !line.trim_ascii().is_empty())
        .enumerate()
    {
        let Some(json::Parsed::Value(row @ Json::Object(_))) = std::str::from_utf8(line)
            .ok()
            .map(|t| json::loads(t, json::LOADS))
        else {
            damaged = index + 1;
            continue;
        };
        if damaged != 0 && get(&row, "prior_damage_line") == &Json::integer(damaged as i128) {
            damaged = 0;
        }
        rows.push(row);
    }
    (rows, damaged)
}

// free_pool_call.py: def _row_has_tokens(row)
fn row_has_tokens(row: &Json) -> bool {
    ["total_tokens", "tokens", "est_tokens"].iter().any(|k| {
        matches!(
            get(row, k),
            Json::Integer(t) if !t.starts_with('-')
        ) || matches!(get(row, k), Bool(_))
            || matches!(get(row, k), Float(x) if *x >= 0.0)
    })
}

// free_pool_call.py: def _row_tokens(row)
pub fn row_tokens(row: &Json) -> Outcome<PyInt> {
    for k in ["total_tokens", "tokens", "est_tokens"] {
        match get(row, k) {
            Json::Integer(t) if !t.starts_with('-') => return Ok(PyInt::from_digits(false, t)),
            Bool(b) => return Ok(PyInt::from_i128(i128::from(*b))),
            Float(x) if *x == f64::INFINITY => {
                return Err(Refused::input(
                    "OVERFLOWERROR",
                    "cannot convert float infinity to integer",
                ));
            }
            Float(x) if *x >= 0.0 => return Ok(PyInt::from_f64(*x)),
            _ => {}
        }
    }
    Ok(PyInt::from_i128(0))
}

// free_pool_call.py: def ledger_paths(machine)
fn receipts(machine: &Json) -> Outcome<PathBuf> {
    path_of(pytext(at(machine, "receipts_dir")))
}

// free_pool_call.py: def ledger_paths(machine)
pub fn ledger_paths(machine: &Json) -> Vec<PyStr> {
    let mut root = field(machine, "receipts_dir");
    if !root.is_empty() && !root.ends_with("/") {
        root.push('/');
    }
    let mut paths = vec![root.clone() + LEDGER_NAME, root + CREDIT_LEDGER_NAME];
    paths.extend(
        items(get(machine, "extra_ledgers"))
            .iter()
            .map(pytext)
            .cloned(),
    );
    paths
}

// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn ledger_key(value: &Json) -> Key<'_> {
    json_key(value).unwrap_or_else(|code| panic!("{code}: unhashable type: '{}'", type_name(value)))
}

// free_pool_call.py: def usage_today(cfg, machine, day=None)
pub fn usage_today(cfg: &Json, machine: &Json, day: &str) -> Outcome<(Json, Json)> {
    let mut finished = HashSet::new();
    let mut reserved_ids = Vec::new();
    let mut billed_only = Vec::new();
    let mut locations = HashMap::new();
    let mut best: Vec<(&Json, &Json)> = Vec::new();
    let mut seen = BTreeSet::new();
    let paths = ledger_paths(machine);
    let mut ledgers = vec![Vec::new(); paths.len()];
    for (path, entries) in paths.iter().zip(&mut ledgers) {
        if !seen.insert(path) {
            continue;
        }
        entries.extend(
            read_rows_for_day(&path_of(path)?, day)?
                .into_iter()
                .map(|row| (Null, row)),
        );
        for (_, row) in entries.iter() {
            if row_day(row)? != s(day) {
                continue;
            }
            let reservation = get(row, "reservation_id");
            if field(row, "kind") == "reservation" && reservation.truthy() {
                reserved_ids.push(reservation.clone());
            }
        }
    }
    for entries in &mut ledgers {
        for (rid, row) in entries {
            if row_day(row)? != s(day) {
                continue;
            }
            let reserved = field(row, "kind") == "reservation";
            let reservation = get(row, "reservation_id");
            if field(row, "kind") == "usage" && !row_has_tokens(row) {
                if !reservation.truthy() || !reserved_ids.iter().any(|id| id == reservation) {
                    return Err(Refused::new("BUDGET_UNAVAILABLE", EXIT_BUDGET));
                }
                if field(row, "payer") == "developer" {
                    billed_only.push(row.clone());
                }
                continue;
            }
            if !reserved && reservation.truthy() {
                finished.insert(ledger_key(reservation));
            }
            *rid = ["response_id", "reservation_id", "entry_id"]
                .iter()
                .find_map(|k| row.get(k).filter(|v| v.truthy()))
                .cloned()
                .unwrap_or_else(|| {
                    Json::string(sha256::hexdigest(
                        json::dumps(row, json::DUMPS_DEFAULT_SORTED).as_bytes(),
                    ))
                });
            if reserved {
                let Json::String(id) = rid else {
                    panic!(
                        "TYPEERROR: can only concatenate str (not \"{}\") to str",
                        type_name(rid)
                    );
                };
                *id = PyStr::from("reservation:") + &*id;
            }
            let index = *locations.entry(ledger_key(rid)).or_insert(best.len());
            if index == best.len() {
                best.push((rid, row));
            } else if row_tokens(row)? > row_tokens(best[index].1)? {
                best[index].1 = row;
            }
        }
    }
    let mut totals = Json::object(vec![]);
    let mut billed = Json::object(vec![]);
    for (rid, row) in best {
        let Json::String(id) = rid else {
            panic!(
                "ATTRIBUTEERROR: '{}' object has no attribute 'startswith'",
                type_name(rid)
            );
        };
        if id.starts_with("reservation:")
            && finished.contains(&ledger_key(get(row, "reservation_id")))
        {
            continue;
        }
        let model = ["resolved", "model", "bucket"]
            .iter()
            .map(|k| field(row, k))
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        let group = row
            .get("group")
            .filter(|v| v.truthy())
            .map_or_else(|| classify_group(cfg, &model), |v| pytext(v).clone());
        for pool in &pools(cfg, normalize_group(cfg, group)) {
            let tokens = row_tokens(row)?;
            let sum = match totals.get(pool) {
                Some(Json::Integer(t)) => PyInt::from_digits(false, t).add(&tokens),
                _ => tokens,
            };
            totals.set(pool, Json::Integer(sum.lexeme()));
            if field(row, "payer") == "developer" {
                let mut list = items(get(&billed, pool)).to_vec();
                list.push(Json::string(model_base(&model)));
                billed.set(pool, Array(list));
            }
        }
    }
    for row in &billed_only {
        let model = ["resolved", "model", "bucket"]
            .iter()
            .map(|k| field(row, k))
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        let group = row
            .get("group")
            .filter(|v| v.truthy())
            .map_or_else(|| classify_group(cfg, &model), |v| pytext(v).clone());
        for pool in &pools(cfg, normalize_group(cfg, group)) {
            let mut list = items(get(&billed, pool)).to_vec();
            list.push(Json::string(model_base(&model)));
            billed.set(pool, Array(list));
        }
    }
    Ok((totals, billed))
}

// free_pool_call.py: def _pools(cfg, group)
pub fn pools(cfg: &Json, group: impl Into<PyStr>) -> Vec<PyStr> {
    let group = group.into();
    let shared = field(get(at(cfg, "groups"), &group), "counts_toward");
    if shared.is_empty() {
        vec![group]
    } else {
        vec![group, shared]
    }
}

// free_pool_call.py: def _append(path, row)
pub fn append(path: &Path, row: &Json) -> Outcome<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).map_err(|e| Refused::file(dir, e))?;
    let mut f = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| Refused::file(path, e))?;
    let error = |e| Refused::file(path, e);
    let info = f.metadata().map_err(error)?;
    let mut data = write(row);
    if info.len() > 0 {
        let modified = utc_day(utc_at(info.modified().map_err(error)?));
        if get(row, "utc_day")
            .as_str()
            .is_some_and(|day| day > modified.as_str())
        {
            // Keep old damage from becoming current when the file time changes.
            let mut prior = Vec::new();
            (&mut f)
                .take(info.len())
                .read_to_end(&mut prior)
                .map_err(error)?;
            let (_, damaged) = ledger_rows(&prior);
            if damaged != 0 {
                let mut marked = row.clone();
                marked.set("prior_damage_line", Json::integer(damaged as i128));
                data = write(&marked);
            }
        }
        let mut last = [0];
        f.seek(SeekFrom::End(-1))
            .and_then(|_| f.read_exact(&mut last))
            .map_err(error)?;
        if last[0] != b'\n' {
            data.insert(0, '\n');
        }
    }
    f.write_all(data.as_bytes())
        .and_then(|_| f.sync_all())
        .map_err(error)
}

pub struct Lock {
    _file: fs::File,
}
impl Lock {
    // free_pool_call.py: def __enter__(self)
    pub fn acquire(directory: &Path, wait: Duration, _stale: Duration) -> Outcome<Self> {
        fs::create_dir_all(directory).map_err(|e| Refused::file(directory, e))?;
        let path = directory.join(".free-pool-plan.lock");
        let deadline = Instant::now() + wait;
        loop {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&path)
                .map_err(|e| Refused::file(&path, e))?;
            loop {
                match file.try_lock() {
                    Ok(()) => {
                        let same = match (file.metadata(), fs::metadata(&path)) {
                            (Ok(held), Ok(current)) => {
                                held.dev() == current.dev() && held.ino() == current.ino()
                            }
                            _ => false,
                        };
                        if same {
                            let _ = file.set_modified(SystemTime::now());
                            return Ok(Self { _file: file });
                        }
                        break;
                    }
                    Err(fs::TryLockError::WouldBlock) => {
                        if Instant::now() >= deadline {
                            return Err(Refused::new("LEDGER_LOCK_BUSY", EXIT_BUDGET));
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Err(fs::TryLockError::Error(e)) => return Err(Refused::file(&path, e)),
                }
            }
            if Instant::now() >= deadline {
                return Err(Refused::new("LEDGER_LOCK_BUSY", EXIT_BUDGET));
            }
        }
    }
}
impl Drop for Lock {
    // free_pool_call.py: def __exit__(self, *_exc)
    fn drop(&mut self) {
        let _ = self._file.set_modified(UNIX_EPOCH);
    }
}

// free_pool_call.py: def load_disabled(machine, day=None)
fn file_object(path: &Path) -> Json {
    match load_task_json(Some(path)) {
        Ok(v @ Json::Object(_)) => v,
        _ => Json::object(vec![]),
    }
}

// free_pool_call.py: def load_disabled(machine, day=None)
pub fn load_disabled(machine: &Json, day: &str) -> Json {
    let mut result = Json::object(vec![]);
    let Ok(path) = path_of(pytext(at(machine, "disabled_file"))) else {
        return result;
    };
    for (k, v) in pairs(&file_object(&path)) {
        if get(v, "utc_day") == &Null || get(v, "utc_day") == &s(day) {
            result.set(model_base(k), v.clone());
        }
    }
    result
}

// free_pool_call.py: def _exclusive(path, wait_s=15.0)
fn exclusive(path: &Path, wait: Duration) -> Result<fs::File, fs::TryLockError> {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lock)
        .map_err(fs::TryLockError::Error)?;
    let deadline = Instant::now() + wait;
    while let Err(error) = file.try_lock() {
        if Instant::now() > deadline {
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Closing the file releases the lock. Keep the inode for other waiters.
    Ok(file)
}

// free_pool_call.py: def disable_for_day(machine, model_id, detail)
pub fn disable_for_day(
    machine: &Json,
    model: impl Into<PyStr>,
    detail: &Json,
    now: impl FnOnce() -> UnixNanos,
) -> Outcome<()> {
    disable_for_day_with(
        machine,
        model,
        detail,
        now,
        Duration::from_secs(15),
        |src, dst| fs::rename(src, dst),
    )
}

// free_pool_call.py: def disable_for_day(machine, model_id, detail)
pub fn disable_for_day_with(
    machine: &Json,
    model: impl Into<PyStr>,
    detail: &Json,
    now: impl FnOnce() -> UnixNanos,
    wait: Duration,
    replace: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Outcome<()> {
    let path = &path_of(pytext(at(machine, "disabled_file")))?;
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(Refused::input(
            "VALUEERROR",
            "open: embedded null character in path",
        ));
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.{}.tmp", std::process::id(), utc_now()));
    let tmp = PathBuf::from(tmp);
    let payer = || Refused::new("PAYER_REFUSED", EXIT_PAYER);
    let _lock = exclusive(path, wait).map_err(|_| payer())?;
    // Only a missing file or invalid contents can start a new object.
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return Err(payer()),
    };
    let text = std::str::from_utf8(&bytes).unwrap_or_default();
    let mut raw = match json::decode_with_message(text, json::LOADS, false) {
        Ok(v @ Json::Object(_)) => v,
        Err(("RECURSIONERROR", message)) => panic!("RecursionError: {message}"),
        _ => Json::object(vec![]),
    };
    // Waiting for the lock can cross UTC midnight after the receipt was written.
    let mut row = Json::object(vec![
        ("utc_day", s(utc_day(now()))),
        ("reason", s("billing.payer was not openai")),
    ]);
    update(&mut row, detail);
    raw.set(model_base(model), row);
    let options = json::Dumps {
        indent: Some(2),
        sort_keys: true,
        separators: json::INDENTED,
    };
    let result = fs::write(&tmp, json::dumps(&raw, options)).and_then(|_| replace(&tmp, path));
    let _ = fs::remove_file(tmp);
    result.map_err(|_| payer())
}

// free_pool_call.py: def credit_blocked(machine)
pub fn credit_blocked(machine: &Json) -> bool {
    let Ok(dir) = receipts(machine) else {
        return false;
    };
    get(
        &file_object(&dir.join(CREDIT_STATE_NAME)),
        "credit_exhausted",
    )
    .truthy()
}

// free_pool_call.py: def mark_credit_exhausted(machine, status)
pub fn mark_credit_exhausted(machine: &Json, status: &Json, now: UnixNanos) -> Outcome<()> {
    let dir = &receipts(machine)?;
    fs::create_dir_all(dir).map_err(|e| Refused::file(dir, e))?;
    let path = dir.join(CREDIT_STATE_NAME);
    let row = Json::object(vec![
        ("credit_exhausted", Bool(true)),
        ("at", Json::string(iso(now))),
        ("http_status", status.clone()),
    ]);
    fs::write(&path, json::dumps(&row, UNSORTED)).map_err(|e| Refused::file(&path, e))
}

// free_pool_call.py: def estimate_input(text, cfg)
pub fn estimate_input(t: &(impl json::text::Text + ?Sized), cfg: &Json) -> Outcome<i128> {
    let overhead = get(cfg, "limits")
        .get("request_overhead_tokens")
        .map_or(Ok(64), parsed_integer)?;
    let encoded =
        json::text::utf8_with_message(t).map_err(|(code, msg)| Refused::input(code, msg))?;
    Ok(encoded.len().div_ceil(3) as i128 + overhead)
}

// free_pool_call.py: def worst_cost(cfg, key, est_in, max_out)
pub fn worst_cost(cfg: &Json, key: impl Into<PyStr>, est_in: i128, max_out: i128) -> Outcome<f64> {
    let price = match at(at(cfg, "models"), &key.into()).get("price_usd_per_1m") {
        Some(value @ (Null | Bool(_) | Json::Integer(_) | Float(_))) => {
            return Err(Refused::input(
                "TYPEERROR",
                format!("cannot unpack non-iterable {} object", type_name(value)),
            ));
        }
        other => other.map(array),
    };
    let unit_cost = |value: &Json| {
        if matches!(value, Json::String(_)) {
            return Err(Refused::input(
                "TYPEERROR",
                "unsupported operand type(s) for /: 'str' and 'float'",
            ));
        }
        parsed_float(value)
    };
    let (a, b) = match price {
        Some([a, b]) => (unit_cost(a)?, unit_cost(b)?),
        Some(p) => {
            let message = if p.len() < 2 {
                format!("not enough values to unpack (expected 2, got {})", p.len())
            } else {
                "too many values to unpack (expected 2)".to_owned()
            };
            return Err(Refused::input("VALUEERROR", message));
        }
        None => (100.0, 100.0),
    };
    Ok(est_in as f64 * a / 1e6 + max_out as f64 * b / 1e6)
}

// free_pool_call.py: def candidates(cfg, kind=None, model=None)
pub fn candidates(
    cfg: &Json,
    kind: impl Into<PyStr>,
    model: impl Into<PyStr>,
) -> Outcome<Vec<PyStr>> {
    let kind = kind.into();
    if !kind.is_empty() {
        let order = at(cfg, "routes").get(&kind).ok_or_else(|| {
            Refused::new("KIND_REFUSED", EXIT_USAGE)
                .reason(PyStr::from("unknown task kind ") + &kind)
        })?;
        if items(get(cfg, "local_lanes_only")).contains(&s(&kind)) || !order.truthy() {
            return Err(Refused::new("LOCAL_LANES_ONLY", EXIT_BUDGET)
                .reason(kind + ": no free-pool model is trusted; use local lanes"));
        }
        return Ok(array(order).iter().map(pytext).cloned().collect());
    }
    let key = resolve_model(cfg, model)?;
    let fallback = items(get(get(cfg, "legacy_model_fallback"), &key));
    Ok(std::iter::once(key)
        .chain(fallback.iter().map(pytext).cloned())
        .collect())
}

// free_pool_call.py: def block_reason(cfg, key, req, state)
pub fn block_reason(
    cfg: &Json,
    key: impl Into<PyStr>,
    req: &Json,
    state: &Json,
    day: &str,
) -> Outcome<Option<PyStr>> {
    let key = key.into();
    let entry = at(at(cfg, "models"), &key);
    let group = pytext(at(entry, "group"));
    let groups = at(cfg, "groups");
    let g = at(groups, group);
    if let Some(reason) = hard_block_reason(cfg, entry.get("listed_id").map_or(&key, pytext)) {
        return Ok(Some(reason));
    }
    if items(get(cfg, "doc_status_blocked")).contains(get(entry, "doc_status")) {
        let status = get(entry, "doc_status");
        let label = status
            .as_pystr()
            .cloned()
            .unwrap_or_else(|| py_str(Some(status)).into());
        return Ok(Some(label + " per OpenAI docs"));
    }
    if get(g, "disabled").truthy() {
        let reason = g
            .get("disabled_reason")
            .map_or_else(|| "see config".into(), |v| pytext(v).clone());
        return Ok(Some(group.clone() + " disabled: " + &reason));
    }
    if !get(entry, "enabled").truthy() {
        return Ok(Some(
            entry
                .get("disabled_reason")
                .filter(|x| x.truthy())
                .map_or_else(|| "disabled in config".into(), |v| pytext(v).clone()),
        ));
    }
    let verified = get(entry, "verified_machines");
    if verified != &Null && !array(verified).contains(get(state, "machine_id")) {
        return Ok(Some(
            "not yet probed with payer=openai on this machine".into(),
        ));
    }
    if get(state, "disabled").contains_key(&key) {
        return Ok(Some(
            "disabled until 00:00 UTC after a payer other than openai".into(),
        ));
    }
    if get(entry, "requires_hard").truthy() && !get(req, "hard").truthy() {
        return Ok(Some("needs --hard".into()));
    }
    if items(get(cfg, "code_kinds")).contains(get(req, "kind"))
        && !get(entry, "code_trusted").truthy()
    {
        return Ok(Some(
            entry
                .get("code_trust_note")
                .filter(|x| x.truthy())
                .map_or_else(
                    || "not trusted for code until its probe passes".into(),
                    |v| pytext(v).clone(),
                ),
        ));
    }
    for pool in pools(cfg, group) {
        let bucket = at(groups, &pool);
        if items(get(bucket, "blocked_utc_days")).contains(&s(day)) {
            return Ok(Some(
                pool + " is blocked for " + day + " in free_pool_routing.json",
            ));
        }
        if get(bucket, "block_if_billed_today").truthy()
            && get(get(state, "billed"), &pool).truthy()
        {
            return Ok(Some(pool + " had a developer-billed call today"));
        }
    }
    size_or_budget_reason(cfg, key, req, state)
}

// free_pool_call.py: def size_or_budget_reason(cfg, key, req, state)
fn allowed(cfg: &Json, group: &PyStr, state: &Json, margin: f64) -> Outcome<i128> {
    let ceiling = at(get(at(cfg, "groups"), group), "fleet_ceiling");
    let share = at(state, "share");
    if [ceiling, share]
        .iter()
        .any(|v| matches!(v, Json::String(_)))
    {
        return Err(Refused::input(
            "TYPEERROR",
            "can't multiply sequence by non-int of type 'float'",
        ));
    }
    Ok((parsed_float(ceiling)? * parsed_float(share)? * (1.0 - margin)) as i128)
}

// free_pool_call.py: def size_or_budget_reason(cfg, key, req, state)
fn total(req: &Json) -> Outcome<i128> {
    Ok(parsed_integer(at(req, "est_in"))? + parsed_integer(at(req, "max_out"))?)
}

// free_pool_call.py: def size_or_budget_reason(cfg, key, req, state)
pub fn size_or_budget_reason(
    cfg: &Json,
    key: impl Into<PyStr>,
    req: &Json,
    state: &Json,
) -> Outcome<Option<PyStr>> {
    let key = key.into();
    let group = pytext(at(at(at(cfg, "models"), &key), "group"));
    let (max_total, max_output) = request_caps(cfg, &key)?;
    let max_out = parsed_integer(at(req, "max_out"))?;
    let total = total(req)?;
    if max_out > max_output {
        return Ok(Some(
            format!("--max-output {max_out} is over this model's free cap {max_output}").into(),
        ));
    }
    if total > max_total {
        return Ok(Some(
            format!("worst case {total} tokens is over this model's free request cap {max_total}")
                .into(),
        ));
    }
    let margin = get(cfg, "limits")
        .get("near_cap_margin")
        .map_or(Ok(0.05), parsed_float)?;
    for pool in pools(cfg, group) {
        let limit = allowed(cfg, &pool, state, margin)?;
        let used = match get(state, "used").get(&pool) {
            Some(v @ Json::Integer(_)) => int(v),
            Some(v) => PyInt::from_i128(parsed_integer(v)?),
            None => PyInt::from_i128(0),
        };
        let projected = used.add(&PyInt::from_i128(total));
        if projected > PyInt::from_i128(limit) {
            return Ok(Some(
                pool + format!(" would reach {projected} of this machine's {limit} (near cap)")
                    .as_str(),
            ));
        }
    }
    let cap = get(cfg, "limits")
        .get("run_cost_cap_usd")
        .map_or(Ok(1.0), parsed_float)?;
    if parsed_float(at(state, "spent_usd"))?
        + worst_cost(cfg, key, parsed_integer(at(req, "est_in"))?, max_out)?
        > cap
    {
        return Ok(Some(
            format!("worst-case cost would pass the ${cap:.2} run cap").into(),
        ));
    }
    Ok(None)
}

// free_pool_call.py: def plan(cfg, req, state)
pub fn plan(cfg: &Json, req: &Json, state: &Json, day: &str) -> Outcome<(PyStr, Json)> {
    let mut route = Vec::new();
    let mut order = candidates(cfg, field(req, "kind"), field(req, "model"))?;
    if get(req, "no_reroute").truthy() {
        order.truncate(1);
    }
    for key in order {
        if let Some(why) = block_reason(cfg, &key, req, state, day)? {
            route.push(Json::object(vec![
                ("model", s(&key)),
                ("skipped", Json::string(why)),
            ]));
        } else {
            route.push(Json::object(vec![
                ("model", s(&key)),
                ("chosen", Bool(true)),
            ]));
            return Ok((key, Array(route)));
        }
    }
    Err(Refused::new("BUDGET_REFUSED", EXIT_BUDGET)
        .reason("no free model fits this request")
        .with("route", Array(route)))
}

#[derive(Clone, Copy, Default)]
pub enum PrivateFile<'a> {
    #[default]
    Missing,
    Unreadable,
    InvalidPathType(&'static str),
    UnicodeDecodeError(&'a str),
    NoFollowRefused,
    Present {
        regular: bool,
        owner: bool,
        mode: u32,
        contents: &'a str,
    },
}

impl<'a> PrivateFile<'a> {
    // free_pool_call.py: def _free_pool_key(machine)
    pub fn from_setting(
        machine: &Json,
        field: &str,
        read: impl FnOnce(&str) -> Self,
    ) -> Option<Self> {
        match machine.get(field).filter(|v| v.truthy())? {
            Json::String(name) => name.as_str().map(read),
            value => Some(Self::InvalidPathType(type_name(value))),
        }
    }

    // free_pool_call.py: def _read_private_key_file(path)
    pub fn open_at(parent: &fs::File, name: &std::ffi::OsStr, storage: &'a mut String) -> Self {
        let mut file = match agiw_posix_sys::openat_read(parent, name, false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::Missing,
            Err(_) => return Self::NoFollowRefused,
        };
        let Ok(info) = file.metadata() else {
            return Self::Unreadable;
        };
        let present = |contents| Self::Present {
            regular: info.is_file(),
            owner: info.uid() == agiw_posix_sys::getuid(),
            mode: info.mode(),
            contents,
        };
        let metadata = present("");
        if read_private_key_file(metadata, false).is_err() {
            return metadata;
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return Self::Unreadable;
        }
        let contents = match utf8_decode(&bytes) {
            Ok(contents) => contents,
            Err(message) => {
                *storage = message;
                return Self::UnicodeDecodeError(storage);
            }
        };
        *storage = universal_newlines(&contents);
        present(storage)
    }
}

#[derive(Default)]
pub struct Credentials<'a> {
    pub free_key: &'a str,
    pub paid_present: bool,
    pub windows: bool,
    pub environment: PrivateFile<'a>,
    pub configured: PrivateFile<'a>,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Source {
    Free,
    EnvironmentFile,
    ConfiguredFile,
}

// free_pool_call.py: def _read_private_key_file(path)
pub fn read_private_key_file(file: PrivateFile<'_>, windows: bool) -> Outcome<&str> {
    let refuse = |reason| Err(Refused::new("KEY_FILE_REFUSED", EXIT_USAGE).reason(reason));
    match file {
        PrivateFile::Missing => Ok(""),
        PrivateFile::InvalidPathType(name) => Err(Refused::input(
            "TYPEERROR",
            format!("expected str, bytes or os.PathLike object, not {name}"),
        )),
        PrivateFile::UnicodeDecodeError(message) => {
            Err(Refused::input("UNICODEDECODEERROR", message))
        }
        PrivateFile::Unreadable | PrivateFile::NoFollowRefused => {
            refuse("the free-pool key file cannot be read")
        }
        PrivateFile::Present { regular: false, .. } => {
            refuse("the free-pool key file is not a regular file")
        }
        PrivateFile::Present { owner: false, .. } if !windows => {
            refuse("the free-pool key file belongs to another user")
        }
        PrivateFile::Present { mode, .. } if !windows && mode & 0o077 != 0 => {
            refuse("the free-pool key file is readable by other users")
        }
        PrivateFile::Present { contents, .. } => Ok(contents),
    }
}

// free_pool_call.py: def _read_env_file(path)
pub fn read_env_file(file: PrivateFile<'_>, windows: bool) -> Outcome<&str> {
    for line in splitlines(read_private_key_file(file, windows)?) {
        let mut t = strip(line);
        if let Some(plain) = t.strip_prefix("export ") {
            t = strip(plain)
        }
        if let Some((name, value)) = t.split_once('=') {
            if matches!(strip(name), "OPENAI_FREE_POOL_API_KEY" | "OPENAI_API_KEY") {
                let value = strip(value);
                return Ok(match value.as_bytes() {
                    [b'\'', .., b'\''] | [b'"', .., b'"'] => &value[1..value.len() - 1],
                    _ => value,
                });
            }
        }
    }
    Ok("")
}

pub const KEY_FD_ENV: &str = "OPENAI_FREE_POOL_KEY_FD";
const KEY_FD_LIMIT: usize = 4096;

// free_pool_call.py: def _read_inherited_key()
pub fn read_inherited_key() -> String {
    let Some(raw) = std::env::var_os(KEY_FD_ENV) else {
        return String::new();
    };
    std::env::remove_var(KEY_FD_ENV);
    let Ok(fd) = raw.to_string_lossy().trim().parse::<i32>() else {
        return String::new();
    };
    if fd < 3 || !agiw_posix_sys::fd_is_open(fd) {
        return String::new();
    }
    let Ok(data) = agiw_posix_sys::read_and_close(fd, KEY_FD_LIMIT) else {
        return String::new();
    };
    if data.is_empty() {
        return String::new();
    }
    match String::from_utf8(data) {
        Ok(text) => strip(&text).to_owned(),
        Err(_) => String::new(),
    }
}

// free_pool_call.py: def _free_pool_key(machine)
pub fn free_pool_key<'a>(input: &Credentials<'a>) -> Outcome<Option<(Source, &'a str)>> {
    let free = strip(input.free_key);
    if !free.is_empty() {
        return Ok(Some((Source::Free, free)));
    }
    let environment = read_env_file(input.environment, input.windows)?;
    if !environment.is_empty() {
        return Ok(Some((Source::EnvironmentFile, environment)));
    }
    let configured = strip(read_private_key_file(input.configured, input.windows)?);
    Ok((!configured.is_empty()).then_some((Source::ConfiguredFile, configured)))
}

// free_pool_call.py: def load_api_key(machine=None)
pub fn load_api_key<'a>(input: &Credentials<'a>) -> Outcome<Option<(Source, &'a str)>> {
    let source = free_pool_key(input)?;
    if source.is_none() && input.paid_present {
        return Err(Refused::new("PAID_KEY_REFUSED",EXIT_USAGE).reason("no free-pool key found; OPENAI_API_KEY is the paid key and the free pool lane never uses it"));
    }
    Ok(source)
}

// free_pool_call.py: def redirect_request(self, req, fp, code, msg, headers, newurl)
pub fn redirect_request() -> Option<()> {
    None
}

// free_pool_call.py: def _credit_error(status, body)
pub fn credit_error(status: u16, body: &Json) -> bool {
    let err = get(body, "error");
    let t = ["code", "type", "message"]
        .map(|k| string_or_empty(get(err, k)))
        .join(" ")
        .to_lowercase();
    status == 402
        || ["insufficient_quota", "billing", "credit"]
            .iter()
            .any(|term| t.contains(term))
}

pub struct Post<'a> {
    pub endpoint: &'static str,
    pub headers: Json,
    pub source: Source,
    pub body: &'a str,
    pub timeout: f64,
    pub follow_redirects: bool,
}

pub enum Reply {
    Success(Vec<u8>),
    Http(u16, Vec<u8>),
    Timeout,
    Network,
}

pub trait Runtime {
    // free_pool_call.py: def utc_now()
    fn now(&self) -> UnixNanos {
        utc_now()
    }

    // free_pool_call.py: def _reserve(cfg, machine, req)
    fn pid(&self) -> u32 {
        std::process::id()
    }

    // free_pool_call.py: def _free_pool_key(machine)
    fn credentials(&self, machine: &Json) -> Credentials<'_>;

    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    fn send(&mut self, request: Post<'_>) -> Reply;
}

// CPython 3.13, Lib/http/client.py: def putheader(self, header, *values)
fn check_header(name: &PyStr, value: &Json) -> Outcome<()> {
    // Refused is visible to library callers, including through Debug.
    let authorization = name
        .as_str()
        .is_some_and(|name| name.eq_ignore_ascii_case("Authorization"));
    const INVALID_AUTH: &str = "Invalid header value";
    let text = match value {
        Json::String(text) => text,
        Json::Integer(_) | Bool(_) => return Ok(()),
        _ => panic!(
            "TYPEERROR: expected string or bytes-like object, got '{}'",
            type_name(value)
        ),
    };
    let mut bytes = Vec::with_capacity(text.len());
    let mut chars = json::text::codepoints(text);
    while let Some(c) = chars.next() {
        let Ok(byte) = u8::try_from(c) else {
            if authorization {
                return Err(Refused::input("UNICODEENCODEERROR", INVALID_AUTH));
            }
            let start = bytes.len();
            let end = start + chars.take_while(|ch| *ch > 0xff).count();
            let at = if end > start {
                format!("characters in position {start}-{end}")
            } else if c <= 0xffff {
                format!("character '\\u{c:04x}' in position {start}")
            } else {
                format!("character '\\U{c:08x}' in position {start}")
            };
            return Err(Refused::input(
                "UNICODEENCODEERROR",
                format!("'latin-1' codec can't encode {at}: ordinal not in range(256)"),
            ));
        };
        bytes.push(byte);
    }
    if illegal_header_value(&bytes) {
        if authorization {
            return Err(Refused::input("VALUEERROR", INVALID_AUTH));
        }
        let mut message = String::from("Invalid header value b");
        for c in repr(text).chars() {
            if c.is_ascii() {
                message.push(c);
            } else {
                message.push_str(&format!("\\x{:02x}", c as u32));
            }
        }
        return Err(Refused::input("VALUEERROR", message));
    }
    Ok(())
}

// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
pub fn post(
    machine: &Json,
    model: impl Into<PyStr>,
    prompt: impl Into<PyStr>,
    max_out: i128,
    timeout: f64,
    effort: &Json,
    runtime: &mut impl Runtime,
) -> Outcome<Json> {
    let (source, key) = load_api_key(&runtime.credentials(machine))?
        .ok_or_else(|| Refused::new("KEY_UNAVAILABLE", EXIT_USAGE))?;
    let mut headers = Json::object(vec![
        ("Authorization", Json::string(format!("Bearer {key}"))),
        ("Content-Type", s("application/json")),
    ]);
    for (key, name) in [
        ("openai_project", "OpenAI-Project"),
        ("openai_org", "OpenAI-Organization"),
    ] {
        if get(machine, key).truthy() {
            headers.set(name, at(machine, key).clone())
        }
    }
    let mut payload = Json::object(vec![
        ("model", s(model)),
        ("input", s(prompt)),
        ("max_output_tokens", Json::integer(max_out)),
        ("store", Bool(false)),
    ]);
    if effort.truthy() {
        payload.set("reasoning", Json::object(vec![("effort", effort.clone())]))
    }
    let body = json::dumps(&payload, UNSORTED);
    let decode = |bytes: &[u8]| match json_bytes::decode_with_message(bytes, json::LOADS) {
        Err(("RECURSIONERROR", message)) => panic!("RecursionError: {message}"),
        result => result,
    };
    for (name, value) in pairs(&headers) {
        check_header(name, value)?;
    }
    match runtime.send(Post {
        endpoint: ENDPOINT,
        headers,
        source,
        body: &body,
        timeout,
        follow_redirects: redirect_request().is_some(),
    }) {
        Reply::Success(raw) => {
            let bytes = &raw[..raw.len().min(8 * 1024 * 1024)];
            decode(bytes).map_err(|(code, message)| Refused::input(code, message))
        }
        Reply::Http(status, raw) => {
            let bytes = if raw.is_empty() {
                b"{}"
            } else {
                &raw[..raw.len().min(65536)]
            };
            let parsed = match decode(bytes) {
                Ok(body) => body,
                Err(("VALUEERROR" | "JSONDECODEERROR" | "UNICODEDECODEERROR", _)) => {
                    Json::object(vec![])
                }
                Err((code, message)) => panic!("{code}: {message}"),
            };
            let http_status = Json::integer(status.into());
            if credit_error(status, &parsed) {
                return Err(
                    Refused::new("CREDIT_EXHAUSTED", EXIT_CREDIT).with("http_status", http_status)
                );
            }
            let code = string_or_empty(get(get(&parsed, "error"), "code"));
            let code = if (1..=40).contains(&code.len())
                && code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            {
                &code
            } else {
                "unknown"
            };
            Err(Refused::new("API_ERROR", EXIT_API)
                .with("http_status", http_status)
                .with("error_code", s(code)))
        }
        Reply::Timeout => Err(Refused::new("CLIENT_TIMEOUT", EXIT_TIMEOUT)),
        Reply::Network => Err(Refused::new("NETWORK_ERROR", EXIT_API)),
    }
}

// free_pool_call.py: def output_text(data)
pub fn output_text(data: &Json) -> PyStr {
    items(get(data, "output"))
        .iter()
        .flat_map(|item| items(get(item, "content")))
        .filter(|chunk| matches!(get(chunk, "type").as_str(), Some("output_text" | "text")))
        .fold(PyStr::new(), |mut output, chunk| {
            match get(chunk, "text") {
                Json::String(s) => output.append(s),
                value => output.push_str(&string_or_empty(value)),
            }
            output
        })
}

// free_pool_call.py: def _base_row(cfg, machine, req, key)
pub fn base_row(
    cfg: &Json,
    machine: &Json,
    req: &Json,
    key: impl Into<PyStr>,
    now: UnixNanos,
) -> Json {
    let key = &key.into();
    let entry = at(at(cfg, "models"), key);
    Json::object(vec![
        ("at", Json::string(iso(now))),
        ("utc_day", Json::string(utc_day(now))),
        ("machine_id", at(machine, "machine_id").clone()),
        ("source", at(req, "source").clone()),
        ("lane", at(req, "lane").clone()),
        ("task_kind", at(req, "kind").clone()),
        ("project", at(req, "project").clone()),
        ("model", s(key)),
        (
            "request_id_model",
            entry.get("request_id").cloned().unwrap_or_else(|| s(key)),
        ),
        (
            "listed_id",
            entry.get("listed_id").cloned().unwrap_or_else(|| s(key)),
        ),
        ("group", at(entry, "group").clone()),
        ("prompt_sha256", at(req, "prompt_sha256").clone()),
        ("via", s("free_pool_call.py")),
        ("config_version", get(cfg, "version").clone()),
    ])
}

// free_pool_call.py: def _reserve(cfg, machine, req)
fn current_plan(cfg: &Json, machine: &Json, req: &Json, day: &str) -> Outcome<(PyStr, Json)> {
    let (used, billed) = usage_today(cfg, machine, day)?;
    let state = Json::object(vec![
        ("machine_id", at(machine, "machine_id").clone()),
        ("used", used),
        ("billed", billed),
        ("share", at(machine, "share").clone()),
        ("disabled", load_disabled(machine, day)),
        ("spent_usd", Float(0.0)),
    ]);
    plan(cfg, req, &state, day)
}

pub struct Reservation {
    pub key: PyStr,
    pub route: Json,
    pub id: String,
}

// free_pool_call.py: def _reserve(cfg, machine, req)
pub fn reserve(
    cfg: &Json,
    machine: &Json,
    req: &Json,
    runtime: &impl Runtime,
) -> Outcome<Reservation> {
    let _lock = Lock::acquire(
        &receipts(machine)?,
        Duration::from_secs(15),
        Duration::from_secs(120),
    )?;
    let (key, route) = current_plan(cfg, machine, req, &utc_day(runtime.now()))?;
    screen_receipt_fields(machine, req)?;
    let mut row = base_row(cfg, machine, req, &key, runtime.now());
    let nonce = format!("{}{}{}", text(at(&row, "at")), runtime.now(), runtime.pid());
    let id = sha256::hexdigest(nonce.as_bytes())[..20].to_owned();
    row.set("kind", s("reservation"));
    row.set("reservation_id", s(&id));
    row.set("est_tokens", Json::integer(total(req)?));
    append(&receipts(machine)?.join(LEDGER_NAME), &row)?;
    Ok(Reservation { key, route, id })
}

// free_pool_call.py: def _finish(cfg, machine, req, key, reservation_id, **fields)
pub fn finish(
    cfg: &Json,
    machine: &Json,
    req: &Json,
    reservation: &Reservation,
    fields: &Json,
    now: UnixNanos,
) -> Outcome<Json> {
    screen_receipt_fields(machine, req)?;
    let mut row = base_row(cfg, machine, req, &reservation.key, now);
    row.set("kind", s("usage"));
    row.set("reservation_id", s(&reservation.id));
    update(&mut row, fields);
    append(&receipts(machine)?.join(LEDGER_NAME), &row)?;
    Ok(row)
}

// free_pool_call.py: def _served_ok(entry, served)
pub fn served_ok(entry: &Json, served: impl Into<PyStr>) -> bool {
    let id = field(entry, "listed_id");
    let mid = served.into().to_lowercase();
    mid == id || listed(entry, &mid) || (date_suffix(&id).is_none() && model_base(&mid) == id)
}

// free_pool_call.py: def call(cfg, machine, req)
pub fn call(
    cfg: &Json,
    machine: &Json,
    req: &Json,
    runtime: &mut impl Runtime,
) -> Outcome<(u8, Json)> {
    if credit_blocked(machine) {
        return Err(Refused::new("CREDIT_EXHAUSTED", EXIT_CREDIT)
            .reason("credit state file is set; clear it after checking"));
    }
    let reservation = reserve(cfg, machine, req, runtime)?;
    let entry = at(at(cfg, "models"), &reservation.key);
    let model = entry.get("request_id").map_or(&reservation.key, pytext);
    match post(
        machine,
        model,
        pytext(at(req, "prompt")),
        parsed_integer(at(req, "max_out"))?,
        parsed_float(at(req, "timeout"))?,
        get(entry, "reasoning_effort"),
        runtime,
    ) {
        Err(mut e) if e.class == "REFUSED" => {
            let billed = e.exit_code == EXIT_TIMEOUT;
            let fields = Json::object(vec![
                (
                    "total_tokens",
                    Json::integer(if billed { total(req)? } else { 0 }),
                ),
                ("outcome", s(e.code)),
                ("possibly_billed", Bool(billed)),
            ]);
            finish(cfg, machine, req, &reservation, &fields, runtime.now())?;
            if e.exit_code == EXIT_CREDIT {
                mark_credit_exhausted(machine, get(&e.detail, "http_status"), runtime.now())?;
            }
            e.detail.set("route", reservation.route);
            Err(e)
        }
        Err(e) => Err(e),
        Ok(data) => record_response(cfg, machine, req, reservation, &data, || runtime.now()),
    }
}

// free_pool_call.py: def _record_response(cfg, machine, req, key, reservation_id, route, data)
pub fn record_response(
    cfg: &Json,
    machine: &Json,
    req: &Json,
    reservation: Reservation,
    data: &Json,
    now: impl Fn() -> UnixNanos,
) -> Outcome<(u8, Json)> {
    let key = &reservation.key;
    let entry = at(at(cfg, "models"), key);
    let dict = |k| match get(data, k) {
        v @ Json::Object(_) => v.clone(),
        _ => Json::object(vec![]),
    };
    let usage = dict("usage");
    let billing = drop_secret(dict("billing"));
    let payer = drop_secret(get(&billing, "payer").clone());
    let resolved = drop_secret(get(data, "model").clone());
    let response_id = drop_secret(get(data, "id").clone());
    let service_tier = drop_secret(get(data, "service_tier").clone());
    let count = match get(&usage, "total_tokens") {
        v @ (Json::Integer(_) | Bool(_)) => v.clone(),
        _ => Json::integer(total(req)?),
    };
    let served = served_ok(entry, field(data, "model"));
    let incomplete = field(data, "status") == "incomplete";
    let fields = Json::object(vec![
        ("resolved", resolved.clone()),
        ("response_id", response_id.clone()),
        ("total_tokens", count),
        ("input_tokens", get(&usage, "input_tokens").clone()),
        ("output_tokens", get(&usage, "output_tokens").clone()),
        ("payer", payer.clone()),
        ("service_tier", service_tier.clone()),
        ("served_model_ok", Bool(served)),
        (
            "outcome",
            s(if incomplete {
                "INCOMPLETE"
            } else {
                "COMPLETED"
            }),
        ),
    ]);
    let row = finish(cfg, machine, req, &reservation, &fields, now())?;
    let output = output_text(data);
    let mut result = Json::object(vec![
        ("status", s("ok")),
        ("model", resolved),
        ("model_key", s(key)),
        (
            "requested_model",
            entry.get("request_id").cloned().unwrap_or_else(|| s(key)),
        ),
        ("response_id", response_id.clone()),
        ("usage", usage),
        ("payer", payer.clone()),
        ("billing", billing),
        ("route", reservation.route),
        ("receipt", row),
        ("output_text", Json::String(output.clone())),
    ]);
    if !served || payer != s("openai") {
        let reason = if payer == s("openai") {
            "unlisted-snapshot".into()
        } else {
            payer
                .as_pystr()
                .cloned()
                .unwrap_or_else(|| py_str(Some(&payer)).into())
        };
        append(
            &receipts(machine)?.join(CREDIT_LEDGER_NAME),
            at(&result, "receipt"),
        )?;
        let detail = Json::object(vec![
            ("response_id", response_id),
            ("source", at(req, "source").clone()),
            ("lane", at(req, "lane").clone()),
        ]);
        disable_for_day(machine, key, &detail, now)?;
        result.set("status", s("payer_refused"));
        result.set(
            "guard",
            Json::string(
                PyStr::from("billing.payer=")
                    + &reason
                    + ": "
                    + key
                    + " disabled until 00:00 UTC; stop this run",
            ),
        );
        return Ok((EXIT_PAYER, result));
    }
    if incomplete || output.strip().is_empty() {
        result.set("status", s(if incomplete { "incomplete" } else { "empty" }));
        return Ok((EXIT_EMPTY, result));
    }
    Ok((0, result))
}

#[derive(Debug, PartialEq)]
pub struct Exit {
    pub code: u8,
    pub stdout: PyStr,
    pub stderr: String,
}

// free_pool_call.py: def check_model(m, disabled)
pub fn check_model(cfg: &Json, m: &str, disabled: &Json) -> Option<Exit> {
    let refused = |why: PyStr| {
        let body = Json::object(vec![("refused", s(m)), ("reason", s(why))]);
        Some(Exit {
            code: EXIT_MODEL,
            stdout: (json::dumps(&body, UNSORTED) + "\n").into(),
            stderr: String::new(),
        })
    };
    let key = match resolve_model(cfg, m) {
        Ok(k) => k,
        Err(e) => return refused(field(&e.detail, "reason")),
    };
    let entry = at(at(cfg, "models"), &key);
    if !matches!(
        get(entry, "group").as_str(),
        Some("official_1M" | "official_10M")
    ) {
        return refused(
            "empirical model: only free_pool_call.py's per-request size guard may send it".into(),
        );
    }
    if items(get(cfg, "doc_status_blocked")).contains(get(entry, "doc_status"))
        || !get(entry, "enabled").truthy()
    {
        return refused("disabled in free_pool_routing.json".into());
    }
    let blocked = match disabled {
        Json::Object(entries) => entries.iter().any(|(k, _)| model_base(k) == model_base(m)),
        _ => items(disabled)
            .iter()
            .any(|k| model_base(pytext(k)) == model_base(m)),
    };
    if blocked {
        return refused("disabled after developer billing".into());
    }
    None
}

// free_pool_call.py: def error(self, message)
fn usage(message: &str) -> Exit {
    Exit {
        code: EXIT_USAGE,
        stdout: PyStr::new(),
        stderr: format!("free_pool_call: {message}\n"),
    }
}

// free_pool_call.py: def load_routing_kinds()
pub fn load_routing_kinds(path: &Path) -> Vec<PyStr> {
    let Ok(cfg) = load_task_json(Some(path)) else {
        return vec![];
    };
    if !["groups", "models", "routes"]
        .iter()
        .all(|k| cfg.contains_key(k))
        || pairs(at(&cfg, "models"))
            .iter()
            .any(|(_, v)| !v.contains_key("group"))
        || load_routing(path).is_err()
    {
        return vec![];
    }
    pairs(at(&cfg, "routes"))
        .iter()
        .map(|(k, _)| k.clone())
        .collect()
}

// free_pool_call.py: def parse_args(argv)
fn parser(prog: &str) -> ArgumentParser {
    let mut p = ArgumentParser::new(
        prog,
        Some("Guarded free-pool caller (see module docstring)."),
    );
    let help = |t: &str| Help::Text(t.to_owned());
    let arg = p.add_argument(&["prompt_path"], Kind::Store);
    arg.required = false;
    arg.help = help("prompt file (same as --prompt-file)");
    p.add_argument(&["--prompt-file"], Kind::Store);
    p.add_argument(&["--prompt"], Kind::Store);
    let attach = p.add_argument(&["--file"], Kind::Append);
    attach.default = Some(argparse::Value::List(Vec::new()));
    attach.help = help("attach a reviewed code/spec file");
    p.add_argument(&["--kind"], Kind::Store);
    p.add_argument(&["--model"], Kind::Store).help =
        help("legacy: request a model; reroutes through legacy_model_fallback");
    for (name, desc) in [
        (
            "--source",
            "required for real calls, e.g. code, spec, public, claude-code",
        ),
        (
            "--lane",
            "required for real calls, e.g. m5-free-pool or agiw-free-pool-lane",
        ),
        ("--project", ""),
        ("--existing-public", ""),
        ("--destined-public", ""),
    ] {
        let a = p.add_argument(&[name], Kind::Store);
        a.default = Some(argparse::Value::Str(PyStr::new()));
        if !desc.is_empty() {
            a.help = help(desc);
        }
    }
    p.add_argument(&["--security"], Kind::StoreTrue);
    p.add_argument(&["--hard"], Kind::StoreTrue);
    p.add_argument(&["--max-output"], Kind::Store).type_func = Type::Int;
    let timeout = p.add_argument(&["--timeout"], Kind::Store);
    timeout.type_func = Type::Float;
    timeout.default = Some(argparse::Value::Float(120.0));
    p.add_argument(&["--no-reroute"], Kind::StoreTrue);
    p.add_argument(&["--dry-run"], Kind::StoreTrue).help = help("gate and plan only; no network");
    p.add_argument(&["--precheck-only"], Kind::StoreTrue).help =
        help("print the chosen model; no network");
    p.add_argument(&["--budget-only"], Kind::StoreTrue).help =
        help("print today's usage per group");
    p.add_argument(&["--est-tokens"], Kind::Store).type_func = Type::Int;
    p.add_argument(&["--record"], Kind::Store);
    p.add_argument(&["--json"], Kind::StoreTrue);
    p.add_argument(&["--task-json"], Kind::Store).default =
        Some(argparse::Value::Str(PyStr::new()));
    p.add_argument(&["--routing"], Kind::Store);
    p.add_argument(&["--machine-config"], Kind::Store);
    for name in ["--private", "--strict-free", "--opt-in-astra"] {
        p.add_argument(&[name], Kind::StoreTrue).help =
            help("accepted for compatibility; no effect");
    }
    for name in [
        "--repo",
        "--org",
        "--project-id",
        "--openai-project",
        "--budget-config",
    ] {
        let arg = p.add_argument(&[name], Kind::Store);
        arg.default = Some(argparse::Value::Str(PyStr::new()));
        arg.help = help(if name == "--repo" {
            "OWNER/REPO; the repo name selects one of the four projects"
        } else {
            "accepted for compatibility; ignored"
        });
    }
    p
}

// free_pool_call.py: def parse_args(argv)
fn argument(value: argparse::Value) -> Json {
    match value {
        argparse::Value::None => Null,
        argparse::Value::Bool(b) => Bool(b),
        argparse::Value::Int(v) => Json::Integer(v.lexeme()),
        argparse::Value::Float(x) => Float(x),
        argparse::Value::Str(t) => Json::string(t),
        argparse::Value::List(v) => Array(v.into_iter().map(argument).collect()),
    }
}

// free_pool_call.py: def parse_args(argv)
fn options(argv: &[impl AsRef<OsStr>]) -> Vec<PyStr> {
    let mut args = Vec::new();
    let mut words = argv.iter().map(|arg| fsdecode(arg.as_ref()));
    while let Some(word) = words.next() {
        let opt = word.split('=').next().unwrap_or_default();
        if word == "--" {
            args.push(word);
            args.extend(words);
            break;
        }
        if opt.len() >= 5 && opt.as_str().is_some_and(|t| "--record".starts_with(t)) {
            let values: Vec<_> = words.by_ref().take(2).map(s).collect();
            if word != opt || values.len() != 2 || values.contains(&s("--")) {
                args.push("--record".into());
                break;
            }
            args.push(
                format!(
                    "--record={}",
                    json::dumps(&Array(values), json::DUMPS_COMPACT)
                )
                .into(),
            );
        } else {
            args.push(word);
        }
    }
    args
}

// free_pool_call.py: def parse_args(argv)
pub fn parse_args(
    argv: &[impl AsRef<OsStr>],
    prog: &str,
    columns: Option<&str>,
    kinds: &[PyStr],
) -> Result<Json, Exit> {
    let mut p = parser(prog);
    match p.parse_py_args(&options(argv), columns) {
        argparse::Parsed::Namespace(ns) => {
            let mut args = Json::Object(
                ns.into_iter()
                    .map(|(k, v)| (k.into(), argument(v)))
                    .collect(),
            );
            if get(&args, "record").truthy() {
                args.set(
                    "record",
                    parse(text(at(&args, "record"))).expect("record pair"),
                )
            }
            Ok(args)
        }
        argparse::Parsed::Exit { code, stderr, .. } if code == EXIT_USAGE => {
            let marker = format!("{prog}: error: ");
            let message = stderr
                .split_once(&marker)
                .unwrap()
                .1
                .strip_suffix('\n')
                .unwrap();
            Err(usage(match message {
                "argument --record: expected one argument" => {
                    "argument --record: expected 2 arguments"
                }
                _ => message,
            }))
        }
        argparse::Parsed::Exit { code, stderr, .. } => {
            let mut kinds = kinds.to_vec();
            kinds.sort();
            for action in &mut p.actions {
                match action.dest.as_str() {
                    "record" => action.dest = "MODEL TOKENS".into(),
                    "existing_public" => action.dest = "OWNER/REPO".into(),
                    "destined_public" => action.dest = "TARGET".into(),
                    _ => (),
                }
            }
            let width = argparse::terminal_columns(columns);
            Err(Exit {
                code,
                stdout: p.format_help_text(
                    width,
                    Some((
                        "kind",
                        PyStr::from("task kind: ") + &PyStr::join(&kinds, ", "),
                    )),
                ),
                stderr,
            })
        }
    }
}

// free_pool_call.py: def _write(obj)
pub fn write(obj: &Json) -> String {
    json::dumps(obj, json::DUMPS_DEFAULT_SORTED) + "\n"
}

// free_pool_call.py: def _read_prompt(args)
fn path_of(path: &PyStr) -> Outcome<PathBuf> {
    crate::python_str::fsencode_with_message(path)
        .map(PathBuf::from)
        .map_err(|(code, message)| Refused::input(code, message))
}

// free_pool_call.py: def _read_prompt(args)
pub fn read_prompt(args: &Json) -> Outcome<(Vec<&PyStr>, PyStr)> {
    let mut names = Vec::new();
    let mut chunks = Vec::new();
    if let Some(path) = ["prompt_file", "prompt_path"]
        .iter()
        .filter_map(|k| get(args, k).as_pystr())
        .find(|p| !p.is_empty())
    {
        names.push(path);
        chunks.push(read_text(&path_of(path)?)?.into());
    } else if let Json::String(prompt) = get(args, "prompt") {
        chunks.push(prompt.clone());
    }
    for path in items(get(args, "file")).iter().map(pytext) {
        names.push(path);
        let normalized = posix_path::pure_text(path);
        let basename = normalized.split('/').next_back().expect("component");
        chunks.push(
            PyStr::from("--- ")
                + &basename
                + " ---\n"
                + read_text(&path_of(&normalized)?)?.as_str(),
        );
    }
    Ok((names, PyStr::join(&chunks, "\n\n")))
}

// free_pool_call.py: def _budget_report(cfg, machine)
pub fn budget_report(cfg: &Json, machine: &Json, day: &str) -> Outcome<Json> {
    let (used, billed) = match usage_today(cfg, machine, day) {
        Ok(usage) => usage,
        Err(e) if e.code == "BUDGET_UNAVAILABLE" => (Null, Null),
        Err(e) => return Err(e),
    };
    let margin = get(cfg, "limits")
        .get("near_cap_margin")
        .map_or(Ok(0.05), parsed_float)?;
    let mut groups = Json::object(vec![]);
    for (name, _) in pairs(at(cfg, "groups")) {
        let (count, models) = if used == Null {
            (Null, Null)
        } else {
            let charged: BTreeSet<_> = items(get(&billed, name)).iter().map(pytext).collect();
            (
                used.get(name).cloned().unwrap_or_else(|| Json::integer(0)),
                Array(charged.into_iter().map(s).collect()),
            )
        };
        groups.set(
            name,
            Json::object(vec![
                ("used", count),
                (
                    "allowed",
                    Json::integer(allowed(cfg, name, machine, margin)?),
                ),
                ("billed_models_today", models),
            ]),
        );
    }
    let mut report = Json::object(vec![
        ("utc_day", s(day)),
        ("machine_id", at(machine, "machine_id").clone()),
        ("share", at(machine, "share").clone()),
        ("groups", groups),
    ]);
    if used == Null {
        report.set("error", s("BUDGET_UNAVAILABLE"));
    }
    Ok(report)
}

// free_pool_call.py: def _record_external(cfg, machine, args)
pub fn record_external(cfg: &Json, machine: &Json, args: &Json, now: UnixNanos) -> Outcome<Json> {
    let record = array(at(args, "record"));
    let key = resolve_model(cfg, pytext(&record[0]))?;
    let count = match &record[1] {
        Json::String(text) => {
            let (negative, digits) = text
                .as_str()
                .and_then(crate::python_str::int_digits)
                .ok_or_else(|| {
                    Refused::input(
                        "VALUEERROR",
                        format!("invalid literal for int() with base 10: {}", repr(text)),
                    )
                })?;
            Json::Integer(PyInt::from_digits(negative, &digits).lexeme())
        }
        value @ Json::Integer(_) => value.clone(),
        value => Json::integer(parsed_integer(value)?),
    };
    let label = |k| {
        args.get(k)
            .filter(|v| v.truthy())
            .cloned()
            .unwrap_or_else(|| s("external-record"))
    };
    let source = label("source");
    let lane = label("lane");
    screen_receipt_text(get(machine, "machine_id"))?;
    screen_receipt_text(&source)?;
    screen_receipt_text(&lane)?;
    let id = sha256::hexdigest(now.to_string().as_bytes());
    let row = Json::object(vec![
        ("kind", s("usage")),
        ("at", Json::string(iso(now))),
        ("utc_day", Json::string(utc_day(now))),
        ("machine_id", at(machine, "machine_id").clone()),
        ("model", s(&key)),
        ("group", at(at(at(cfg, "models"), &key), "group").clone()),
        ("total_tokens", count.clone()),
        ("source", source),
        ("lane", lane),
        ("entry_id", s(&id[..16])),
        ("possibly_billed", Bool(true)),
    ]);
    append(&receipts(machine)?.join(LEDGER_NAME), &row)?;
    Ok(Json::object(vec![("recorded", count), ("model", s(&key))]))
}

// free_pool_call.py: def _request(cfg, args, text, meta)
pub fn request(
    cfg: &Json,
    args: &Json,
    prompt: &(impl json::text::Text + ?Sized),
    meta: &Json,
) -> Outcome<Json> {
    let limits = get(cfg, "limits");
    let max_out = match get(args, "max_output") {
        Null => limits
            .get("default_max_output")
            .map_or(Ok(1000), parsed_integer)?,
        v => parsed_integer(v)?,
    };
    if max_out <= 0
        || max_out
            > limits
                .get("max_output_ceiling")
                .map_or(Ok(16000), parsed_integer)?
    {
        return Err(Refused::new("MAX_OUTPUT_REFUSED", EXIT_USAGE));
    }
    let est_in = if json::text::codepoints(prompt).next().is_none() {
        (args
            .get("est_tokens")
            .filter(|v| v.truthy())
            .map_or(Ok(0), parsed_integer)?
            - max_out)
            .max(0)
    } else {
        estimate_input(prompt, cfg)?
    };
    let prompt =
        json::text::utf8_with_message(prompt).map_err(|(code, msg)| Refused::input(code, msg))?;
    let tag = |k| {
        let value = field(args, k).strip();
        if value.is_empty() {
            Null
        } else {
            s(value)
        }
    };
    let repo_project = |name: &PyStr| {
        let repo = name.strip();
        let part = repo.split('/').next_back()?;
        let component = part.split('\\').next_back()?;
        component.as_str().and_then(canon_project)
    };
    let public = ["existing_public", "destined_public"]
        .into_iter()
        .find_map(|k| get(args, k).as_pystr().filter(|v| !v.is_empty()));
    let project = get(meta, "project")
        .as_str()
        .and_then(canon_project)
        .or_else(|| get(args, "repo").as_pystr().and_then(repo_project))
        .or_else(|| public.and_then(repo_project))
        .map_or(Null, s);
    Ok(Json::object(vec![
        ("kind", get(args, "kind").clone()),
        ("model", get(args, "model").clone()),
        ("hard", Bool(get(args, "hard").truthy())),
        ("no_reroute", Bool(get(args, "no_reroute").truthy())),
        ("source", tag("source")),
        ("lane", tag("lane")),
        ("project", project),
        ("prompt", s(prompt)),
        (
            "prompt_sha256",
            Json::string(sha256::hexdigest(prompt.as_bytes())),
        ),
        ("est_in", Json::integer(est_in)),
        ("max_out", Json::integer(max_out)),
        ("timeout", at(args, "timeout").clone()),
    ]))
}

// free_pool_call.py: def _check_real_call(args, req)
pub fn check_real_call(args: &Json, req: &Json) -> Outcome<()> {
    if !get(req, "source").truthy() || !get(req, "lane").truthy() {
        return Err(Refused::new("TAGS_REQUIRED", EXIT_USAGE)
            .reason("--source and --lane are required on real calls"));
    }
    if !get(req, "project").truthy() {
        return Err(Refused::new("PROJECT_REFUSED", EXIT_GATE)
            .reason("--project must be nisi, jaryo, opos or agiw-suite"));
    }
    if field(req, "prompt").strip().is_empty() {
        return Err(Refused::new("EMPTY_REFUSED", EXIT_GATE));
    }
    let timeout = parsed_float(at(args, "timeout"))?;
    if !(0.0 < timeout && timeout < 3600.0) {
        return Err(Refused::new("TIMEOUT_REFUSED", EXIT_USAGE));
    }
    Ok(())
}

// free_pool_call.py: def _offline(cfg, machine, args, req)
pub fn offline(cfg: &Json, machine: &Json, args: &Json, req: &Json, day: &str) -> Outcome<String> {
    let (key, route) = current_plan(cfg, machine, req, day)?;
    if get(args, "precheck_only").truthy() && !get(args, "json").truthy() {
        return Ok(json::text::utf8_with_message(&key)
            .map_err(|(code, msg)| Refused::input(code, msg))?
            .to_string()
            + "\n");
    }
    Ok(write(&Json::object(vec![
        ("precheck", s("pass")),
        ("model", s(&key)),
        ("route", route),
        ("est_tokens", Json::integer(total(req)?)),
    ])))
}

pub struct Settings<'a> {
    pub prog: &'a str,
    pub columns: Option<&'a str>,
    pub here: &'a str,
    pub home: Option<&'a Path>,
    pub routing: &'a Path,
    pub machine: &'a Path,
}

// free_pool_call.py: def run(argv=None)
pub fn run(mut args: Json, settings: &Settings<'_>, runtime: &mut impl Runtime) -> Outcome<Exit> {
    let path = |name, default: &Path| {
        args.get(name)
            .filter(|v| v.truthy())
            .map_or_else(|| Ok(default.to_owned()), |v| path_of(pytext(v)))
    };
    let cfg = load_routing(&path("routing", settings.routing)?)?;
    let machine = load_machine(
        &cfg,
        &path("machine_config", settings.machine)?,
        settings.here,
        settings.home,
    )?;
    let ok = |stdout: String| Exit {
        code: 0,
        stdout: stdout.into(),
        stderr: String::new(),
    };
    if get(&args, "budget_only").truthy() {
        let report = budget_report(&cfg, &machine, &utc_day(runtime.now()))?;
        let mut exit = ok(write(&report));
        if report.contains_key("error") {
            exit.code = EXIT_BUDGET;
        }
        return Ok(exit);
    }
    if get(&args, "record").truthy() {
        return Ok(ok(write(&record_external(
            &cfg,
            &machine,
            &args,
            runtime.now(),
        )?)));
    }
    if !get(&args, "kind").truthy() && !get(&args, "model").truthy() {
        args.set(
            "model",
            s(if get(&args, "hard").truthy() {
                "gpt-6.2-astra"
            } else {
                "gpt-5.4-mini"
            }),
        );
    }
    let mut meta = load_task_json(Some(&path_of(&field(&args, "task_json"))?))?;
    if !meta.contains_key("project") {
        meta.set("project", get(&args, "project").clone());
    }
    for name in ["source", "security"] {
        if !get(&meta, name).truthy() {
            meta.set(name, get(&args, name).clone());
        }
    }
    meta.set("lane", get(&args, "lane").clone());
    if !security_kind(&meta) {
        meta.set("kind", get(&args, "kind").clone());
    }
    let (names, t) = read_prompt(&args)?;
    let dry = get(&args, "dry_run").truthy() || get(&args, "precheck_only").truthy();
    gate(&names, (!t.is_empty() || !dry).then_some(&t), &meta)?;
    let req = request(&cfg, &args, &t, &meta)?;
    if dry {
        return Ok(ok(offline(
            &cfg,
            &machine,
            &args,
            &req,
            &utc_day(runtime.now()),
        )?));
    }
    check_real_call(&args, &req)?;
    let (code, result) = call(&cfg, &machine, &req, runtime)?;
    Ok(Exit {
        code,
        stdout: write(&result).into(),
        stderr: String::new(),
    })
}

// free_pool_call.py: def main(argv=None)
pub fn main(
    argv: &[impl AsRef<OsStr>],
    settings: &Settings<'_>,
    runtime: &mut impl Runtime,
) -> Outcome<Exit> {
    main_with_refusal(argv, settings, runtime).map(|(exit, _)| exit)
}

// free_pool_call.py: def main(argv=None)
pub fn main_with_refusal(
    argv: &[impl AsRef<OsStr>],
    settings: &Settings<'_>,
    runtime: &mut impl Runtime,
) -> Outcome<(Exit, Option<&'static str>)> {
    let args = match parse_args(
        argv,
        settings.prog,
        settings.columns,
        &load_routing_kinds(settings.routing),
    ) {
        Ok(args) => args,
        Err(exit) => return Ok((exit, None)),
    };
    match run(args, settings, runtime) {
        Ok(exit) => Ok((exit, None)),
        Err(e) if matches!(e.class, "OVERFLOWERROR" | "TYPEERROR") => Err(e),
        Err(e) => {
            let mut result = Json::object(vec![
                ("refused", s(e.code)),
                ("exit", Json::integer(e.exit_code.into())),
            ]);
            update(&mut result, &e.detail);
            let exit = Exit {
                code: e.exit_code,
                stdout: write(&result).into(),
                stderr: String::new(),
            };
            Ok((exit, (e.class == "REFUSED").then_some(e.code)))
        }
    }
}
