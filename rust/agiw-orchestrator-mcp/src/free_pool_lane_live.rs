use crate::argparse::{self, ArgumentParser, Kind, Parsed};
use crate::free_pool_lane::{self as lane, PoolRefused};
use crate::json::{self, PyStr, Value};
use crate::python_str::{fs_text, fsdecode, fsencode, strip, universal_newlines};
use crate::secret_scan::{check_text, contains_secret, TextRefusal};
use crate::{posix_path, process, sha256, tool_programs, urandom};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_CHARS: usize = 400_000;
const DEFAULT_LANE: &str = "agiw-free-pool-lane";
const KINDS: [&str; 6] = [
    "small_patch",
    "large_change",
    "review",
    "docs_text",
    "extraction",
    "long_context",
];
const INVALID: PoolRefused = PoolRefused("REQUEST_INVALID");
const INPUT: PoolRefused = PoolRefused("INPUT_UNAVAILABLE");
const CALLER: PoolRefused = PoolRefused("CALLER_UNAVAILABLE");
const RESPONSE: PoolRefused = PoolRefused("RESPONSE_INVALID");
const ARGUMENT: PoolRefused = PoolRefused("ARGUMENT_REFUSED");
type Result<T> = std::result::Result<T, PoolRefused>;
type RunResult<T> = std::result::Result<T, RunError>;

enum RunError {
    Refused(PoolRefused),
    Raised(String),
}

impl From<PoolRefused> for RunError {
    // free_pool_lane.py: def run(self, request, prompt)
    fn from(error: PoolRefused) -> Self {
        Self::Refused(error)
    }
}

struct Route<'a> {
    project: &'a str,
    source: &'a str,
    tier: &'a str,
    model: &'static str,
    kind: Option<&'a str>,
    lane: &'a str,
}

// free_pool_lane.py: def _check_route(request)
fn check_route(request: &Value) -> Result<Route<'_>> {
    if !matches!(request, Value::Object(_)) {
        return Err(INVALID);
    }
    let field = |name: &str| request.get(name).and_then(Value::as_str);
    let project = field("project")
        .filter(|v| matches!(*v, "nisi" | "jaryo" | "opos" | "agiw-suite"))
        .ok_or(PoolRefused("PROJECT_REFUSED"))?;
    let source = field("source")
        .filter(|v| matches!(*v, "code" | "spec"))
        .ok_or(PoolRefused("SOURCE_REFUSED"))?;
    let (tier, model) = match field("tier") {
        Some(t @ ("general" | "mini")) => (t, "gpt-5.4-mini"),
        Some("hard") => ("hard", "gpt-6.2-astra"),
        _ => return Err(PoolRefused("TIER_REFUSED")),
    };
    let kind = match request.get("kind") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|s| KINDS.contains(s))
                .ok_or(PoolRefused("KIND_REFUSED"))?,
        ),
    };
    let lane = match request.get("lane") {
        None | Some(Value::Null) => DEFAULT_LANE,
        Some(value) => value
            .as_str()
            .filter(|s| {
                let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
                s.len() <= 64
                    && s.bytes().next().is_some_and(alnum)
                    && s.bytes().all(|b| alnum(b) || b"._-".contains(&b))
            })
            .ok_or(PoolRefused("LANE_REFUSED"))?,
    };
    Ok(Route {
        project,
        source,
        tier,
        model,
        kind,
        lane,
    })
}

// free_pool_lane.py: def _check_name(name)
fn check_name(name: &PyStr) -> Result<&str> {
    if name.strip().is_empty() || name.codepoints().any(|c| c < 32) {
        return Err(INVALID);
    }
    let base = fs_text(name, Some(char::REPLACEMENT_CHARACTER))
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.'])
        .to_lowercase();
    if base.is_empty() {
        return Err(INVALID);
    }
    if matches!(base.as_str(), ".env" | ".netrc" | ".npmrc" | ".pypirc")
        || [".env.", "id_rsa", "id_ed25519", "credentials", "secrets"]
            .iter()
            .any(|p| base.starts_with(p))
        || [".pem", ".key", ".p12", ".pfx", ".token"]
            .iter()
            .any(|p| base.ends_with(p))
        || base.contains(".keychain")
    {
        return Err(PoolRefused("SECRET_FILE_REFUSED"));
    }
    if base.ends_with(".log") {
        return Err(PoolRefused("RAW_LOG_REFUSED"));
    }
    if contains_secret(name) {
        return Err(PoolRefused("SECRET_VALUE_REFUSED"));
    }
    name.as_str().ok_or(INVALID)
}

struct Checked<'a> {
    route: Route<'a>,
    body: String,
    parts: Vec<(String, String)>,
}

// free_pool_lane.py: def _checked_input(request, extra_parts=())
fn checked_input<'a>(request: &'a Value, extra_parts: &[Value]) -> Result<Checked<'a>> {
    let route = check_route(request)?;
    let Value::Object(fields) = request else {
        return Err(INVALID);
    };
    if fields.iter().any(|(k, _)| {
        !matches!(
            k.as_str(),
            Some("project" | "source" | "tier" | "parts" | "kind" | "lane")
        )
    }) {
        return Err(INVALID);
    }
    let Some(Value::Array(parts)) = request.get("parts") else {
        return Err(INVALID);
    };
    let mut remaining = MAX_CHARS;
    let mut checked = Vec::new();
    for part in parts.iter().chain(extra_parts) {
        if !matches!(part, Value::Object(pairs) if pairs.len() == 2) {
            return Err(INVALID);
        }
        let text = part.get("text").and_then(Value::as_pystr).ok_or(INVALID)?;
        let name = check_name(part.get("name").and_then(Value::as_pystr).ok_or(INVALID)?)?;
        remaining = remaining
            .checked_sub(text.len())
            .ok_or(PoolRefused("SIZE_REFUSED"))?;
        checked.push((name, text));
    }
    let mut body = String::new();
    let mut parts = Vec::new();
    for (name, text) in checked {
        let text = text.as_str().ok_or(INVALID)?;
        if !parts.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(text);
        parts.push((name.to_owned(), text.to_owned()));
    }
    if strip(&body).is_empty() {
        return Err(PoolRefused("EMPTY_REFUSED"));
    }
    match check_text(&body) {
        Some(TextRefusal::SecretValue) => Err(PoolRefused("SECRET_VALUE_REFUSED")),
        Some(TextRefusal::RawLog) => Err(PoolRefused("RAW_LOG_REFUSED")),
        None => Ok(Checked { route, body, parts }),
    }
}

// free_pool_lane.py: def check_content(request)
pub fn check_content(request: &Value) -> Result<()> {
    checked_input(request, &[]).map(drop)
}

// free_pool_lane.py: def _with_prompt(request, prompt, name="prompt")
fn with_prompt<'a>(request: &'a Value, prompt: &Value, name: &str) -> Result<Checked<'a>> {
    let extra = Value::object(vec![
        ("name", Value::string(name)),
        ("text", prompt.as_pystr().map_or(Value::Null, Value::string)),
    ]);
    let mut checked = checked_input(request, &[extra])?;
    if strip(prompt.as_str().ok_or(INVALID)?).is_empty() {
        return Err(PoolRefused("EMPTY_REFUSED"));
    }
    checked.parts.pop();
    Ok(checked)
}

// free_pool_lane.py: def _load_part(filename, limit=MAX_CHARS)
fn read_part(mut file: File, limit: usize) -> Result<String> {
    let mut bytes = Vec::new();
    let mut start = 0;
    let mut remaining = limit;
    loop {
        let mut chunk = vec![0; (remaining + 1).max(8192)];
        let n = file.read(&mut chunk).map_err(|_| INPUT)?;
        bytes.extend_from_slice(&chunk[..n]);
        let tail = &bytes[start..];
        let decoded = match std::str::from_utf8(tail) {
            Ok(text) => text,
            Err(e) if e.error_len().is_none() && n > 0 => {
                std::str::from_utf8(&tail[..e.valid_up_to()]).map_err(|_| INPUT)?
            }
            Err(_) => return Err(INPUT),
        };
        let decoded = if n > 0 {
            decoded.strip_suffix('\r').unwrap_or(decoded)
        } else {
            decoded
        };
        remaining = remaining
            .checked_sub(decoded.chars().count())
            .ok_or(PoolRefused("SIZE_REFUSED"))?;
        start += decoded.len();
        if n == 0 {
            return String::from_utf8(bytes).map_err(|_| INPUT);
        }
    }
}

// free_pool_lane.py: def _load_part(filename, limit=MAX_CHARS)
fn load_part(filename: &PyStr, limit: usize) -> Result<Value> {
    let path = posix_path::pure_text(filename);
    let name = path.split('/').next_back().unwrap_or_default();
    let name = check_name(&name)?;
    let target = PathBuf::from(fsencode(&path).map_err(|_| INPUT)?)
        .canonicalize()
        .map_err(|_| INPUT)?;
    check_name(&fsdecode(target.file_name().unwrap_or_default()))?;
    if !target.is_file() {
        return Err(INPUT);
    }
    let text = read_part(File::open(target).map_err(|_| INPUT)?, limit)?;
    Ok(Value::object(vec![
        ("name", Value::string(name)),
        ("text", Value::string(text)),
    ]))
}

struct Workdir(PathBuf);

impl Drop for Workdir {
    // free_pool_lane.py: def _cleanup(workdir)
    fn drop(&mut self) {
        let _ = lane::cleanup(&self.0);
    }
}

pub struct FreePoolLane<'a> {
    timeout_s: Value,
    env_file: Option<OsString>,
    free_pool_call: Option<PyStr>,
    host: Option<&'a [(OsString, OsString)]>,
}

impl<'a> FreePoolLane<'a> {
    // free_pool_lane.py: def __init__(self, api_key_source=None, opener=None, timeout_s=300, *, env_file=None, free_pool_call=None)
    pub fn new(
        timeout_s: Value,
        env_file: Option<OsString>,
        free_pool_call: Option<PyStr>,
        host: Option<&'a [(OsString, OsString)]>,
    ) -> Self {
        Self {
            timeout_s,
            env_file,
            free_pool_call,
            host,
        }
    }

    // free_pool_lane.py: def _child_env(workdir=None, env_file=None, environ=None)
    fn environment(&self, name: &str) -> Option<PyStr> {
        let Some(host) = self.host else {
            return std::env::var_os(name).map(|v| fsdecode(&v));
        };
        host.iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| fsdecode(v))
    }

    // free_pool_lane.py: def _command(script)
    fn command(script: &Path) -> Command {
        if !script
            .as_os_str()
            .as_encoded_bytes()
            .last_chunk::<3>()
            .is_some_and(|s| s.eq_ignore_ascii_case(b".py"))
        {
            return Command::new(script);
        }
        let python = lane::which(
            "python3",
            Some("/Library/Developer/CommandLineTools/usr/bin:/usr/bin:/bin"),
        )
        .unwrap_or_else(|| "/usr/bin/python3".into());
        let mut command = Command::new(python);
        command.arg(script);
        command
    }

    // free_pool_lane.py: def _invoke(self, script, body, request, model)
    fn invoke(
        &self,
        script: &Path,
        input: &Checked<'_>,
        timeout: Duration,
        seconds: &str,
    ) -> RunResult<Value> {
        let workdir = match self.host {
            Some(host) => urandom::mkdtemp_with("agiw-pool-", |name| {
                host.iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
            }),
            None => urandom::mkdtemp("agiw-pool-"),
        }
        .map(Workdir)
        .map_err(|(code, message)| {
            let class = crate::cli::class(code);
            let prefix = if code == "FILENOTFOUNDERROR"
                && message.starts_with("No usable temporary directory")
            {
                "[Errno 2] "
            } else {
                ""
            };
            RunError::Raised(format!("{class}: {prefix}{message}\n"))
        })?;
        let prompt = lane::write_prompt(&workdir.0, &input.body).map_err(|e| {
            RunError::Raised(format!("{}\n", crate::agiw_monitor::startup_error(&e)))
        })?;
        let route = &input.route;
        let mut command = Self::command(script);
        command
            .arg(prompt)
            .args(match route.kind {
                Some(kind) => ["--kind", kind],
                None => ["--model", route.model],
            })
            .args([
                "--lane",
                route.lane,
                "--project",
                route.project,
                "--source",
                route.source,
                "--private",
                "--timeout",
                seconds,
                "--max-output",
                "400",
            ]);
        if route.tier == "hard" {
            command.arg("--hard");
        }
        let owned_host;
        let host = match self.host {
            Some(host) => host,
            None => {
                owned_host = lane::host_environment();
                &owned_host
            }
        };
        let env = lane::child_env(Some(&workdir.0), host);
        command
            .current_dir(&workdir.0)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = &self.env_file {
            command.env("CODEX_API_FREE_POOL_ENV", path);
        }
        let key_fd = lane::KeyFd::open(host).map_err(|_| CALLER)?;
        if let Some(fd) = &key_fd {
            command.env(lane::KEY_FD_ENV, fd.raw().to_string());
        }
        let paths = process::executable_list(&command, false);
        let child = process::ChildGuard(
            agiw_posix_sys::subprocess::spawn_keeping(
                command,
                &paths,
                false,
                key_fd.as_ref().map(lane::KeyFd::raw),
            )
            .map_err(|_| CALLER)?,
        );
        let deadline = Instant::now().checked_add(timeout).ok_or(CALLER)?;
        let output = tool_programs::collect_output(child, None, deadline).map_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                PoolRefused("CLIENT_TIMEOUT")
            } else {
                CALLER
            }
        })?;
        if !output.status.success() {
            return Err(PoolRefused(lane::map_exit(output.status.code())).into());
        }
        let stdout = universal_newlines(&String::from_utf8_lossy(&output.stdout));
        let data = lane::decode_object(&stdout)
            .map_err(|message| RunError::Raised(format!("RecursionError: {message}\n")))?
            .ok_or(RESPONSE)?;
        lane::script_fields(&data).map_err(Into::into)
    }

    // free_pool_lane.py: def run(self, request, prompt)
    fn complete(&self, request: &Value, prompt: &Value, receipt: &mut Value) -> RunResult<()> {
        let input = with_prompt(request, prompt, "prompt")?;
        let prompt = prompt.as_str().ok_or(INVALID)?;
        let invalid_timeout = PoolRefused("TIMEOUT_REFUSED");
        let (timeout, seconds) = match &self.timeout_s {
            Value::Integer(n) => (n.parse::<f64>().map_err(|_| invalid_timeout)?, n.clone()),
            Value::Float(n) => (*n, json::float_repr(*n)),
            _ => return Err(invalid_timeout.into()),
        };
        if !timeout.is_finite() || timeout <= 0.0 {
            return Err(invalid_timeout.into());
        }
        let timeout = Duration::try_from_secs_f64(timeout).map_err(|_| invalid_timeout)?;
        let script = lane::resolve_with(self.free_pool_call.as_ref(), |key| self.environment(key))?
            .ok_or(CALLER)?;
        let route = &input.route;
        for (key, value) in [
            ("project", route.project),
            ("tier", route.tier),
            ("source", route.source),
            ("lane", route.lane),
        ] {
            receipt.set(key, Value::string(value));
        }
        if let Some(kind) = route.kind {
            receipt.set("task_kind", Value::string(kind));
        } else {
            receipt.set("model_requested", Value::string(route.model));
        }
        receipt.set(
            "prompt_sha256",
            Value::string(sha256::hexdigest(prompt.as_bytes())),
        );
        receipt.set(
            "parts",
            Value::Array(
                input
                    .parts
                    .iter()
                    .map(|(name, text)| {
                        Value::object(vec![
                            ("name", Value::string(name)),
                            ("sha256", Value::string(sha256::hexdigest(text.as_bytes()))),
                            ("chars", Value::integer(text.chars().count() as i128)),
                        ])
                    })
                    .collect(),
            ),
        );
        let result = self.invoke(&script, &input, timeout, &seconds)?;
        let output = result
            .get("output_text")
            .and_then(Value::as_str)
            .ok_or(RESPONSE)?;
        if output.contains(prompt)
            || input
                .parts
                .iter()
                .any(|(_, text)| !strip(text).is_empty() && output.contains(text))
        {
            return Err(PoolRefused("OUTPUT_ECHO_REFUSED").into());
        }
        if result.get("payer").and_then(Value::as_str) != Some("openai") {
            for key in ["model_served", "response_id"] {
                receipt.set(key, result.get(key).cloned().ok_or(RESPONSE)?);
            }
            return Err(PoolRefused("PAYER_REFUSED").into());
        }
        let Value::Object(fields) = &result else {
            return Err(RESPONSE.into());
        };
        for (key, value) in fields {
            receipt.set(key, value.clone());
        }
        receipt.set("outcome", Value::string("COMPLETED"));
        Ok(())
    }

    // free_pool_lane.py: def run(self, request, prompt)
    pub fn run(&self, request: &Value, prompt: &Value) -> Value {
        self.run_with_error(request, prompt).0
    }

    // free_pool_lane.py: def run(self, request, prompt)
    fn run_with_error(&self, request: &Value, prompt: &Value) -> (Value, Option<String>) {
        let mut receipt = Value::object(vec![
            ("kind", Value::string("agiw.free-pool-receipt.v1")),
            ("project", Value::Null),
            ("tier", Value::Null),
            ("source", Value::Null),
            ("lane", Value::Null),
            ("task_kind", Value::Null),
            ("model_requested", Value::Null),
            ("model_served", Value::Null),
            ("response_id", Value::Null),
            ("prompt_sha256", Value::Null),
            ("parts", Value::Array(Vec::new())),
            ("output_text", Value::string("")),
            ("usage", Value::Null),
            ("outcome", Value::string("BLOCKED")),
            ("code", Value::Null),
        ]);
        let (code, error) = match self.complete(request, prompt, &mut receipt) {
            Ok(()) => ("OK", None),
            Err(RunError::Refused(e)) => (e.0, None),
            Err(RunError::Raised(message)) => (CALLER.0, Some(message)),
        };
        receipt.set("code", Value::string(code));
        (receipt, error)
    }
}

// free_pool_lane.py: def main(argv=None)
fn parser() -> ArgumentParser {
    let description = "Send reviewed project code or specs to the Codex Free Pool.

Calls go through free_pool_call.py so its budget ceiling, credit-exhausted
fail-closed path, and model routing apply. This module never calls the
Responses API directly and never stores a key. The source label is a caller
attestation, not provenance detection. The content filter is a backstop, not a
substitute for reviewing files before submission.";
    let mut parser = ArgumentParser::new("free_pool_lane.py", Some(description));
    parser.add_argument(&["--project"], Kind::Store).required = true;
    let source = parser.add_argument(&["--source"], Kind::Store);
    source.required = true;
    source.choices = Some(vec!["code".into(), "spec".into()]);
    parser.add_argument(&["--tier"], Kind::Store).required = true;
    parser.add_argument(&["--kind"], Kind::Store).choices = Some(KINDS.map(String::from).into());
    parser.add_argument(&["--lane"], Kind::Store).default =
        Some(argparse::Value::Str(DEFAULT_LANE.into()));
    parser
        .add_argument(&["--prompt-file"], Kind::Store)
        .required = true;
    parser.add_argument(&["--part"], Kind::Append).default =
        Some(argparse::Value::List(Vec::new()));
    parser.add_argument(&["--env-file"], Kind::Store);
    parser.add_argument(&["--free-pool-call"], Kind::Store);
    parser.add_argument(&["--dry-run"], Kind::StoreTrue);
    parser
}

// free_pool_lane.py: def main(argv=None)
fn execute(args: &argparse::Namespace) -> Result<(u8, String)> {
    let field = |name: &str| args.get(name).and_then(argparse::Value::as_pystr);
    let mut request = Value::object(vec![("parts", Value::Array(Vec::new()))]);
    for name in ["project", "tier", "source", "kind", "lane"] {
        if let Some(value) = field(name).filter(|s| name != "lane" || *s != DEFAULT_LANE) {
            request.set(name, Value::string(value));
        }
    }
    check_route(&request)?;
    let prompt = load_part(field("prompt_file").ok_or(ARGUMENT)?, MAX_CHARS)?;
    let text = prompt.get("text").ok_or(INVALID)?;
    let mut remaining = MAX_CHARS - text.as_pystr().ok_or(INVALID)?.len();
    let mut parts = Vec::new();
    if let Some(argparse::Value::List(paths)) = args.get("part") {
        for path in paths {
            let part = load_part(path.as_pystr().ok_or(ARGUMENT)?, remaining)?;
            remaining -= part
                .get("text")
                .and_then(Value::as_pystr)
                .ok_or(INVALID)?
                .len();
            parts.push(part);
        }
    }
    request.set("parts", Value::Array(parts));
    if matches!(args.get("dry_run"), Some(argparse::Value::Bool(true))) {
        let name = prompt.get("name").and_then(Value::as_str).ok_or(INVALID)?;
        with_prompt(&request, text, name)?;
        return Ok((0, "OK\n".into()));
    }
    let lane = FreePoolLane::new(
        Value::integer(300),
        field("env_file")
            .map(fsencode)
            .transpose()
            .map_err(|_| ARGUMENT)?,
        field("free_pool_call").cloned(),
        None,
    );
    let (receipt, error) = lane.run_with_error(&request, text);
    if let Some(message) = error {
        return Ok((1, message));
    }
    let code = if receipt.get("outcome").and_then(Value::as_str) == Some("COMPLETED") {
        0
    } else {
        2
    };
    let options = json::Dumps {
        sort_keys: false,
        ..json::DUMPS_DEFAULT_SORTED
    };
    Ok((code, json::dumps(&receipt, options) + "\n"))
}

// free_pool_lane.py: def main(argv=None)
pub fn main(argv: &[PyStr], columns: Option<&str>) -> (u8, String) {
    match parser().parse_py_args(argv, columns) {
        Parsed::Namespace(args) => execute(&args).unwrap_or_else(|e| (2, format!("{}\n", e.0))),
        Parsed::Exit {
            code: 0, stdout, ..
        } => (0, stdout),
        Parsed::Exit { .. } => (2, "ARGUMENT_REFUSED\n".into()),
    }
}
