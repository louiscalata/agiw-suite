use crate::json::{self, PyStr, Value};
use crate::python_str::{fsdecode, fsencode, splitlines, strip};
use crate::secret_scan::contains_secret;
use agiw_posix_sys::tempfile;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{PipeReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub const CALL_ENV: &str = "AGIW_FREE_POOL_CALL";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolRefused(pub &'static str);

// agiw-suite, agiw/free_pool_lane.py: def _map_exit(code)
pub fn map_exit(code: Option<i32>) -> &'static str {
    match code {
        Some(2) => "KEY_REFUSED",
        Some(4) => "HTTP_REFUSED",
        Some(5) => "RESPONSE_INVALID",
        Some(6) => "MODEL_REFUSED",
        Some(7) => "PAYER_REFUSED",
        Some(8) => "CONTENT_GATE_REFUSED",
        Some(9) => "CREDIT_EXHAUSTED",
        Some(10) => "BUDGET_REFUSED",
        Some(11) => "CLIENT_TIMEOUT",
        _ => "CALLER_REFUSED",
    }
}

// CPython 3.13, Lib/shutil.py: def _access_check(fn, mode)
fn executable_file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| !meta.is_dir() && agiw_posix_sys::access_executable(path))
}

// POSIX.1-2017, confstr(_CS_PATH) as returned by the platform C library
#[cfg(target_os = "macos")]
pub const CS_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
#[cfg(not(target_os = "macos"))]
pub const CS_PATH: &str = "/bin:/usr/bin";

// CPython 3.13, Lib/shutil.py: def which(cmd, mode=os.F_OK | os.X_OK, path=None)
pub fn which(name: &str, path_variable: Option<&str>) -> Option<String> {
    which_text(name, &PyStr::from(path_variable.unwrap_or(CS_PATH)))?
        .into_string()
        .ok()
}

// CPython 3.13, Lib/shutil.py: def which(cmd, mode=os.F_OK | os.X_OK, path=None)
pub(crate) fn which_text(name: &str, search: &PyStr) -> Option<PyStr> {
    if search.is_empty() {
        return None;
    }
    if name.starts_with('/') {
        return executable_file(Path::new(name)).then(|| PyStr::from(name));
    }
    let mut seen = std::collections::HashSet::new();
    for mut directory in search.split(':') {
        if !seen.insert(directory.clone()) {
            continue;
        }
        if !directory.is_empty() && !directory.ends_with("/") {
            directory.push('/');
        }
        let candidate = directory + name;
        if crate::python_str::fsencode(&candidate)
            .is_ok_and(|path| executable_file(Path::new(&path)))
        {
            return Some(candidate);
        }
    }
    None
}

// agiw-suite, agiw/free_pool_lane.py: def resolve_free_pool_call(configured=None, env=None)
pub fn resolve_free_pool_call(configured: Option<&PyStr>) -> Result<Option<PathBuf>, PoolRefused> {
    resolve_with(configured, |name| {
        std::env::var_os(name).map(|v| fsdecode(&v))
    })
}

// free_pool_lane.py: def resolve_free_pool_call(configured=None, env=None)
pub(crate) fn resolve_with(
    configured: Option<&PyStr>,
    environment: impl Fn(&str) -> Option<PyStr>,
) -> Result<Option<PathBuf>, PoolRefused> {
    let value = configured.cloned().or_else(|| environment(CALL_ENV));
    let explicit = value.map(|v| v.strip()).filter(|v| !v.is_empty());
    let script = if let Some(value) = &explicit {
        crate::posix_path::try_expanduser_text(value, environment("HOME").as_ref()).ok()
    } else {
        let search = environment("PATH").unwrap_or_else(|| CS_PATH.into());
        which_text("free_pool_call.py", &search).or_else(|| which_text("free_pool_call", &search))
    };
    let Some(script) = script.and_then(|s| fsencode(&s).ok()) else {
        return Ok(None);
    };
    let path = crate::posix_path::absolute_path(Path::new(&script))
        .map_err(|(code, _)| PoolRefused(code))?;
    Ok((explicit.is_none() || path.is_file()).then_some(path))
}

const HOST_VARS: [&str; 5] = [
    "PATH",
    "HOME",
    "CODEX_API_FREE_POOL_ENV",
    "OPENAI_FREE_POOL_API_KEY",
    "TMPDIR",
];

pub const KEY_FD_ENV: &str = "OPENAI_FREE_POOL_KEY_FD";
const KEY_FD_LIMIT: usize = 4096;

// agiw/free_pool_lane.py: def _prepare_key_fd(environ=None)
pub struct KeyFd(PipeReader);

impl KeyFd {
    pub fn open(host: &[(OsString, OsString)]) -> std::io::Result<Option<Self>> {
        let Some(key) = host
            .iter()
            .find(|(name, _)| name == "OPENAI_FREE_POOL_API_KEY")
            .map(|(_, value)| value)
            .filter(|value| !value.is_empty())
        else {
            return Ok(None);
        };
        let payload = key.as_encoded_bytes();
        if payload.is_empty() || payload.len() > KEY_FD_LIMIT {
            return Ok(None);
        }
        let (reader, mut writer) = std::io::pipe()?;
        agiw_posix_sys::set_nonblocking(&writer)?;
        writer.write_all(payload)?;
        drop(writer);
        Ok(Some(Self(reader)))
    }

    pub fn raw(&self) -> i32 {
        self.0.as_raw_fd()
    }
}

pub fn key_fd_from_env<T: AsRef<std::ffi::OsStr>>(env: &[(T, T)]) -> Option<i32> {
    env.iter()
        .find(|(name, _)| name.as_ref() == KEY_FD_ENV)
        .and_then(|(_, value)| value.as_ref().to_str())
        .and_then(|text| text.parse().ok())
        .filter(|fd| *fd >= 3)
}

// agiw-suite, agiw/free_pool_lane.py: def _child_env(workdir=None, env_file=None, environ=None)
pub fn child_env(
    workdir: Option<&Path>,
    host: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)> {
    let get = |key: &str| host.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let mut env = vec![("PATH".into(), get("PATH").unwrap_or_default())];
    for name in ["HOME", "CODEX_API_FREE_POOL_ENV"] {
        if let Some(value) = get(name).filter(|v| !v.is_empty()) {
            env.push((name.into(), value));
        }
    }
    if let Some(tmp) = workdir
        .map(|p| p.as_os_str().to_owned())
        .or_else(|| get("TMPDIR"))
    {
        env.push(("TMPDIR".into(), tmp));
    }
    env
}

// agiw/free_pool_lane.py: def _child_env(workdir=None, env_file=None, environ=None)
pub fn host_environment() -> Vec<(OsString, OsString)> {
    HOST_VARS
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name.into(), value)))
        .collect()
}

// agiw-suite, agiw/free_pool_lane.py: def _write_prompt(workdir, text)
pub fn write_prompt(workdir: &Path, text: &str) -> std::io::Result<PathBuf> {
    let path = workdir.join("prompt.txt");
    let mut handle = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    handle.write_all(text.as_bytes())?;
    agiw_posix_sys::peer_feed::finish_write(handle)?;
    Ok(path)
}

#[cfg(target_os = "linux")]
const O_NONBLOCK: i32 = 0o4000;
#[cfg(target_os = "macos")]
const O_NONBLOCK: i32 = 0x0004;

#[derive(Clone, Copy)]
enum Func {
    Lstat,
    Open,
    Islink,
    Scandir,
    Unlink,
    Rmdir,
}

enum Step {
    Lstat(PathBuf, Option<Rc<File>>),
    Close(Rc<File>),
    Rmdir(PathBuf, Option<Rc<File>>),
}

enum Raised {
    Os(Func, std::io::Error),
    Type(PoolRefused),
}

// agiw-suite, agiw/free_pool_lane.py: def retry(func, path, _exc)
fn retry(func: Func, path: &Path) -> Result<(), PoolRefused> {
    drop(std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(0o700),
    ));
    match func {
        Func::Lstat => drop(std::fs::symlink_metadata(path)),
        Func::Open => return Err(PoolRefused("TYPEERROR")),
        Func::Islink => {}
        Func::Scandir => drop(std::fs::read_dir(path)),
        Func::Unlink => drop(std::fs::remove_file(path)),
        Func::Rmdir => drop(std::fs::remove_dir(path)),
    }
    Ok(())
}

// CPython 3.13, Lib/shutil.py: def _rmtree_safe_fd(stack, onexc)
fn descend(path: &Path, parent: Option<Rc<File>>, stack: &mut Vec<Step>) -> Result<(), Raised> {
    let (dev, ino, opened) = if let Some(dir) = &parent {
        let name = path
            .file_name()
            .ok_or_else(|| Raised::Os(Func::Lstat, std::io::ErrorKind::InvalidInput.into()))?;
        let original = agiw_posix_sys::peer_feed::stat_at(dir, name)
            .map_err(|e| Raised::Os(Func::Lstat, e))?;
        (
            original.dev,
            original.ino,
            agiw_posix_sys::openat_read(dir, name, true),
        )
    } else {
        let original = std::fs::symlink_metadata(path).map_err(|e| Raised::Os(Func::Lstat, e))?;
        (
            original.dev(),
            original.ino(),
            File::options()
                .read(true)
                .custom_flags(O_NONBLOCK)
                .open(path),
        )
    };
    let opened = Rc::new(opened.map_err(|e| Raised::Os(Func::Open, e))?);
    let fstat = opened.metadata();
    let same = matches!(&fstat, Ok(meta) if meta.dev() == dev && meta.ino() == ino);
    if same {
        stack.push(Step::Rmdir(path.to_path_buf(), parent));
    }
    stack.push(Step::Close(opened.clone()));
    match fstat {
        Err(error) => return Err(Raised::Os(Func::Islink, error)),
        Ok(_) if !same => {
            return Err(Raised::Os(
                Func::Islink,
                std::io::Error::other("Cannot call rmtree on a symbolic link"),
            ))
        }
        Ok(_) => {}
    }
    let entries = tempfile::scandir(&opened).map_err(|e| Raised::Os(Func::Scandir, e))?;
    for (name, directory) in entries {
        let fullname = path.join(&name);
        if directory {
            stack.push(Step::Lstat(fullname, Some(opened.clone())));
            continue;
        }
        match tempfile::unlink_at(&opened, &name) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => retry(Func::Unlink, &fullname).map_err(Raised::Type)?,
        }
    }
    Ok(())
}

// CPython 3.13, Lib/shutil.py: def _rmtree_safe_fd(stack, onexc)
fn rmtree_safe_fd(step: Step, stack: &mut Vec<Step>) -> Result<(), PoolRefused> {
    let (func, path, top, error) = match step {
        Step::Close(opened) => {
            drop(opened);
            return Ok(());
        }
        Step::Rmdir(path, parent) => {
            let result = match &parent {
                Some(dir) => tempfile::rmdir_at(dir, path.file_name().unwrap_or_default()),
                None => std::fs::remove_dir(&path),
            };
            match result {
                Ok(()) => return Ok(()),
                Err(error) => (Func::Rmdir, path, parent.is_none(), error),
            }
        }
        Step::Lstat(path, parent) => {
            let top = parent.is_none();
            match descend(&path, parent, stack) {
                Ok(()) => return Ok(()),
                Err(Raised::Type(refused)) => return Err(refused),
                Err(Raised::Os(func, error)) => (func, path, top, error),
            }
        }
    };
    if error.kind() == std::io::ErrorKind::NotFound && !top {
        return Ok(());
    }
    retry(func, &path)
}

// agiw-suite, agiw/free_pool_lane.py: def _cleanup(workdir)
pub fn cleanup(workdir: &Path) -> Result<(), PoolRefused> {
    let mut stack = vec![Step::Lstat(workdir.to_path_buf(), None)];
    while let Some(step) = stack.pop() {
        rmtree_safe_fd(step, &mut stack)?;
    }
    Ok(())
}

// agiw-suite, agiw/free_pool_lane.py: def _json_object(stdout)
pub fn json_object(stdout: &str) -> Result<Option<Value>, PoolRefused> {
    decode_object(stdout).map_err(|_| PoolRefused("RECURSIONERROR"))
}

// free_pool_lane.py: def _json_object(stdout)
pub(crate) fn decode_object(stdout: &str) -> Result<Option<Value>, String> {
    let text = strip(stdout);
    let lines: Vec<&str> = splitlines(text)
        .into_iter()
        .map(strip)
        .filter(|line| !line.is_empty())
        .collect();
    let mut candidates = vec![text];
    if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
        candidates.push(last);
        candidates.push(first);
    }
    for candidate in candidates {
        match json::decode_with_hooks(candidate, json::LOADS_UNIQUE_FINITE, 0) {
            Ok(value @ Value::Object(_)) => return Ok(Some(value)),
            Err(("RECURSIONERROR", message)) => return Err(message),
            _ => {}
        }
    }
    Ok(None)
}

// agiw-suite, agiw/free_pool_lane.py: def _token(value, pattern=r"[A-Za-z0-9][A-Za-z0-9_.:-]{0,255}")
pub fn token(value: Option<&Value>, punctuation: &str, tail: usize) -> Result<String, PoolRefused> {
    let Some(text) = value.and_then(Value::as_str) else {
        return Err(PoolRefused("RESPONSE_INVALID"));
    };
    let mut chars = text.chars();
    let head_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest: Vec<char> = chars.collect();
    if head_ok
        && rest.len() <= tail
        && rest
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || punctuation.contains(*c))
    {
        Ok(text.to_owned())
    } else {
        Err(PoolRefused("RESPONSE_INVALID"))
    }
}

// agiw-suite, agiw/free_pool_lane.py: def _usage_counts(usage, fields)
pub fn usage_counts(usage: Option<&Value>, fields: &[&str]) -> Result<Value, PoolRefused> {
    let Some(usage @ Value::Object(_)) = usage else {
        return Err(PoolRefused("RESPONSE_INVALID"));
    };
    let mut counts = Value::Object(Vec::new());
    for field in fields {
        let value = usage.get(field).cloned().unwrap_or(Value::Null);
        match &value {
            Value::Integer(lexeme) if !lexeme.starts_with('-') => counts.set(*field, value),
            _ => return Err(PoolRefused("RESPONSE_INVALID")),
        }
    }
    Ok(counts)
}

// CPython 3.13, Objects/boolobject.c: x or y
fn either<'a>(data: &'a Value, first: &str, second: &str) -> Option<&'a Value> {
    match data.get(first) {
        Some(value) if value.truthy() => Some(value),
        _ => data.get(second),
    }
}

// agiw-suite, agiw/free_pool_lane.py: def _script_fields(data)
pub fn script_fields(data: &Value) -> Result<Value, PoolRefused> {
    let invalid = PoolRefused("RESPONSE_INVALID");
    let text = data
        .get("output_text")
        .and_then(Value::as_str)
        .filter(|s| !strip(s).is_empty())
        .ok_or(invalid)?;
    let served = token(either(data, "model", "model_served"), "_.:-", 255)?;
    let response_id = token(either(data, "response_id", "id"), "_.:-", 255)?;
    if contains_secret(&served) || contains_secret(&response_id) || contains_secret(text) {
        return Err(PoolRefused("SECRET_VALUE_REFUSED"));
    }
    let usage = data.get("usage");
    let mut counts = usage_counts(usage, &["input_tokens", "output_tokens", "total_tokens"])?;
    for (field, detail) in [
        ("input_tokens_details", "cached_tokens"),
        ("output_tokens_details", "reasoning_tokens"),
    ] {
        if let Some(inner) = usage.and_then(|u| u.get(field)) {
            counts.set(field, usage_counts(Some(inner), &[detail])?);
        }
    }
    let mut result = Value::object(vec![
        ("model_served", Value::string(served)),
        ("response_id", Value::string(response_id)),
        ("output_text", Value::string(text)),
        ("usage", counts),
    ]);
    let billing_payer = match data.get("billing") {
        Some(billing @ Value::Object(_)) => billing.get("payer").cloned(),
        _ => None,
    };
    let payer = if data.contains_key("payer") {
        data.get("payer").cloned()
    } else {
        billing_payer
    };
    if let Some(payer) = payer.filter(|p| *p != Value::Null) {
        result.set("payer", Value::string(token(Some(&payer), "._-", 32)?));
    }
    Ok(result)
}

// agiw-suite, agiw/orchestrator_mcp.py: def _mkdir_private(path)
pub fn mkdir_private(path: &Path) -> Result<(), PoolRefused> {
    let created = match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(|error| {
                    PoolRefused(crate::fleet::io_error_code(error.kind()).unwrap_or("OSERROR"))
                })?;
                std::fs::DirBuilder::new().mode(0o700).create(path)
            } else {
                Err(error)
            }
        }
        Err(error) => Err(error),
    };
    if created.is_err() && !path.is_dir() {
        return Err(PoolRefused(
            crate::fleet::io_error_code(created.err().unwrap().kind()).unwrap_or("OSERROR"),
        ));
    }
    drop(std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(0o700),
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        match json::loads(text, json::LOADS) {
            json::Parsed::Value(v) => v,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn json_object_candidates() {
        assert_eq!(
            json_object("noise\n{\"a\":1}\n"),
            Ok(Some(parse("{\"a\":1}")))
        );
        assert_eq!(
            json_object("{\"a\":1}\nnoise"),
            Ok(Some(parse("{\"a\":1}")))
        );
        assert_eq!(json_object("{\"a\":1,\"a\":2}"), Ok(None));
        assert_eq!(json_object("{\"a\":NaN}"), Ok(None));
        assert_eq!(json_object(""), Ok(None));
        assert_eq!(
            json_object(&"[".repeat(json::DEPTH_LIMIT + 1)),
            Err(PoolRefused("RECURSIONERROR"))
        );
    }

    #[test]
    fn script_fields_contract() {
        let data = parse(
            "{\"output_text\":\"hi\",\"model\":\"gpt-5.6-terra\",\"id\":\"resp_1\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2,\"total_tokens\":3,\"output_tokens_details\":{\"reasoning_tokens\":0}},\"billing\":{\"payer\":\"openai\"}}",
        );
        let fields = script_fields(&data).expect("valid");
        assert_eq!(
            json::dumps(&fields, json::DUMPS_COMPACT),
            "{\"model_served\":\"gpt-5.6-terra\",\"response_id\":\"resp_1\",\"output_text\":\"hi\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2,\"total_tokens\":3,\"output_tokens_details\":{\"reasoning_tokens\":0}},\"payer\":\"openai\"}"
        );
        let mut bad = data.clone();
        bad.set(
            "usage",
            parse("{\"input_tokens\":true,\"output_tokens\":2,\"total_tokens\":3}"),
        );
        assert_eq!(script_fields(&bad), Err(PoolRefused("RESPONSE_INVALID")));
        let mut null_payer = data;
        null_payer.set("payer", Value::Null);
        assert!(script_fields(&null_payer)
            .expect("valid")
            .get("payer")
            .is_none());
    }

    #[test]
    fn which_matches_shutil() {
        assert_eq!(which("sh", Some("")), None);
        assert_eq!(which("sh", Some("/bin//")), Some("/bin//sh".to_string()));
        assert_eq!(
            which("sh", Some("/nonexistent:/bin")),
            Some("/bin/sh".to_string())
        );
        assert_eq!(which("no-such-program-here", None), None);
    }

    #[test]
    fn exit_codes() {
        assert_eq!(map_exit(Some(7)), "PAYER_REFUSED");
        assert_eq!(map_exit(None), "CALLER_REFUSED");
        assert_eq!(map_exit(Some(1)), "CALLER_REFUSED");
    }

    #[test]
    fn child_env_is_minimal() {
        let host = vec![
            ("PATH".into(), "/bin".into()),
            ("HOME".into(), OsString::new()),
            ("SECRET".into(), "x".into()),
            ("TMPDIR".into(), "/t".into()),
        ];
        assert_eq!(
            child_env(None, &host),
            vec![
                (OsString::from("PATH"), OsString::from("/bin")),
                (OsString::from("TMPDIR"), OsString::from("/t"))
            ]
        );
    }

    #[test]
    // agiw/free_pool_lane.py: def _child_env(workdir=None, env_file=None, environ=None)
    fn key_fd_carries_the_parent_key() {
        let host = vec![(
            OsString::from("OPENAI_FREE_POOL_API_KEY"),
            OsString::from("fixture-only-key"),
        )];
        let pipe = KeyFd::open(&host).unwrap().expect("pipe");
        let mut buf = [0_u8; 32];
        let n = std::io::Read::read(&mut &pipe.0, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"fixture-only-key");
        assert!(pipe.raw() >= 3);
    }

    #[test]
    // agiw/free_pool_lane.py: def _child_env(workdir=None, env_file=None, environ=None)
    fn child_env_forwards_free_pool_not_paid_key() {
        let entry = |name: &str, value: &str| (OsString::from(name), OsString::from(value));
        let host = vec![
            entry("PATH", "/bin"),
            entry("HOME", "/Users/me"),
            entry("OPENAI_API_KEY", "sk-paid"),
            entry("CODEX_API_FREE_POOL_ENV", "/tmp/free.env"),
            entry("OPENAI_FREE_POOL_API_KEY", "sk-free"),
            entry("SECRET", "x"),
        ];
        assert_eq!(
            child_env(None, &host),
            vec![
                entry("PATH", "/bin"),
                entry("HOME", "/Users/me"),
                entry("CODEX_API_FREE_POOL_ENV", "/tmp/free.env"),
            ]
        );
        let empty = vec![
            entry("PATH", "/bin"),
            entry("OPENAI_API_KEY", "sk-paid"),
            entry("CODEX_API_FREE_POOL_ENV", ""),
            entry("OPENAI_FREE_POOL_API_KEY", ""),
        ];
        assert_eq!(child_env(None, &empty), vec![entry("PATH", "/bin")]);
    }
}
