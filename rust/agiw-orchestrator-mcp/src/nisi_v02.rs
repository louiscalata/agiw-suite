use crate::bundle_nisi::pure_path;
use crate::eci_fast_check::{
    fields,
    values::{get, num, s},
};
use crate::fleet_state::{equal, text};
use crate::inference_stats::type_name;
use crate::json::{self, Value};
use crate::machine_state::{observed_time, utc_iso, utc_parts};
use crate::mem_guard_common::{filename, number, os_error};
use crate::posix_path;
use crate::process::BoundedChild;
use crate::sha256::hexdigest;
use crate::telemetry_live::{read_pipe, PipeProgress};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, Metadata, OpenOptions};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use Value::{Array, Bool, Float, Integer, Null, Object};

const RUNTIME_FILES: [&str; 4] = [
    "package.json",
    "workflow/contracts.mjs",
    "adapters/local-chat.mjs",
    "hosts/local-models/opencode-orchestration-v1.mjs",
];
const BRIDGE: &str = ".codex/skills/local-llm-orchestrator/scripts/nisi_bridge.mjs";
const HOST_FILES: [(&str, &str); 5] = [
    (
        "nisi_auto_preflight.mjs",
        ".codex/skills/local-llm-orchestrator/scripts/nisi_auto_preflight.mjs",
    ),
    ("nisi_bridge.mjs", BRIDGE),
    ("nisi_local.ts", ".config/opencode/tools/nisi_local.ts"),
    (
        "nisi_validate.mjs",
        ".codex/skills/local-llm-orchestrator/scripts/nisi_validate.mjs",
    ),
    (
        "pipeline_integrations.py",
        ".codex/skills/local-llm-orchestrator/scripts/pipeline_integrations.py",
    ),
];
const MODEL_KEYS: &str = "runtimeId modelId displayName type sizeBytes reportedDigest presence loadedState instanceIds locality inference license providerFee useAuthorization";
const LIMIT: usize = 2 * 1024 * 1024;
const INVALID: &str = "_INVALIDEVIDENCE";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

pub type Outcome<T> = Result<T, Error>;

// nisi_v02.py: def _owned(path, *, directory=False)
fn invalid(message: &str) -> Error {
    Error {
        code: INVALID,
        message: message.into(),
    }
}

// nisi_v02.py: def _owned(path, *, directory=False)
fn pathlib(path: &Path) -> Outcome<PathBuf> {
    if path.as_os_str().as_bytes().contains(&0) {
        return Err(Error {
            code: "VALUEERROR",
            message: "stat: embedded null character in path".into(),
        });
    }
    Ok(pure_path(path))
}

// nisi_v02.py: def _owned(path, *, directory=False)
pub fn owned(path: &Path, directory: bool) -> Outcome<Metadata> {
    checked_metadata(&pathlib(path)?, directory)
}

// nisi_v02.py: def _owned(path, *, directory=False)
fn checked_metadata(path: &Path, directory: bool) -> Outcome<Metadata> {
    let info = path.symlink_metadata().map_err(|_| invalid("MISSING"))?;
    if info.uid() != agiw_posix_sys::getuid() || info.mode() & 0o022 != 0 {
        return Err(invalid("UNTRUSTED_MODE"));
    }
    if directory && !info.is_dir() {
        return Err(invalid("NOT_DIRECTORY"));
    }
    if !directory && !info.is_file() {
        return Err(invalid("NOT_REGULAR"));
    }
    Ok(info)
}

// nisi_v02.py: def _bytes(path, limit)
pub fn bytes(path: &Path, limit: usize) -> Outcome<Vec<u8>> {
    let path = pathlib(path)?;
    let before = checked_metadata(&path, false)?;
    if before.len() > limit as u64 {
        return Err(invalid("TOO_LARGE"));
    }
    let failed = |_| invalid("READ_FAILED");
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path)
        .map_err(failed)?;
    let opened = file.metadata().map_err(failed)?;
    if !opened.is_file()
        || opened.uid() != agiw_posix_sys::getuid()
        || opened.mode() & 0o022 != 0
        || opened.ino() != before.ino()
        || opened.dev() != before.dev()
    {
        return Err(invalid("CHANGED_DURING_READ"));
    }
    let mut data = Vec::new();
    (&file)
        .take(limit.saturating_add(1) as u64)
        .read_to_end(&mut data)
        .map_err(failed)?;
    if data.len() > limit {
        return Err(invalid("TOO_LARGE"));
    }
    if file.metadata().map_err(failed)?.len() != data.len() as u64 {
        return Err(invalid("CHANGED_DURING_READ"));
    }
    Ok(data)
}

// nisi_v02.py: def _json(path, limit)
pub fn json(path: &Path, limit: usize) -> Outcome<Value> {
    json_bytes(&bytes(path, limit)?)
}

// nisi_v02.py: def _json_bytes(raw)
pub fn json_bytes(raw: &[u8]) -> Outcome<Value> {
    let raw = std::str::from_utf8(raw).map_err(|_| invalid("INVALID_JSON"))?;
    match json::decode_with_hooks(raw, json::LOADS_UNIQUE_FINITE, 0) {
        Ok(value @ Object(_)) => Ok(value),
        Err(("OBJECT_PAIRS_HOOK", _)) => Err(invalid("DUPLICATE_KEY")),
        Err(("PARSE_CONSTANT", _)) => Err(invalid("NONFINITE")),
        Ok(_) | Err(("JSONDECODEERROR" | "VALUEERROR", _)) => Err(invalid("INVALID_JSON")),
        Err((code, message)) => Err(Error { code, message }),
    }
}

// nisi_v02.py: def _sha(path, limit)
pub fn sha(path: &Path, limit: usize) -> Outcome<String> {
    Ok(hexdigest(&bytes(path, limit)?))
}

// nisi_v02.py: def _relative_file(root, name)
pub fn relative_file(root: &Path, name: &Value) -> Outcome<PathBuf> {
    let name = text(name).ok_or_else(|| invalid("INVALID_FILE_NAME"))?;
    relative_path(root, name)
}

// nisi_v02.py: def _relative_file(root, name)
fn relative_path(root: &Path, name: &str) -> Outcome<PathBuf> {
    if name.len() > 160
        || name.split('/').any(|part| {
            matches!(part, "" | "." | "..")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
    {
        return Err(invalid("INVALID_FILE_NAME"));
    }
    let mut candidate = root.to_path_buf();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        candidate = pure_path(&candidate.join(part));
        if parts.peek().is_some() {
            owned(&candidate, true)?;
        }
    }
    Ok(candidate)
}

// nisi_v02.py: def _when(value, now)
pub fn when(value: &Value, now: f64) -> (Value, Value) {
    let Some(stamp) = value
        .as_pystr()
        .filter(|t| t.len() <= 40)
        .and_then(json::PyStr::isoformat_text)
    else {
        return (Null, Null);
    };
    let Some((seconds, micros)) = observed_time(&stamp) else {
        return (Null, Null);
    };
    let time = crate::civil_time::from_unix_seconds(micros.div_euclid(1_000_000));
    if seconds > now + 60.0 || !(1..=9999).contains(&time.year) {
        return (Null, Null);
    }
    let fraction = micros.rem_euclid(1_000_000);
    let mut iso = time.iso();
    if fraction > 0 {
        iso.insert_str(iso.len() - 1, &format!(".{fraction:06}"));
    }
    let elapsed = now - seconds;
    let age = if elapsed > 0.0 {
        Float(format!("{elapsed:.3}").parse().expect("rounded age"))
    } else {
        num(0)
    };
    (Value::string(iso), age)
}

// nisi_v02.py: def _latest_receipt(base)
fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// nisi_v02.py: def _latest_receipt(base)
fn rollback(name: &str) -> bool {
    let Some((id, tag)) = name
        .strip_prefix("rollback-")
        .and_then(|t| t.split_once('-'))
    else {
        return false;
    };
    lower_hex(id, 8)
        && (1..=40).contains(&tag.len())
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

// nisi_v02.py: def _latest_receipt(base)
pub fn latest_receipt(base: &Path) -> Outcome<Option<PathBuf>> {
    let base = pathlib(base)?;
    checked_metadata(&base, true)?;
    let entries = fs::read_dir(base)
        .and_then(|items| items.take(129).collect::<std::io::Result<Vec<_>>>())
        .map_err(|_| invalid("READ_FAILED"))?;
    if entries.len() > 128 {
        return Err(invalid("TOO_MANY_ENTRIES"));
    }
    let mut candidates = Vec::new();
    for entry in entries {
        if !entry.file_name().to_str().is_some_and(rollback) {
            continue;
        }
        owned(&entry.path(), true)?;
        let path = pathlib(&entry.path().join("receipt.json"))?;
        match owned(&path, false) {
            Ok(info) => candidates.push((info.mtime(), info.mtime_nsec(), path)),
            Err(error) if error.message == "MISSING" => {}
            Err(error) => return Err(error),
        }
    }
    Ok(candidates.into_iter().max().map(|(_, _, path)| path))
}

// nisi_v02.py: def _probe(receipt, now)
fn choice(value: &Value, allowed: &[&str]) -> Outcome<bool> {
    let kind = match value {
        Object(_) => "dict",
        Array(_) => "list",
        _ => return Ok(text(value).is_some_and(|name| allowed.contains(&name))),
    };
    Err(Error {
        code: "TYPEERROR",
        message: format!("unhashable type: '{kind}'"),
    })
}

// nisi_v02.py: def _probe(receipt, now)
pub fn probe(receipt: &Value, now: f64) -> Outcome<Value> {
    if !matches!(receipt, Object(_)) {
        return Err(Error {
            code: "ATTRIBUTEERROR",
            message: format!("'{}' object has no attribute 'get'", type_name(receipt)),
        });
    }
    let verification = get(receipt, "verification");
    let work = get(verification, "work");
    let validation = get(verification, "validation");
    let status = get(work, "status");
    if !matches!(validation, Object(_))
        || !choice(status, &["RESPONSE_VALIDATED", "UNAVAILABLE", "NOT_RUN"])?
    {
        return Ok(Null);
    }
    let names = ["contract", "syntax", "tests", "certification"];
    for key in names {
        if !choice(
            get(validation, key),
            &["PASS", "FAIL", "NOT_RUN", "UNAVAILABLE"],
        )? {
            return Ok(Null);
        }
    }
    let accepted = get(validation, "accepted");
    if !matches!(accepted, Bool(_)) {
        return Ok(Null);
    }
    let (stamp, age) = when(get(receipt, "routedAt"), now);
    let mut result = Value::object(vec![
        ("kind", s("historical-local-model-probe")),
        ("observedAt", stamp),
        ("ageSeconds", age),
        ("workStatus", status.clone()),
    ]);
    for name in names {
        result.set(name, get(validation, name).clone());
    }
    result.set("accepted", accepted.clone());
    Ok(result)
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn pin(value: &Value) -> Option<&str> {
    text(value).filter(|t| lower_hex(t, 64))
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn runtime_pins(base: &Path, path: &Path, receipt: &Value) -> Outcome<()> {
    let generation = get(receipt, "generation") != &Null;
    let (field, message) = if generation {
        if get(receipt, "commit") != &Null
            || text(get(receipt, "kind")) != Some("nisi.runtime.activation.v2")
        {
            return Err(invalid("INVALID_GENERATION"));
        }
        ("generation", "INVALID_GENERATION")
    } else {
        ("commit", "INVALID_COMMIT")
    };
    let id = text(get(receipt, field))
        .filter(|id| lower_hex(id, 40))
        .ok_or_else(|| invalid(message))?;
    let folder = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|p| p.to_str())
        .expect("rollback folder");
    if !folder.starts_with(&format!("rollback-{}-", &id[..8])) {
        return Err(invalid(message));
    }
    let runtime = base.join(id);
    owned(&runtime, true)?;
    if text(get(receipt, "runtimeRoot")) != runtime.to_str() {
        return Err(invalid("RUNTIME_ROOT_MISMATCH"));
    }
    let raw = bytes(&runtime.join("INSTALL-MANIFEST.json"), 16384)?;
    if generation && pin(get(receipt, "manifestSha256")) != Some(&hexdigest(&raw)) {
        return Err(invalid("MANIFEST_PIN_INVALID"));
    }
    let manifest = json_bytes(&raw)?;
    let pins = get(&manifest, "files");
    let Object(entries) = pins else {
        return Err(invalid("INVALID_MANIFEST"));
    };
    if text(get(&manifest, field)) != Some(id)
        || (generation && !equal(get(&manifest, "schemaVersion"), &num(2)))
        || entries.len() > 64
        || !RUNTIME_FILES.iter().all(|name| pins.contains_key(name))
    {
        return Err(invalid("INVALID_MANIFEST"));
    }
    if !generation {
        let archive = pin(get(&manifest, "archiveSha256"))
            .filter(|hash| text(get(receipt, "runtimeArchiveSha256")) == Some(hash))
            .ok_or_else(|| invalid("ARCHIVE_PIN_INVALID"))?;
        if sha(&base.join(format!("{id}.tar")), 8 * 1024 * 1024)? != archive {
            return Err(invalid("ARCHIVE_DRIFT"));
        }
    }
    for (name, hash) in entries {
        let expected = pin(hash).ok_or_else(|| invalid("INVALID_FILE_PIN"))?;
        if sha(
            &relative_path(
                &runtime,
                name.as_str().ok_or_else(|| invalid("INVALID_FILE_NAME"))?,
            )?,
            LIMIT,
        )? != expected
        {
            return Err(invalid("RUNTIME_DRIFT"));
        }
    }
    let package = json(&runtime.join("package.json"), 16384)?;
    if text(get(&package, "name")) != Some("nisi")
        || text(get(&package, "version")) != Some("0.2.0-private.0")
        || get(&package, "private") != &Bool(true)
    {
        return Err(invalid("PACKAGE_IDENTITY_MISMATCH"));
    }
    Ok(())
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn host_drift(home: &Path, files: &Value) -> Outcome<Vec<Value>> {
    if !matches!(files, Object(pairs) if pairs.len() == HOST_FILES.len())
        || !HOST_FILES.iter().all(|(name, _)| files.contains_key(name))
    {
        return Err(invalid("INVALID_HOST_PINS"));
    }
    let mut drift = Vec::new();
    for (name, relative) in HOST_FILES {
        let record = get(files, name);
        let expected = pin(get(record, "afterSha256"))
            .filter(|_| {
                text(get(record, "installedPath"))
                    == posix_path::join(home.to_str().expect("UTF-8 home"), relative).to_str()
            })
            .ok_or_else(|| invalid("INVALID_HOST_PIN"))?;
        let hash = relative_path(home, relative).and_then(|file| sha(&file, LIMIT));
        if hash.as_deref() != Ok(expected) {
            drift.push(s(name));
        }
    }
    Ok(drift)
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn activation(now: f64, home: &Path, snapshot: &mut Value, source: &mut Value) -> Outcome<()> {
    owned(home, true)?;
    owned(&home.join(".local"), true)?;
    owned(&home.join(".local/share"), true)?;
    let base = posix_path::join(
        home.to_str().expect("UTF-8 home"),
        ".local/share/nisi-runtime",
    );
    let Some(path) = latest_receipt(&base)? else {
        return Ok(());
    };
    let receipt = json(&path, 65536)?;
    runtime_pins(&base, &path, &receipt)?;
    let (stamp, age) = when(get(&receipt, "verifiedAt"), now);
    let verified = text(get(&receipt, "status")) == Some("VERIFIED") && stamp != Null;
    snapshot.set("commit", get(&receipt, "commit").clone());
    snapshot.set("generation", get(&receipt, "generation").clone());
    snapshot.set("version", s("0.2.0-private.0"));
    snapshot.set("runtimeIntegrity", s("VERIFIED"));
    snapshot.set(
        "activationStatus",
        s(if verified { "VERIFIED" } else { "NOT_VERIFIED" }),
    );
    snapshot.set("activationVerifiedAt", stamp);
    snapshot.set("activationAgeSeconds", age.clone());
    source.set("ageSeconds", age);
    if verified {
        snapshot.set("activationProbe", probe(&receipt, now)?);
    }
    let drift = host_drift(home, get(&receipt, "files"))?;
    let changed = !drift.is_empty();
    snapshot.set("driftedHostFiles", Array(drift));
    snapshot.set("hostBinding", s(if changed { "DRIFT" } else { "VERIFIED" }));
    let (state, detail) = if !verified {
        (
            "error",
            "Private Nisi Inference runtime verified; activation not verified",
        )
    } else if changed {
        ("error", "Private Nisi Inference runtime verified; installed host bridge changed since activation")
    } else {
        (
            "recorded",
            "Private Nisi Inference runtime and host bridge pins verified; activity unobserved",
        )
    };
    source.set("state", s(state));
    source.set("detail", s(detail));
    Ok(())
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn timestamp(now: &Value, message: &str) -> Outcome<f64> {
    let seconds = match now {
        Bool(b) => return Ok(f64::from(*b)),
        Integer(_) => {
            let seconds = number(Some(now)).expect("integer");
            if !seconds.is_finite() {
                return Err(Error {
                    code: "OVERFLOWERROR",
                    message: "int too large to convert to float".into(),
                });
            }
            seconds
        }
        Float(value) if value.is_finite() => *value,
        _ => {
            return Err(Error {
                code: "VALUEERROR",
                message: message.to_owned(),
            })
        }
    };
    Ok(seconds)
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn observed(now: &Value) -> Outcome<Value> {
    utc_iso(now).map(Value::string).map_err(|code| {
        let message = match code {
            "VALUEERROR" => format!(
                "year {} is out of range",
                utc_parts(now).expect("invalid year").0.year as i32
            ),
            "OVERFLOWERROR" => "timestamp out of range for platform time_t".to_owned(),
            "OSERROR" => {
                let errno = if cfg!(target_os = "macos") { 84 } else { 75 };
                format!("[Errno {errno}] {}", agiw_posix_sys::strerror(errno))
            }
            _ => panic!("unexpected timestamp failure {code}"),
        };
        Error { code, message }
    })
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
pub fn collect_nisi_v02(now: &Value, home: &Path) -> Outcome<(Value, Value)> {
    let seconds = timestamp(now, "finite timestamp required")?;
    let mut snapshot = Value::object(vec![
        ("schemaVersion", num(1)),
        ("observedAt", observed(now)?),
        ("integration", s("private-local-orchestration-route")),
        ("version", Null),
        ("commit", Null),
        ("generation", Null),
        ("runtimeIntegrity", s("UNKNOWN")),
        ("hostBinding", s("UNKNOWN")),
        ("driftedHostFiles", Array(vec![])),
        ("activationStatus", s("UNKNOWN")),
        ("activationVerifiedAt", Null),
        ("activationAgeSeconds", Null),
        ("activationProbe", Null),
        ("liveInference", s("UNKNOWN")),
        ("workflowAcceptance", s("UNKNOWN")),
        ("releaseAcceptance", s("NOT_ESTABLISHED")),
    ]);
    let mut source = Value::object(vec![
        ("id", s("nisi-v02-runtime")),
        ("label", s("Nisi Inference private runtime")),
        ("state", s("unavailable")),
        ("ageSeconds", Null),
        (
            "detail",
            s("No verified private Nisi Inference activation receipt observed"),
        ),
    ]);
    if let Err(error) = activation(seconds, home, &mut snapshot, &mut source) {
        if error.code != INVALID {
            return Err(error);
        }
        source.set(
            "state",
            s(if error.message == "MISSING" {
                "unavailable"
            } else {
                "error"
            }),
        );
        source.set(
            "detail",
            s("Private Nisi Inference activation evidence unavailable or invalid"),
        );
    }
    Ok((snapshot, source))
}

struct StatusChild {
    child: BoundedChild,
    completed: bool,
}

impl Drop for StatusChild {
    // nisi_v02.py: def _bounded_process(argv, home, timeout, output_limit)
    fn drop(&mut self) {
        if !self.completed {
            let group = self.child.id() as i32;
            drop(agiw_posix_sys::kill(-group, agiw_posix_sys::SIGKILL));
        }
    }
}

// nisi_v02.py: def _bounded_process(argv, home, timeout, output_limit)
fn process_error(error: std::io::Error, path: Option<&Path>) -> Error {
    if error.kind() == std::io::ErrorKind::InvalidInput && error.raw_os_error().is_none() {
        return Error {
            code: "VALUEERROR",
            message: "embedded null byte".into(),
        };
    }
    let failure = os_error(&error, path.map(filename), None);
    Error {
        code: failure.code(),
        message: failure.text(),
    }
}

// nisi_v02.py: def _bounded_process(argv, home, timeout, output_limit)
pub fn bounded_process(
    argv: &[String],
    home: &Path,
    timeout: f64,
    output_limit: usize,
) -> Outcome<(i32, Vec<u8>)> {
    bounded_process_os(argv, home, timeout, output_limit)
}

// nisi_v02.py: def _bounded_process(argv, home, timeout, output_limit)
fn bounded_process_os(
    argv: &[impl AsRef<OsStr>],
    home: &Path,
    timeout: f64,
    output_limit: usize,
) -> Outcome<(i32, Vec<u8>)> {
    let Some(executable) = argv.first() else {
        return Err(Error {
            code: "INDEXERROR",
            message: "list index out of range".into(),
        });
    };
    let failure = |e| process_error(e, None);
    let (mut reader, writer) = std::io::pipe().map_err(failure)?;
    agiw_posix_sys::set_nonblocking(&reader).map_err(failure)?;
    let mut command = Command::new(executable);
    command
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::from(writer))
        .stderr(Stdio::null())
        .env_clear()
        .env("HOME", pure_path(home))
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .env("LANG", "C")
        .env("LC_ALL", "C");
    // Match Popen's execve behavior. Command::spawn can retry ENOEXEC via a shell.
    let paths = crate::process::executable_list(&command, false);
    let child = BoundedChild::spawn(|| {
        agiw_posix_sys::subprocess::spawn_in_new_session(command, &paths, false)
    })
    .map_err(|e| process_error(e, Some(Path::new(executable))))?;
    let mut guard = StatusChild {
        child,
        completed: false,
    };
    let deadline = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
    let mut output = Vec::new();
    let mut chunk = vec![0; 65536];
    let mut eof = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(invalid("PROBE_TIMEOUT"));
        }
        if !eof {
            match read_pipe(&mut reader, &mut output, output_limit, &mut chunk).map_err(failure)? {
                PipeProgress::Data | PipeProgress::Interrupted => continue,
                PipeProgress::Oversized => return Err(invalid("PROBE_OUTPUT_LIMIT")),
                PipeProgress::Eof => eof = true,
                PipeProgress::Open => {}
            }
        }
        if eof {
            if let Some(code) = agiw_posix_sys::peek_exit_code(&guard.child).map_err(failure)? {
                // EOF and a final status complete the observation even on failure.
                // Only incomplete observations need process-group cleanup.
                guard.completed = true;
                return Ok((code, output));
            }
        }
        std::thread::sleep(remaining.min(Duration::from_millis(1)));
    }
}

#[cfg(test)]
#[path = "../tests/nisi_v02_parity/node.rs"]
mod node_tests;

// nisi_v02.py: def _node_binary(override)
pub fn node_binary(candidate: Option<&Path>) -> Outcome<PathBuf> {
    let defaults = [
        Path::new("/usr/local/bin/node"),
        Path::new("/opt/homebrew/bin/node"),
        Path::new("/usr/bin/node"),
    ];
    node_binary_from(
        candidate,
        &defaults,
        |_, info| info.uid(),
        agiw_posix_sys::access_executable,
    )
}

const NODE_LINK_LIMIT: usize = 40;

// nisi_v02.py: def _join_link(current, target)
fn join_link(current: &Path, target: &Path) -> Option<PathBuf> {
    let mut path = if target.is_absolute() {
        PathBuf::from("/")
    } else {
        current.parent()?.to_path_buf()
    };
    for part in target.components() {
        match part {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {}
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                path.symlink_metadata().ok()?;
                path = path.parent()?.to_path_buf();
            }
            std::path::Component::Normal(name) => path.push(name),
        }
    }
    Some(path)
}

// nisi_v02.py: def _parent_mode_ok(info)
fn parent_mode_ok(info: &Metadata) -> bool {
    info.mode() & 0o002 == 0 || (info.uid() == 0 && info.mode() & 0o1000 != 0)
}

// nisi_v02.py: def _parents_ok(path)
fn parents_ok(path: &Path, owner: &impl Fn(&Path, &Metadata) -> u32) -> bool {
    let Ok(current) = posix_path::absolute_path(path) else {
        return false;
    };
    let Some(parent) = current.parent() else {
        return false;
    };
    let mut done = HashSet::new();
    let mut visiting = HashSet::new();
    let mut steps = 0;
    walk_parent(
        parent,
        owner,
        &mut done,
        &mut visiting,
        &mut steps,
        NODE_LINK_LIMIT * 4,
    )
}

fn walk_parent(
    current: &Path,
    owner: &impl Fn(&Path, &Metadata) -> u32,
    done: &mut HashSet<PathBuf>,
    visiting: &mut HashSet<PathBuf>,
    steps: &mut usize,
    limit: usize,
) -> bool {
    if done.contains(current) {
        return true;
    }
    if !visiting.insert(current.to_path_buf()) {
        return false;
    }
    *steps += 1;
    if *steps > limit {
        return false;
    }
    let Ok(info) = current.symlink_metadata() else {
        return false;
    };
    let uid = owner(current, &info);
    let ok = if info.is_symlink() {
        if uid != 0 && uid != agiw_posix_sys::getuid() {
            false
        } else if let Ok(target) = fs::read_link(current) {
            match join_link(current, &target) {
                Some(next) => {
                    walk_parent(&next, owner, done, visiting, steps, limit)
                        && current.parent().is_some_and(|holder| {
                            walk_parent(holder, owner, done, visiting, steps, limit)
                        })
                }
                None => false,
            }
        } else {
            false
        }
    } else if !info.is_dir()
        || (uid != 0 && uid != agiw_posix_sys::getuid())
        || !parent_mode_ok(&info)
    {
        false
    } else if current.parent().is_none() || current.parent() == Some(current) {
        true
    } else {
        current
            .parent()
            .is_some_and(|parent| walk_parent(parent, owner, done, visiting, steps, limit))
    };
    visiting.remove(current);
    if ok {
        done.insert(current.to_path_buf());
    }
    ok
}

// nisi_v02.py: def _trusted_node(candidate, follow)
fn trusted_node(
    candidate: &Path,
    follow: bool,
    owner: &impl Fn(&Path, &Metadata) -> u32,
    executable: &impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let trusted = |path: &Path, info: &Metadata| {
        let uid = owner(path, info);
        uid == 0 || uid == agiw_posix_sys::getuid()
    };
    let file_ok = |path: &Path, info: &Metadata| {
        info.is_file()
            && trusted(path, info)
            && info.mode() & 0o022 == 0
            && info.mode() & 0o111 != 0
    };
    let mut current = posix_path::absolute_path(candidate).ok()?;
    let mut seen = HashSet::new();
    let mut followed = false;
    for _ in 0..NODE_LINK_LIMIT {
        if !parents_ok(&current, owner) {
            return None;
        }
        let info = current.symlink_metadata().ok()?;
        if info.is_symlink() {
            if !follow || !trusted(&current, &info) {
                return None;
            }
            if !seen.insert((info.dev(), info.ino())) {
                return None;
            }
            followed = true;
            let target = fs::read_link(&current).ok()?;
            current = join_link(&current, &target)?;
            continue;
        }
        if !file_ok(&current, &info) {
            return None;
        }
        if followed {
            if !executable(&current) {
                return None;
            }
            return current.canonicalize().ok();
        }
        return Some(candidate.to_path_buf());
    }
    None
}

// nisi_v02.py: def _node_binary(override)
fn node_binary_from(
    candidate: Option<&Path>,
    defaults: &[&Path],
    owner: impl Fn(&Path, &Metadata) -> u32,
    executable: impl Fn(&Path) -> bool,
) -> Outcome<PathBuf> {
    let candidates = if candidate.is_some() {
        candidate.as_slice()
    } else {
        defaults
    };
    for path in candidates {
        let path = pathlib(path)?;
        if let Some(found) = trusted_node(&path, candidate.is_none(), &owner, &executable) {
            return Ok(found);
        }
    }
    Err(invalid("NODE_UNAVAILABLE"))
}

// nisi_v02.py: def _inventory_counts(inventory)
fn endpoint_valid(provider: &Value, endpoint: &Value) -> Outcome<bool> {
    if !choice(provider, &["lmstudio-v1", "ollama-tags"])? {
        return Ok(false);
    }
    let suffix = if text(provider) == Some("lmstudio-v1") {
        "/api/v1/models"
    } else {
        "/api/tags"
    };
    let Some(host) = text(endpoint)
        .and_then(|t| t.strip_suffix(suffix))
        .and_then(|t| t.strip_prefix("http://"))
    else {
        return Ok(false);
    };
    let Some(rest) = host
        .strip_prefix("127.0.0.1")
        .or_else(|| host.strip_prefix("[::1]"))
    else {
        return Ok(false);
    };
    Ok(rest.is_empty()
        || rest.strip_prefix(':').is_some_and(|port| {
            (1..=5).contains(&port.len())
                && !port.starts_with('0')
                && port.bytes().all(|b| b.is_ascii_digit())
        }))
}

// nisi_v02.py: def _inventory_counts(inventory)
fn display_valid(value: &Value) -> bool {
    value.as_pystr().is_some_and(|t| {
        (1..=256).contains(&json::text::codepoints(t).count())
            && !json::text::codepoints(t).any(|c| c < 32 || c == 127)
    })
}

// nisi_v02.py: def _inventory_counts(inventory)
fn model_fields(model: &Value) -> Outcome<()> {
    let size = get(model, "sizeBytes");
    let digest = get(model, "reportedDigest");
    let mut seen = HashSet::new();
    if !(matches!(size, Null) || matches!(size,Integer(i) if !i.starts_with('-')))
        || !(digest == &Null
            || text(digest).is_some_and(|t| lower_hex(t.strip_prefix("sha256:").unwrap_or(t), 64)))
        || !matches!(get(model,"instanceIds"),Array(items) if items.len() <= 64 &&
            items.iter().all(|item| display_valid(item) && seen.insert(item.as_pystr())))
    {
        return Err(invalid("MODEL_FIELDS_INVALID"));
    }
    Ok(())
}

// nisi_v02.py: def _inventory_counts(inventory)
fn validate_models(runtime: &str, models: &[Value]) -> Outcome<()> {
    let mut seen = HashSet::new();
    for model in models {
        fields(model, MODEL_KEYS).map_err(|_| invalid("MODEL_SCHEMA_INVALID"))?;
        let model_id = text(get(model, "modelId")).unwrap_or_default();
        if text(get(model, "runtimeId")) != Some(runtime)
            || !model_id
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            || model_id.len() > 160
            || !model_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:/+-".contains(&b))
            || !seen.insert(model_id)
            || !display_valid(get(model, "displayName"))
            || !choice(get(model, "type"), &["llm", "embedding", "UNKNOWN"])?
            || text(get(model, "presence")) != Some("PROVIDER_LISTED")
            || !choice(
                get(model, "loadedState"),
                &["REPORTED_LOADED", "REPORTED_NOT_LOADED", "UNKNOWN"],
            )?
            || text(get(model, "locality")) != Some("NOT_VERIFIED")
            || text(get(model, "inference")) != Some("NOT_TESTED")
            || text(get(model, "license")) != Some("NOT_REVIEWED")
            || text(get(model, "providerFee")) != Some("UNKNOWN")
            || text(get(model, "useAuthorization")) != Some("NONE")
        {
            return Err(invalid("MODEL_IDENTITY_INVALID"));
        }
        model_fields(model)?;
    }
    Ok(())
}

// nisi_v02.py: def _inventory_counts(inventory)
pub fn inventory_counts(inventory: &Value) -> Outcome<(usize, usize)> {
    if !matches!(inventory, Object(_)) {
        let message = match inventory {
            Value::String(_) => "string indices must be integers, not 'str'".into(),
            Array(_) => "list indices must be integers or slices, not str".into(),
            _ => format!("'{}' object is not subscriptable", type_name(inventory)),
        };
        return Err(Error {
            code: "TYPEERROR",
            message,
        });
    }
    let keyed = |name| {
        inventory.get(name).ok_or_else(|| Error {
            code: "KEYERROR",
            message: format!("'{name}'"),
        })
    };
    let rows = match keyed("runtimes")? {
        Array(rows) => rows.as_slice(),
        value @ (Object(_) | Value::String(_)) if !value.truthy() => &[],
        Object(_) | Value::String(_) => return Err(invalid("INVENTORY_ROW_INVALID")),
        value => {
            return Err(Error {
                code: "TYPEERROR",
                message: format!("'{}' object is not iterable", type_name(value)),
            });
        }
    };
    let mut seen = HashSet::new();
    let mut listed = 0;
    let mut count = 0;
    for row in rows {
        if !matches!(row, Object(_)) {
            return Err(invalid("INVENTORY_ROW_INVALID"));
        }
        let runtime = text(get(row, "runtimeId")).unwrap_or_default();
        if !runtime
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
            || runtime.len() > 96
            || !runtime
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
            || !seen.insert(runtime)
            || !endpoint_valid(get(row, "provider"), get(row, "endpoint"))?
        {
            return Err(invalid("INVENTORY_IDENTITY_INVALID"));
        }
        let state = get(row, "status");
        if !choice(
            state,
            &[
                "LISTED",
                "UNAVAILABLE",
                "TIMED_OUT",
                "CANCELLED",
                "AUTH_REQUIRED",
                "NOT_RUN",
            ],
        )? {
            return Err(invalid("INVENTORY_ROW_INVALID"));
        }
        let Array(models) = get(row, "models") else {
            return Err(invalid("INVENTORY_ROW_INVALID"));
        };
        if models.len() > 256 {
            return Err(invalid("INVENTORY_ROW_INVALID"));
        }
        let hash = get(row, "responseSha256");
        if text(state) != Some("LISTED") {
            if !models.is_empty() || hash != &Null {
                return Err(invalid("UNLISTED_MODELS_INVALID"));
            }
            continue;
        }
        if get(row, "code") != &Null || pin(hash).is_none() {
            return Err(invalid("LISTED_RECEIPT_INVALID"));
        }
        listed += 1;
        validate_models(runtime, models)?;
        count += models.len();
    }
    let expected = if rows.is_empty() {
        "NOT_CONFIGURED"
    } else if listed == rows.len() {
        "LISTED"
    } else if listed > 0 {
        "PARTIAL"
    } else {
        "UNAVAILABLE"
    };
    if text(keyed("status")?) != Some(expected) {
        return Err(invalid("INVENTORY_AGGREGATE_INVALID"));
    }
    Ok((rows.len(), count))
}

// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
fn bridge_process(
    node: &Path,
    bridge: &Path,
    home: &Path,
    timeout: f64,
) -> Outcome<(i32, Vec<u8>)> {
    // POSIX subprocess re-encodes Python's surrogateescaped paths to these
    // original bytes. Only error reporting needs fsdecode (via filename).
    let argv = [node.as_os_str(), bridge.as_os_str(), OsStr::new("status")];
    bounded_process_os(&argv, home, timeout, LIMIT)
}

// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
fn bridge_status(
    home: &Path,
    node: Option<&Path>,
    timeout: f64,
    result: &mut Value,
) -> Outcome<()> {
    let node = node_binary(node)?;
    let bridge = relative_path(home, BRIDGE)?;
    let (code, raw) = bridge_process(&node, &bridge, home, timeout)?;
    if code != 0 || raw.len() > LIMIT {
        return Err(invalid("BRIDGE_RETURNED_ERROR"));
    }
    let envelope = json_bytes(&raw)?;
    let recovery = get(&envelope, "recoveryRequired");
    if text(get(&envelope, "kind")) != Some("codemode.nisi.bridge.v1")
        || text(get(&envelope, "operation")) != Some("status")
        || text(get(&envelope, "status")) != Some("RETURNED")
        || !matches!(recovery, Bool(_))
    {
        return Err(invalid("BRIDGE_SCHEMA_INVALID"));
    }
    let inventory = get(&envelope, "result");
    let status = get(inventory, "status");
    if get(inventory, "schemaVersion") != &num(1)
        || text(get(inventory, "scope")) != Some("REGISTERED_RUNTIME_INVENTORY_ONLY")
        || !choice(
            status,
            &["LISTED", "PARTIAL", "UNAVAILABLE", "NOT_CONFIGURED"],
        )?
        || !matches!(get(inventory,"runtimes"), Array(rows) if rows.len() <= 8)
    {
        return Err(invalid("INVENTORY_SCHEMA_INVALID"));
    }
    let (runtimes, models) = inventory_counts(inventory)?;
    result.set("status", s("RETURNED"));
    result.set("inventoryStatus", status.clone());
    result.set("runtimeCount", num(runtimes));
    result.set("modelCount", num(models));
    result.set("recoveryRequired", recovery.clone());
    result.set(
        "detail",
        s("Current private Nisi Inference bridge returned inventory only; inference untested"),
    );
    Ok(())
}

// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
pub fn probe_nisi_v02_bridge(
    now: &Value,
    home: &Path,
    node: Option<&Path>,
    timeout: &Value,
) -> Outcome<Value> {
    timestamp(now, "invalid probe bound")?;
    let timeout = match timeout {
        Bool(value) => f64::from(*value),
        _ => number(Some(timeout)).ok_or_else(|| Error {
            code: "TYPEERROR",
            message: format!(
                "'<' not supported between instances of 'int' and '{}'",
                type_name(timeout)
            ),
        })?,
    };
    if !(0.0 < timeout && timeout <= 5.0) {
        return Err(Error {
            code: "VALUEERROR",
            message: "invalid probe bound".into(),
        });
    }
    let (installed, _) = collect_nisi_v02(now, home)?;
    let drift = get(&installed, "driftedHostFiles");
    let mut result = Value::object(vec![
        ("schemaVersion", num(1)),
        ("kind", s("agiw.nisi-v02.bridge-check.v1")),
        ("observedAt", get(&installed, "observedAt").clone()),
        ("status", s("REFUSED")),
        ("inventoryStatus", s("UNKNOWN")),
        ("runtimeCount", Null),
        ("modelCount", Null),
        ("recoveryRequired", Null),
        (
            "activationHostBinding",
            get(&installed, "hostBinding").clone(),
        ),
        ("modelInference", s("NOT_RUN")),
        ("workflowAcceptance", s("NOT_RUN")),
        ("releaseAcceptance", s("NOT_ESTABLISHED")),
        (
            "detail",
            s("Private Nisi Inference runtime or exact bridge script is not verified"),
        ),
        ("driftedHostFiles", drift.clone()),
    ]);
    if text(get(&installed, "runtimeIntegrity")) != Some("VERIFIED")
        || matches!(drift, Array(names) if names.contains(&s("nisi_bridge.mjs")))
        || text(get(&installed, "activationStatus")) != Some("VERIFIED")
    {
        return Ok(result);
    }
    if let Err(error) = bridge_status(home, node, timeout, &mut result) {
        if error.code == "RECURSIONERROR" {
            return Err(error);
        }
        result.set(
            "status",
            s(if error.message == "PROBE_TIMEOUT" {
                "TIMED_OUT"
            } else {
                "UNAVAILABLE"
            }),
        );
        result.set(
            "detail",
            s("Current private Nisi Inference bridge status unavailable"),
        );
    }
    Ok(result)
}
