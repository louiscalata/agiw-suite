use crate::argparse::{self, ArgumentParser, Kind, Namespace, Parsed, Type};
use crate::fleet_local_pilot::{self as pilot, Pilot, PilotError};
use crate::json::{self, PyStr, Value};
use crate::process::ChildGuard;
use crate::py_int::PyInt;
use crate::python_str::{fsdecode, fsencode_with_message, int_from_str, repr, utf8_decode};
use crate::tool_programs::io_error;
use crate::{fleet, posix_path, sha256, tool_programs};
use agiw_posix_sys::peer_feed::finish_write;
use std::fs::{DirBuilder, File};
use std::io::{self, Write};
use std::net::TcpListener;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MODEL: &str = "agiw-owner-smoke";
const MODEL_ENV: &str = "AGIW_PILOT_MODEL_PATH";
const SERVER_ENV: &str = "AGIW_LLAMA_SERVER";
const FIVE_SECONDS: Duration = Duration::from_secs(5);
type Result<T> = std::result::Result<T, PilotError>;

#[derive(Clone, Copy)]
pub enum Program {
    Live,
    Arithmetic,
    Extraction,
}

impl Program {
    // tiny-live-once.py: def main()
    fn name(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Arithmetic => "arithmetic",
            Self::Extraction => "extraction",
        }
    }

    // tiny-arithmetic-once.py: def main()
    fn script(self) -> &'static str {
        match self {
            Self::Live => pilot::PROGRAMS[0],
            Self::Arithmetic => pilot::PROGRAMS[1],
            Self::Extraction => pilot::PROGRAMS[2],
        }
    }
}

pub struct Once<'a> {
    pub pilot: Pilot<'a>,
    pub port: Box<dyn FnMut() -> io::Result<u16> + 'a>,
    pub rss: Box<dyn FnMut(u32) -> Result<i128> + 'a>,
    pub monotonic: Box<dyn Fn() -> Duration + 'a>,
    pub sleep: Box<dyn FnMut(Duration) + 'a>,
    pub startup_limit: Duration,
    pub wait: fn(&mut Child, Duration) -> io::Result<Option<ExitStatus>>,
    pub terminate: fn(u32) -> io::Result<()>,
    pub close: fn(File) -> io::Result<()>,
}

// once_common.py: def finish_run(tag, proc, log, record)
fn error(code: &'static str, message: impl Into<String>) -> PilotError {
    PilotError {
        code,
        message: message.into(),
    }
}

// once_common.py: def finish_run(tag, proc, log, record)
fn describe(e: PilotError) -> String {
    let class = match e.code {
        fleet::REFUSED => "RefusedError",
        "RUNTIMEERROR" => "RuntimeError",
        "VALUEERROR" => "ValueError",
        "TYPEERROR" => "TypeError",
        "JSONDECODEERROR" => "JSONDecodeError",
        "UNICODEDECODEERROR" => "UnicodeDecodeError",
        "UNICODEENCODEERROR" => "UnicodeEncodeError",
        "RECURSIONERROR" => "RecursionError",
        "TIMEOUTEXPIRED" => "TimeoutExpired",
        "CALLEDPROCESSERROR" => "CalledProcessError",
        "BADSTATUSLINE" => "BadStatusLine",
        code => crate::service::os_error_class(code).unwrap_or(code),
    };
    format!("{class}: {}", e.message)
}

// once_common.py: def parse_args(program, description)
fn supplied<'a>(value: Option<&'a PyStr>, env: &'a Value, key: &str) -> Option<&'a PyStr> {
    value.filter(|v| !v.is_empty()).or_else(|| {
        env.get(key)
            .and_then(Value::as_pystr)
            .filter(|v| !v.is_empty())
    })
}

// once_common.py: def parse_args(program, description)
fn parse_args(program: Program, argv: &[PyStr], env: &Value, columns: Option<&str>) -> Parsed {
    let name = program.name();
    let description = format!(
        "One owner-supplied ephemeral CPU-only {name} smoke. Never touches existing servers."
    );
    let mut p = ArgumentParser::new(&format!("tiny-{name}-once.py"), Some(&description));
    p.add_argument(&["--model-path"], Kind::Store);
    p.add_argument(&["--llama-server"], Kind::Store);
    p.add_argument(&["--allow-tiny-model"], Kind::StoreTrue);
    let cap = p.add_argument(&["--rss-cap-mb"], Kind::Store);
    cap.type_func = Type::Int;
    cap.default = Some(argparse::Value::Int(PyInt::from_i128(4096)));
    p.add_argument(&["--program"], Kind::Store).default =
        Some(argparse::Value::Str(program.script().into()));
    let parsed = p.parse_py_args(argv, columns);
    if let Parsed::Namespace(args) = &parsed {
        for (arg, key) in [("model_path", MODEL_ENV), ("llama_server", SERVER_ENV)] {
            if supplied(args[arg].as_pystr(), env, key).is_none() {
                return p.error(
                    &format!("--{} or {key} is required", arg.replace('_', "-")),
                    argparse::terminal_columns(columns),
                );
            }
        }
    }
    parsed
}

// once_common.py: def resolve_server(value=None)
fn resolve(
    value: Option<&PyStr>,
    env: &Value,
    key: &str,
    required: &str,
    missing: &str,
) -> Result<PathBuf> {
    let raw = supplied(value, env, key).ok_or_else(|| error(fleet::REFUSED, required))?;
    let raw = posix_path::pure_text(raw);
    let path = posix_path::try_expanduser_text(&raw, env.get("HOME").and_then(Value::as_pystr))
        .map_err(|msg| error("VALUEERROR", msg))?;
    if raw.starts_with("~") && raw == path {
        return Err(error("RUNTIMEERROR", "Could not determine home directory."));
    }
    let path = PathBuf::from(fsencode_with_message(&path).map_err(|(c, m)| error(c, m))?);
    let absolute = std::path::absolute(path).map_err(|e| io_error(e, None))?;
    let path = crate::machine_state::resolve(&absolute)
        .map_err(|code| error(code, "embedded null byte"))?;
    if !path.is_file() {
        return Err(error(fleet::REFUSED, missing));
    }
    Ok(path)
}

// once_common.py: def resolve_server(value=None)
pub fn resolve_server(value: Option<&PyStr>, env: &Value) -> Result<PathBuf> {
    resolve(
        value,
        env,
        SERVER_ENV,
        "LLAMA_SERVER_REQUIRED",
        "LLAMA_SERVER_NOT_FILE",
    )
}

// once_common.py: def model_metadata(value, allow_tiny=False)
pub fn model_metadata(value: Option<&PyStr>, env: &Value, allow_tiny: bool) -> Result<Value> {
    let path = resolve(
        value,
        env,
        MODEL_ENV,
        "MODEL_PATH_REQUIRED",
        "MODEL_PATH_NOT_FILE",
    )?;
    let name = fsdecode(
        path.file_name()
            .ok_or_else(|| error(fleet::REFUSED, "MODEL_PATH_NOT_FILE"))?,
    );
    if name.contains("SmolLM2-135M") && !allow_tiny {
        return Err(error(
            fleet::REFUSED,
            "TINY_MODEL_REQUIRES_ALLOW_TINY_MODEL",
        ));
    }
    let file = File::open(&path).map_err(|e| io_error(e, Some(&path)))?;
    let digest = sha256::hexdigest_reader(&file).map_err(|e| io_error(e, None))?;
    finish_write(file).map_err(|e| io_error(e, None))?;
    let size = path.metadata().map_err(|e| io_error(e, Some(&path)))?.len();
    Ok(Value::object(vec![
        ("basename", Value::string(name)),
        ("size_bytes", Value::integer(size.into())),
        ("sha256", Value::string(digest)),
        ("path", Value::string(fsdecode(path.as_os_str()))),
    ]))
}

// once_common.py: def free_port()
fn free_port() -> io::Result<u16> {
    Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

// once_common.py: def started_utc()
fn started_utc(pilot: &Pilot<'_>) -> Result<String> {
    let ns = (pilot.time_ns)();
    let seconds = i64::try_from(ns / 1_000_000_000)
        .map_err(|_| error("VALUEERROR", "timestamp out of range"))?;
    let time = crate::civil_time::from_unix_seconds(seconds);
    let mut stamp = time.iso();
    stamp.pop();
    let micros = ns / 1000 % 1_000_000;
    if micros != 0 {
        stamp.push_str(&format!(".{micros:06}"));
    }
    Ok(stamp + "+00:00")
}

// once_common.py: def evidence_path(stem, suffix)
fn evidence_path(pilot: &Pilot<'_>, stem: &str, suffix: &str) -> Result<PathBuf> {
    let dir = pilot.root.join("evidence");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| io_error(e, Some(&dir)))?;
    Ok(dir.join(format!("{stem}-{}.{suffix}", (pilot.time_ns)())))
}

// once_common.py: def timestamped_marker(stem, text)
fn timestamped_marker(pilot: &Pilot<'_>, tag: &str, text: &str) -> Result<Value> {
    let path = evidence_path(pilot, tag, "marker")?;
    let mut file = File::create_new(&path).map_err(|e| io_error(e, Some(&path)))?;
    file.write_all(text.as_bytes())
        .and_then(|()| finish_write(file))
        .map_err(|e| io_error(e, None))?;
    Ok(Value::string(fsdecode(path.as_os_str())))
}

struct Server {
    proc: ChildGuard,
    log: File,
    command: String,
}

// once_common.py: def reap(proc, record)
fn command_text(cmd: &Command) -> String {
    let args = std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|s| repr(&fsdecode(s)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("Command '[{args}]'")
}

// once_common.py: def start_server(exe, model, port, tag)
fn start_server(
    pilot: &Pilot<'_>,
    exe: &Path,
    model: &Value,
    port: u16,
    tag: &str,
) -> Result<Server> {
    let path = model
        .get("path")
        .and_then(Value::as_pystr)
        .ok_or_else(|| error("VALUEERROR", "MODEL_PATH_REQUIRED"))?;
    let encode = |s| fsencode_with_message(s).map_err(|(c, m)| error(c, m));
    let mut cmd = Command::new(exe);
    cmd.arg("-m")
        .arg(encode(path)?)
        .args([
            "--alias",
            MODEL,
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--device",
            "none",
            "-ngl",
            "0",
            "--no-op-offload",
            "-t",
            "1",
            "-tb",
            "1",
            "--threads-http",
            "1",
            "-np",
            "1",
            "-c",
            "1024",
            "--slots",
            "--offline",
            "--no-warmup",
            "--no-webui",
            "--no-context-shift",
        ])
        .current_dir(pilot.root)
        .env_clear();
    let env = pilot::clean_env(pilot.root, pilot.env, false);
    if let Value::Object(entries) = &env {
        for (k, v) in entries {
            if let Some(s) = v.as_pystr() {
                cmd.env(encode(k)?, encode(s)?);
            }
        }
    }
    let path = evidence_path(pilot, &format!("{tag}-server"), "log")?;
    let log = File::create_new(&path).map_err(|e| io_error(e, Some(&path)))?;
    let command = command_text(&cmd);
    let launch = || -> io::Result<ChildGuard> {
        cmd.stdout(log.try_clone()?).stderr(log.try_clone()?);
        agiw_posix_sys::start_new_session(&mut cmd)?;
        agiw_posix_sys::subprocess::spawn(cmd, &[exe.to_owned()], false).map(ChildGuard)
    };
    match launch() {
        Ok(proc) => Ok(Server { proc, log, command }),
        Err(e) => {
            finish_write(log).map_err(|err| io_error(err, None))?;
            Err(io_error(e, Some(exe)))
        }
    }
}

// once_common.py: def wait_health(port, proc, record, cap_mb)
pub(crate) fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(1))
}

// once_common.py: def wait_health(port, proc, record, cap_mb)
fn sample_rss(pid: u32) -> Result<i128> {
    let pid = pid.to_string();
    let argv = ["/bin/ps", "-o", "rss=", "-p", &pid];
    let mut cmd = Command::new("/bin/ps");
    cmd.args(&argv[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = agiw_posix_sys::subprocess::spawn_closed(&mut cmd)
        .map(ChildGuard)
        .map_err(|e| io_error(e, Some(Path::new("/bin/ps"))))?;
    let output = tool_programs::collect_output(child, None, Instant::now() + FIVE_SECONDS)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                error(
                    "TIMEOUTEXPIRED",
                    format!("{} timed out after 5 seconds", command_text(&cmd)),
                )
            } else {
                io_error(e, None)
            }
        })?;
    let text = utf8_decode(&output.stdout).map_err(|msg| error("UNICODEDECODEERROR", msg))?;
    if !output.status.success() {
        let code = exit_code(output.status);
        return Err(error(
            "CALLEDPROCESSERROR",
            format!(
                "{} returned non-zero exit status {code}.",
                command_text(&cmd)
            ),
        ));
    }
    let raw = crate::python_str::strip(&text);
    int_from_str(raw).ok_or_else(|| {
        error(
            "VALUEERROR",
            format!("invalid literal for int() with base 10: {}", repr(raw)),
        )
    })
}

// once_common.py: def wait_health(port, proc, record, cap_mb)
fn wait_health(
    runtime: &mut Once<'_>,
    port: u16,
    child: &mut Child,
    record: &mut Value,
    cap: &PyInt,
) -> Result<()> {
    let deadline = (runtime.monotonic)().saturating_add(runtime.startup_limit);
    let cap_kb = cap.mul(&PyInt::from_i128(1024));
    let mut peak = 0;
    while (runtime.monotonic)() < deadline {
        if let Some(status) =
            (runtime.wait)(child, Duration::ZERO).map_err(|e| io_error(e, None))?
        {
            return Err(error(
                "RUNTIMEERROR",
                format!("SERVER_EXIT_{}", exit_code(status)),
            ));
        }
        let rss = (runtime.rss)(child.id())?;
        peak = peak.max(rss);
        record.set("peakSampledRssKB", Value::integer(peak));
        if PyInt::from_i128(rss) > cap_kb {
            return Err(error("RUNTIMEERROR", "MEMORY_CAP"));
        }
        if (runtime.pilot.getter)(&format!("http://127.0.0.1:{port}/health"))
            .is_ok_and(|v| v.get("status").and_then(Value::as_str) == Some("ok"))
        {
            return Ok(());
        }
        (runtime.sleep)(Duration::from_millis(200));
    }
    Err(error("RUNTIMEERROR", "STARTUP_TIMEOUT"))
}

// once_common.py: def get_health(port)
fn get_health(pilot: &mut Pilot<'_>, port: u16) -> Result<Value> {
    let mut get = |path: &str| (pilot.getter)(&format!("http://127.0.0.1:{port}{path}"));
    Ok(Value::object(vec![
        ("health", get("/health")?),
        ("models", get("/v1/models")?),
        ("slotsBefore", get("/slots")?),
    ]))
}

// once_common.py: def reap(proc, record)
fn terminate(pid: u32) -> io::Result<()> {
    let pid = i32::try_from(pid).map_err(|_| io::ErrorKind::InvalidInput)?;
    if pid <= 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    match agiw_posix_sys::kill(pid, agiw_posix_sys::SIGTERM) {
        Err(e) if e.raw_os_error() == Some(3) => Ok(()),
        result => result,
    }
}

// once_common.py: def reap(proc, record)
pub(crate) fn wait(child: &mut Child, timeout: Duration) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        let status = child.try_wait()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if status.is_some() || remaining.is_zero() {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(5).min(remaining));
    }
}

// once_common.py: def reap(proc, record)
fn reap(runtime: &Once<'_>, child: &mut Child, command: &str) -> Result<i32> {
    let io = |e| io_error(e, None);
    if let Some(status) = child.try_wait().map_err(io)? {
        return Ok(exit_code(status));
    }
    (runtime.terminate)(child.id()).map_err(io)?;
    if let Some(status) = (runtime.wait)(child, FIVE_SECONDS).map_err(io)? {
        return Ok(exit_code(status));
    }
    child.kill().map_err(io)?;
    (runtime.wait)(child, FIVE_SECONDS)
        .map_err(io)?
        .map(exit_code)
        .ok_or_else(|| {
            error(
                "TIMEOUTEXPIRED",
                format!("{command} timed out after 5 seconds"),
            )
        })
}

// once_common.py: def write_result(tag, record)
fn write_result(pilot: &Pilot<'_>, tag: &str, record: &Value) -> Result<String> {
    let path = evidence_path(pilot, &format!("{tag}-result"), "json")?;
    let text = pilot::emit(&json::dumps(
        record,
        json::Dumps {
            indent: Some(2),
            separators: json::INDENTED,
            sort_keys: false,
        },
    ));
    let mut file = File::create(&path).map_err(|e| io_error(e, Some(&path)))?;
    file.write_all(text.as_bytes())
        .and_then(|()| finish_write(file))
        .map_err(|e| io_error(e, None))?;
    Ok(text)
}

// once_common.py: def finish_run(tag, proc, log, record)
fn finish_run(
    runtime: &Once<'_>,
    tag: &str,
    server: Option<Server>,
    mut record: Value,
) -> Result<Parsed> {
    if let Some(Server {
        mut proc,
        log,
        command,
    }) = server
    {
        match reap(runtime, &mut proc.0, &command) {
            Ok(code) => {
                record.set("ownedProcessExitCode", Value::integer(code.into()));
                record.set("ownedProcessReaped", Value::Bool(true));
            }
            Err(e) => {
                record.set("ownedProcessReaped", Value::Bool(false));
                record.set("reapError", Value::string(describe(e)));
            }
        }
        drop(proc);
        if let Err(e) = (runtime.close)(log) {
            record.set("logError", Value::string(describe(io_error(e, None))));
        }
    }
    record.set("finishedUTC", Value::string(started_utc(&runtime.pilot)?));
    let stdout = write_result(&runtime.pilot, tag, &record)?;
    let completed = record
        .get("pilot")
        .and_then(|v| v.get("report"))
        .and_then(|v| v.get("outcome"))
        .and_then(Value::as_str)
        == Some("COMPLETED");
    let failed = !completed || record.contains_key("reapError") || record.contains_key("logError");
    Ok(Parsed::Exit {
        code: u8::from(failed),
        stdout,
        stderr: String::new(),
    })
}

// tiny-extraction-once.py: def main()
fn run(runtime: &mut Once<'_>, program: Program, args: Namespace) -> Result<Parsed> {
    let tag = format!("tiny-{}", program.name());
    let env = runtime.pilot.env;
    let model = model_metadata(
        args["model_path"].as_pystr(),
        env,
        args["allow_tiny_model"].as_bool(),
    )?;
    let exe = resolve_server(args["llama_server"].as_pystr(), env)?;
    let started = started_utc(&runtime.pilot)?;
    let mut record = Value::object(vec![
        ("startedUTC", Value::string(&started)),
        ("model", model.clone()),
        ("inferenceAttempted", Value::Bool(false)),
    ]);
    let mut server = None;
    let mut attempt = || -> Result<()> {
        let port = (runtime.port)().map_err(|e| io_error(e, None))?;
        let owned = server.insert(start_server(&runtime.pilot, &exe, &model, port, &tag)?);
        record.set("pid", Value::integer(owned.proc.0.id().into()));
        wait_health(
            runtime,
            port,
            &mut owned.proc.0,
            &mut record,
            args["rss_cap_mb"].as_int(),
        )?;
        record.set("health", get_health(&mut runtime.pilot, port)?);
        record.set(
            "marker",
            timestamped_marker(&runtime.pilot, &tag, &started)?,
        );
        record.set("inferenceAttempted", Value::Bool(true));
        let mut options = Value::Object(Vec::new());
        if !matches!(program, Program::Live) {
            options.set("program", Value::string(program.script()));
        }
        let url = format!("http://127.0.0.1:{port}/v1/chat/completions");
        record.set(
            "pilot",
            pilot::execute(&mut runtime.pilot, "live", &url, MODEL, &options)?,
        );
        Ok(())
    };
    if let Err(e) = attempt() {
        record.set("error", Value::string(describe(e)));
    }
    finish_run(runtime, &tag, server, record)
}

impl<'a> Once<'a> {
    // tiny-live-once.py: def main()
    pub fn new(pilot: Pilot<'a>) -> Self {
        let start = Instant::now();
        Self {
            pilot,
            port: Box::new(free_port),
            rss: Box::new(sample_rss),
            monotonic: Box::new(move || start.elapsed()),
            sleep: Box::new(std::thread::sleep),
            startup_limit: Duration::from_secs(25),
            wait,
            terminate,
            close: finish_write,
        }
    }

    // tiny-live-once.py: def main()
    pub fn run(&mut self, program: Program, argv: &[PyStr], columns: Option<&str>) -> Parsed {
        let parsed = parse_args(program, argv, self.pilot.env, columns);
        let Parsed::Namespace(args) = parsed else {
            return parsed;
        };
        match run(self, program, args) {
            Ok(exit) => exit,
            Err(e) if e.code == fleet::REFUSED => Parsed::Exit {
                code: 2,
                stdout: pilot::emit(&format!("BLOCKED: {}", e.message)),
                stderr: String::new(),
            },
            Err(e) => Parsed::Exit {
                code: 1,
                stdout: String::new(),
                stderr: pilot::emit(&describe(e)),
            },
        }
    }
}

// tiny-live-once.py: def main()
pub fn main(program: Program) -> ExitCode {
    let mut code = ExitCode::FAILURE;
    let spawned = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(crate::http::THREAD_STACK)
            .spawn_scoped(scope, || code = entry(program))
            .map(|_| ())
    });
    match spawned {
        Ok(()) => code,
        Err(e) => tool_programs::io_failure(e, None),
    }
}

// tiny-live-once.py: def main()
fn entry(program: Program) -> ExitCode {
    let argv = std::env::args_os()
        .skip(1)
        .map(|s| fsdecode(&s))
        .collect::<Vec<_>>();
    let columns = std::env::var("COLUMNS").ok();
    let mut env = tool_programs::pilot_env();
    for key in [MODEL_ENV, SERVER_ENV] {
        if let Some(value) = std::env::var_os(key) {
            env.set(key, Value::string(fsdecode(&value)));
        }
    }
    let checkout = match tool_programs::checkout_root() {
        Ok(root) => root,
        Err(exit) => return exit,
    };
    let root = checkout.join("preview-pilot");
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
    };
    let pilot = Pilot {
        checkout: &checkout,
        root: &root,
        env: &env,
        windows: false,
        run: &mut tool_programs::run_pilot,
        getter: &mut tool_programs::metadata,
        clock: &|| now().as_secs_f64(),
        time_ns: &|| now().as_nanos(),
        node_versions: Default::default(),
    };
    let mut runtime = Once::new(pilot);
    tool_programs::finish_pilot(runtime.run(program, &argv, columns.as_deref()))
}
