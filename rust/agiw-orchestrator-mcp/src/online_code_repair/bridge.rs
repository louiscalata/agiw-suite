use super::route::NISI_V02_HOST_FILES;
use super::*;
use crate::activity::hex64;
use crate::machine_state::{observed_timestamp, utc_iso};
use crate::sha256::hexdigest;
use agiw_posix_sys::{getuid, online_code_repair::directory_names, openat_read};
use std::io::Read;
use std::os::unix::fs::MetadataExt;

const BASE: &str = ".local/share/nisi-runtime";
const RUNTIME_FILES: &[&str] = &[
    "package.json",
    "workflow/contracts.mjs",
    "adapters/local-chat.mjs",
    "hosts/local-models/opencode-orchestration-v1.mjs",
];

// nisi_v02.py: def _owned(path, *, directory=False)
fn owned(file: File, directory: bool) -> Option<File> {
    let info = file.metadata().ok()?;
    if info.uid() != getuid() || info.mode() & 0o022 != 0 {
        return None;
    }
    let expected_type = if directory {
        info.is_dir()
    } else {
        info.is_file()
    };
    expected_type.then_some(file)
}

// nisi_v02.py: def _relative_file(root, name)
fn relative(root: &File, name: &str, directory: bool) -> Option<File> {
    if name.len() > 160 {
        return None;
    }
    let mut parent = root.try_clone().ok()?;
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        let lower = part.to_ascii_lowercase();
        if matches!(part, "" | "." | "..")
            || lower == ".env"
            || lower.starts_with(".env.")
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return None;
        }
        let dir = directory || parts.peek().is_some();
        parent = owned(openat_read(&parent, part.as_ref(), dir).ok()?, dir)?;
    }
    Some(parent)
}

// nisi_v02.py: def _bytes(path, limit)
fn read_bytes(file: &File, limit: u64) -> Option<Vec<u8>> {
    if file.metadata().ok()?.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    let size = bytes.len() as u64;
    (size <= limit && file.metadata().ok()?.len() == size).then_some(bytes)
}

// nisi_v02.py: def _sha(path, limit)
fn digest(root: &File, name: &str, limit: u64) -> Option<String> {
    let file = relative(root, name, false)?;
    Some(hexdigest(&read_bytes(&file, limit)?))
}

// nisi_v02.py: def _latest_receipt(base)
fn rollback_prefix(name: &str) -> Option<&str> {
    let (prefix, tag) = name.strip_prefix("rollback-")?.split_once('-')?;
    (prefix.len() == 8
        && prefix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && (1..=40).contains(&tag.len())
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)))
    .then_some(prefix)
}

// nisi_v02.py: def _latest_receipt(base)
fn latest_receipt(base: &File) -> Option<(String, Value)> {
    let names = directory_names(base.try_clone().ok()?).ok()?;
    if names.len() > 128 {
        return None;
    }
    let mut latest = None;
    for name in &names {
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(prefix) = rollback_prefix(name) else {
            continue;
        };
        let dir = relative(base, name, true)?;
        let receipt = match openat_read(&dir, "receipt.json".as_ref(), false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => owned(result.ok()?, false)?,
        };
        let key = (receipt.metadata().ok()?.modified().ok()?, name);
        if latest
            .as_ref()
            .is_none_or(|(previous, _, _)| key > *previous)
        {
            latest = Some((key, prefix, receipt));
        }
    }
    let (_, prefix, file) = latest?;
    Some((prefix.to_owned(), decode(&read_bytes(&file, 65536)?).ok()?))
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn runtime_receipt(home: &Path, root: &File) -> Option<Value> {
    let base = relative(root, BASE, true)?;
    let (prefix, receipt) = latest_receipt(&base)?;
    let generation = field(&receipt, "generation") != &Value::Null;
    let key = if generation {
        if field(&receipt, "commit") != &Value::Null
            || text(field(&receipt, "kind")) != Some("nisi.runtime.activation.v2")
        {
            return None;
        }
        "generation"
    } else {
        "commit"
    };
    let id = text(receipt.get(key)?)?;
    if id.len() != 40
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || !id.starts_with(&prefix)
        || text(receipt.get("runtimeRoot")?)? != home.join(BASE).join(id).to_str()?
    {
        return None;
    }
    let runtime = relative(&base, id, true)?;
    let raw = read_bytes(&relative(&runtime, "INSTALL-MANIFEST.json", false)?, 16384)?;
    let manifest = decode(&raw).ok()?;
    if text(manifest.get(key)?)? != id {
        return None;
    }
    if generation {
        if text(receipt.get("manifestSha256")?)? != hexdigest(&raw)
            || !crate::fleet_state::equal(manifest.get("schemaVersion")?, &Value::integer(2))
        {
            return None;
        }
    } else {
        let archive = manifest.get("archiveSha256")?;
        if !hex64(archive)
            || receipt.get("runtimeArchiveSha256")? != archive
            || digest(&base, &format!("{id}.tar"), 8 * 1024 * 1024)? != text(archive)?
        {
            return None;
        }
    }
    let files = manifest.get("files")?;
    let Value::Object(pins) = files else {
        return None;
    };
    if pins.len() > 64 || !RUNTIME_FILES.iter().all(|name| files.contains_key(name)) {
        return None;
    }
    for (name, pin) in pins {
        if !hex64(pin) || digest(&runtime, name.as_str()?, 2 * 1024 * 1024)? != text(pin)? {
            return None;
        }
    }
    let package = decode(&read_bytes(
        &relative(&runtime, "package.json", false)?,
        16384,
    )?)
    .ok()?;
    (text(package.get("name")?)? == "nisi"
        && text(package.get("version")?)? == "0.2.0-private.0"
        && package.get("private")? == &Value::Bool(true))
        .then_some(receipt)
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn host_drift(home: &Path, root: &File, receipt: &Value) -> Option<Vec<&'static str>> {
    let files = receipt.get("files")?;
    if !matches!(files, Value::Object(pins) if pins.len() == NISI_V02_HOST_FILES.len()) {
        return None;
    }
    let mut drift = Vec::new();
    for &name in NISI_V02_HOST_FILES {
        let path = if name == "nisi_local.ts" {
            format!(".config/opencode/tools/{name}")
        } else {
            format!(".codex/skills/local-llm-orchestrator/scripts/{name}")
        };
        let pin = files.get(name)?;
        let expected = pin.get("afterSha256")?;
        if !hex64(expected) || text(pin.get("installedPath")?)? != home.join(&path).to_str()? {
            return None;
        }
        if digest(root, &path, 2 * 1024 * 1024).as_deref() != text(expected) {
            drift.push(name);
        }
    }
    Some(drift)
}

// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
pub(super) fn probe_nisi_v02_bridge(now: f64, home: &Path) -> Result<Value> {
    if !now.is_finite() {
        return Err(Error::new("VALUEERROR", "invalid probe bound"));
    }
    let observed = utc_iso(&Value::Float(now)).expect("bridge observation timestamp");
    let mut binding = "UNKNOWN";
    let mut drift = Vec::new();
    let mut status = "REFUSED";
    let mut detail = "Private Nisi Inference runtime or exact bridge script is not verified";
    let installed = nisi::open_directory(home)
        .ok()
        .and_then(|file| owned(file, true))
        .and_then(|root| Some((runtime_receipt(home, &root)?, root)));
    if let Some((receipt, root)) = installed {
        if let Some(names) = host_drift(home, &root, &receipt) {
            binding = if names.is_empty() {
                "VERIFIED"
            } else {
                "DRIFT"
            };
            drift = names;
        }
        let stamp = field(&receipt, "verifiedAt")
            .as_pystr()
            .filter(|s| s.len() <= 40)
            .and_then(json::PyStr::isoformat_text)
            .and_then(|s| observed_timestamp(&s));
        if text(field(&receipt, "status")) == Some("VERIFIED")
            && stamp.is_some_and(|s| s <= now + 60.0)
            && !drift.contains(&"nisi_bridge.mjs")
        {
            status = "UNAVAILABLE";
            detail = "Current private Nisi Inference bridge status unavailable";
        }
    }
    Ok(Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("kind", Value::string("agiw.nisi-v02.bridge-check.v1")),
        ("observedAt", Value::string(observed)),
        ("status", Value::string(status)),
        ("inventoryStatus", Value::string("UNKNOWN")),
        ("runtimeCount", Value::Null),
        ("modelCount", Value::Null),
        ("recoveryRequired", Value::Null),
        ("activationHostBinding", Value::string(binding)),
        ("modelInference", Value::string("NOT_RUN")),
        ("workflowAcceptance", Value::string("NOT_RUN")),
        ("releaseAcceptance", Value::string("NOT_ESTABLISHED")),
        ("detail", Value::string(detail)),
        (
            "driftedHostFiles",
            Value::Array(drift.into_iter().map(Value::string).collect()),
        ),
    ]))
}
