use crate::argparse::{self, ArgumentParser, Help, Kind, Type};
use crate::json::{self, Value};
use crate::mem_guard::{
    self, memory_block, source_note, EXIT_REFUSED, HOOK_MAX, SWAP_CONFIRM_SECONDS,
};
use crate::mem_guard_common::{bytes_or_none, clean_text, Error, GIB};
use crate::mem_guard_hooks::hook_match;
use crate::mem_guard_policy::{self as policy, admit, classify, Decision, SwapEvidence};
use crate::mem_guard_probes::LevelFile;
use crate::mem_guard_registry::Registry;
use crate::mem_guard_watchdog::{job_summary, LiveWatchdog};
use crate::tool_programs::{finish_buffered_to, WatchOutput};
use std::io::{Read, Write};
use std::path::Path;

const DUMPS: json::Dumps = json::Dumps {
    sort_keys: false,
    ..json::DUMPS_DEFAULT_SORTED
};

pub struct Context<O: Write, E: Write> {
    pub state_root: std::path::PathBuf,
    pub clock: fn() -> f64,
    pub registry: Registry,
    pub stdout: O,
    pub stderr: E,
}

impl<O: Write, E: Write> Context<O, E> {
    // mem_guard.py: def out(self, text)
    fn finish(&mut self, code: i32, stdout: &str, stderr: &str) -> i32 {
        finish_buffered_to(
            code,
            stdout.as_bytes(),
            stderr.as_bytes(),
            &mut self.stdout,
            &mut self.stderr,
        )
    }

    // mem_guard.py: def out(self, text)
    pub fn out(&mut self, text: &str) -> i32 {
        self.finish(0, &format!("{text}\n"), "")
    }

    // mem_guard.py: def journal(self)
    pub fn journal(&self, event: &Value) -> Result<bool, Error> {
        crate::mem_guard_events::journal_at(
            &self.state_root.join("events.jsonl"),
            event,
            self.clock,
            crate::mem_guard_events::JOURNAL_MAX,
        )
    }
}

// mem_guard.py: def _job_summary(job)
fn resume_event(why: &str, resumed: &[Value]) -> Value {
    Value::object(vec![
        ("type", Value::string("resume")),
        ("why", Value::string(why)),
        (
            "jobs",
            Value::Array(resumed.iter().map(job_summary).collect()),
        ),
    ])
}

// mem_guard.py: def _resume_overdue(ctx, *, strict=False)
pub fn resume_overdue<O: Write, E: Write>(
    ctx: &mut Context<O, E>,
    strict: bool,
) -> Result<Vec<Value>, Error> {
    let resumed = match ctx.registry.resume_overdue() {
        Ok(resumed) => resumed,
        Err(error) if strict => return Err(error),
        Err(_) => return Ok(Vec::new()),
    };
    if !resumed.is_empty() {
        ctx.journal(&resume_event("overdue", &resumed))?;
    }
    Ok(resumed)
}

// mem_guard.py: def main(argv=None, ctx=None)
fn uncaught(stderr: &mut impl Write, error: Error) -> i32 {
    let result = match error {
        Error::OverflowError => writeln!(
            stderr,
            "Traceback (most recent call last):\nOverflowError: {}",
            error.text()
        ),
        Error::ValueError(code) => writeln!(stderr, "{code}"),
        Error::OSError { filename: None, .. } => {
            writeln!(stderr, "{}: {}", error.os_error_class(), error.text())
        }
        _ => writeln!(stderr, "{}", error.text()),
    };
    if result.is_ok() {
        1
    } else {
        120
    }
}

// mem_guard.py: def _cmd_register(ctx, args)
pub fn cmd_register<O: Write, E: Write>(
    ctx: &mut Context<O, E>,
    pid: &Value,
    label: &Value,
    as_json: bool,
) -> i32 {
    let entry = match ctx.registry.register(pid, label) {
        Ok(entry) => entry,
        Err(error @ (Error::ValueError(_) | Error::OverflowError)) => {
            return uncaught(&mut ctx.stderr, error)
        }
        Err(error) => {
            let text = error.text();
            let diagnostic = format!("mem-guard: register failed: {text}\n");
            let output = if as_json {
                let report = Value::object(vec![
                    ("ok", Value::Bool(false)),
                    (
                        "error",
                        Value::string(clean_text(Some(&Value::string(text)), 300)),
                    ),
                ]);
                json::dumps(&report, DUMPS) + "\n"
            } else {
                String::new()
            };
            return ctx.finish(1, &output, &diagnostic);
        }
    };
    if as_json {
        let mut report = Value::object(vec![("ok", Value::Bool(true))]);
        for key in ["pid", "startTime", "comm", "label"] {
            report.set(key, entry.get(key).expect("registered entry").clone());
        }
        ctx.out(&json::dumps(&report, DUMPS))
    } else {
        let line = format!(
            "registered pid {} ({})",
            crate::mem_guard_common::py_str(entry.get("pid")),
            crate::mem_guard_common::py_str(entry.get("label"))
        );
        ctx.out(&line)
    }
}

// mem_guard.py: def _cmd_unregister(ctx, args)
pub fn cmd_unregister<O: Write, E: Write>(ctx: &mut Context<O, E>, pid: &Value) -> i32 {
    let shown = crate::mem_guard_common::py_str(Some(pid));
    match ctx.registry.unregister(pid) {
        Err(error @ (Error::ValueError(_) | Error::OverflowError)) => {
            uncaught(&mut ctx.stderr, error)
        }
        Err(error) => ctx.finish(
            1,
            "",
            &format!("mem-guard: unregister failed: {}\n", error.text()),
        ),
        Ok(true) => ctx.out(&format!("unregistered pid {shown}")),
        Ok(false) => ctx.out(&format!("pid {shown} was not registered")),
    }
}

// mem_guard.py: def _cmd_resume_all(ctx)
pub fn cmd_resume_all<O: Write, E: Write>(ctx: &mut Context<O, E>) -> Result<i32, Error> {
    let resumed = match ctx.registry.resume(None, 2.0) {
        Ok(resumed) => resumed,
        Err(error @ (Error::ValueError(_) | Error::OverflowError)) => return Err(error),
        Err(error) => {
            return Ok(ctx.finish(
                1,
                "",
                &format!("mem-guard: resume failed: {}\n", error.text()),
            ));
        }
    };
    if !resumed.is_empty() {
        ctx.journal(&resume_event("manual", &resumed))?;
    }
    let count = resumed.len();
    let output = format!(
        "resumed {count} paused job{}\n",
        if count == 1 { "" } else { "s" }
    );
    let stuck: Vec<String> = resumed
        .iter()
        .flat_map(|job| match job.get("failed") {
            Some(Value::Array(pids)) => pids.clone(),
            _ => Vec::new(),
        })
        .map(|pid| crate::mem_guard_common::py_str(Some(&pid)))
        .collect();
    if stuck.is_empty() {
        return Ok(ctx.finish(0, &output, ""));
    }
    let shown: Vec<&str> = stuck.iter().take(10).map(String::as_str).collect();
    let diagnostic = format!(
        "mem-guard: could not continue {} process{} ({}); they stay recorded, run resume-all again\n",
        stuck.len(),
        if stuck.len() == 1 { "" } else { "es" },
        shown.join(", ")
    );
    Ok(ctx.finish(1, &output, &diagnostic))
}

// agiw-suite, mem_guard.py: def _parser() -> argparse.ArgumentParser
pub fn parser() -> ArgumentParser {
    let mut parser = ArgumentParser::new(
        "mem-guard",
        Some("mem-guard: the memory safeguard rail for this Mac (AGIW suite / Inference Monitor)."),
    );
    parser.add_subparsers("command", true);
    let status = parser.add_parser(
        "status",
        Some("level, reasons, numbers, consumers, paused jobs"),
    );
    status.add_argument(&["--json"], Kind::StoreTrue);
    let admit = parser.add_parser("admit", Some("exit 0 admitted, 75 refused"));
    let need_gb = admit.add_argument(&["--need-gb"], Kind::Store);
    need_gb.type_func = Type::Float;
    need_gb.required = true;
    admit.add_argument(&["--kind"], Kind::Store).choices =
        Some(vec!["light".to_string(), "heavy".to_string()]);
    let wait = admit.add_argument(&["--wait"], Kind::Store);
    wait.type_func = Type::Float;
    wait.default = Some(argparse::Value::Float(0.0));
    admit.add_argument(&["--label"], Kind::Store).default =
        Some(argparse::Value::Str(json::PyStr::new()));
    let register = parser.add_parser("register", Some("make a job we started pausable"));
    let pid = register.add_argument(&["--pid"], Kind::Store);
    pid.type_func = Type::Int;
    pid.required = true;
    register.add_argument(&["--label"], Kind::Store).required = true;
    register.add_argument(&["--json"], Kind::StoreTrue).help =
        Help::Text("print the entry (or the error) as JSON".to_string());
    let unregister = parser.add_parser(
        "unregister",
        Some("forget a job (resumes it first if paused)"),
    );
    let pid = unregister.add_argument(&["--pid"], Kind::Store);
    pid.type_func = Type::Int;
    pid.required = true;
    parser.add_parser("resume-all", Some("SIGCONT everything mem-guard paused"));
    parser.add_parser(
        "resume-overdue",
        Some("SIGCONT paused jobs past their limit or whose pauser is gone"),
    );
    let watch = parser.add_parser("watch", Some("foreground watchdog loop"));
    let interval = watch.add_argument(&["--interval"], Kind::Store);
    interval.type_func = Type::Float;
    interval.default = Some(argparse::Value::Float(2.0));
    let ticks = watch.add_argument(&["--ticks"], Kind::Store);
    ticks.type_func = Type::Int;
    ticks.default = Some(argparse::Value::Int(crate::py_int::PyInt::from_i128(0)));
    ticks.help = Help::Suppress;
    parser.add_parser(
        "hook",
        Some("Claude Code PreToolUse hook (reads JSON on stdin)"),
    );
    parser
}

pub trait Inputs {
    // mem_guard.py: def cfg(self)
    fn cfg(&self) -> Result<&Value, Error>;

    // mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
    fn read(&self, gpu: Option<&Value>) -> Result<Value, Error>;

    // mem_guard_probes.py: def consumers(self, models=None, gpu_alloc_bytes=None)
    fn consumers(&self, gpu: Option<&Value>) -> Vec<Value>;

    // mem_guard.py: def _default_gpu()
    fn gpu(&self) -> Option<Value>;

    // mem_guard.py: def __init__(self, *, state_root=None, config_path=None, cfg=None, probes=None, registry=None, notifier=None, clock=None, sleep=None, gpu=None, stdin=None, stdout=None, stderr=None)
    fn sleep(&self, seconds: f64);

    // mem_guard.py: def notifier(self)
    fn notifier(&self) -> Option<fn(&str, &str)> {
        None
    }

    // mem_guard.py: def _cmd_watch(ctx, interval, ticks)
    fn interrupted(&self) -> bool {
        false
    }
}

// mem_guard.py: def level_file(self)
pub fn level_file(root: &Path, clock: fn() -> f64, cfg: &Value) -> LevelFile {
    let age = "level_file_max_age_seconds";
    let max_age = crate::mem_guard_common::number(cfg.get(age))
        .unwrap_or_else(|| policy::setting(&policy::default_config(), age));
    LevelFile::new(
        root.join("level.json"),
        max_age,
        clock,
        agiw_posix_sys::getuid(),
    )
}

impl<O: Write, E: Write> Context<O, E> {
    // mem_guard.py: def _cmd_admit(ctx, need_gb, kind, wait, label)
    fn refusal(&self, via: &str, label: &str, decision: &Decision) -> Result<bool, Error> {
        self.journal(&Value::object(vec![
            ("type", Value::string("refusal")),
            ("via", Value::string(via)),
            ("label", Value::string(label)),
            ("kind", Value::string(decision.kind)),
            ("needBytes", Value::integer(decision.need_bytes)),
            ("level", Value::string(decision.level)),
            ("reason", Value::string(&decision.reason)),
        ]))
    }
}

// mem_guard.py: def _read_and_publish(ctx, gpu=None)
fn read_and_publish(
    inputs: &dyn Inputs,
    file: &LevelFile,
    gpu: Option<&Value>,
) -> Result<Value, Error> {
    let state = inputs.read(gpu)?;
    file.write(&state)?;
    Ok(state)
}

// mem_guard.py: def _cmd_status(ctx, as_json)
pub fn cmd_status<O: Write, E: Write>(
    ctx: &mut Context<O, E>,
    inputs: &dyn Inputs,
    as_json: bool,
) -> Result<i32, Error> {
    let gpu = inputs.gpu();
    let cfg = inputs.cfg()?;
    let state = read_and_publish(
        inputs,
        &level_file(&ctx.state_root, ctx.clock, cfg),
        gpu.as_ref(),
    )?;
    let (level, _) = classify(&state, Some(cfg), None)?;
    let consumers = if level == "ok" {
        Vec::new()
    } else {
        inputs.consumers(state.get("gpuAllocBytes"))
    };
    let block = memory_block(
        &state,
        Some(cfg),
        &consumers,
        &ctx.registry.paused()?,
        None,
        None,
        false,
    )?;
    let text = if as_json {
        if !crate::mem_guard_common::finite(&block) {
            return Err(Error::ValueError("VALUEERROR"));
        }
        json::dumps(
            &block,
            json::Dumps {
                indent: Some(2),
                ..json::DUMPS_INDENT_1
            },
        )
    } else {
        crate::python_str::fs_text(&mem_guard::status_text(&block), None)
    };
    Ok(ctx.finish(mem_guard::status_exit(level), &(text + "\n"), ""))
}

// mem_guard.py: def _cmd_admit(ctx, need_gb, kind, wait, label)
pub fn cmd_admit<O: Write, E: Write>(
    ctx: &mut Context<O, E>,
    inputs: &dyn Inputs,
    need_gb: f64,
    kind: Option<&str>,
    wait: f64,
    label: &str,
) -> Result<i32, Error> {
    let mut bytes = (need_gb * GIB as f64) as i128;
    if need_gb > 0.0 && bytes == 0 {
        bytes = 1;
    }
    let need = Value::integer(bytes);
    let deadline = (ctx.clock)() + wait;
    let cfg = policy::cfg(Some(inputs.cfg()?));
    let file = level_file(&ctx.state_root, ctx.clock, &cfg);
    loop {
        let mut state = read_and_publish(inputs, &file, None)?;
        let mut decision = admit(&need, kind, &state, Some(&cfg), None);
        if !decision.allowed && decision.kind == "heavy" && policy::swap_only_tight(&state, &cfg)? {
            let first = state;
            let first_at = (ctx.clock)();
            inputs.sleep(SWAP_CONFIRM_SECONDS);
            state = read_and_publish(inputs, &file, None)?;
            let last_at = (ctx.clock)();
            let evidence = SwapEvidence {
                first: &first,
                second: &state,
                window_seconds: last_at - first_at,
                age_seconds: (ctx.clock)() - last_at,
            };
            decision = admit(&need, kind, &state, Some(&cfg), Some(&evidence));
        }
        if decision.allowed {
            return Ok(ctx.out(&format!(
                "admitted: {}{}",
                decision.reason,
                source_note(&state)?
            )));
        }
        let remaining = deadline - (ctx.clock)();
        if remaining <= 0.0 {
            ctx.refusal("admit", label, &decision)?;
            return Ok(ctx.finish(
                EXIT_REFUSED,
                &format!("refused: {}{}\n", decision.reason, source_note(&state)?),
                "",
            ));
        }
        inputs.sleep(remaining.min(2.0));
    }
}

// mem_guard.py: def show(events)
fn show(stdout: &mut impl Write, events: &[Value]) -> Result<(), Error> {
    for event in events {
        let line = crate::mem_guard_common::encode(event, false).map_err(Error::ValueError)?;
        stdout
            .write_all((line + "\n").as_bytes())
            .map_err(|error| {
                if error.raw_os_error().is_some() {
                    crate::mem_guard_common::os_error(&error, None, None)
                } else {
                    Error::RegistryError(error.to_string())
                }
            })?;
    }
    Ok(())
}

// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
pub fn cmd_watch<O: Write, E: Write>(
    mut ctx: Context<O, E>,
    inputs: &dyn Inputs,
    interval: f64,
    ticks: u64,
) -> Result<i32, Error> {
    let cfg = inputs.cfg()?;
    let file = level_file(&ctx.state_root, ctx.clock, cfg);
    let mut watchdog = LiveWatchdog::new(ctx.registry, Some(cfg), ctx.clock, inputs.notifier())?;
    let mut stdout = WatchOutput::new(ctx.stdout);
    show(&mut stdout, &watchdog.startup_events)?;
    let result = (|| {
        let mut count = 0;
        while !inputs.interrupted() {
            let mut state = inputs.read(None)?;
            if inputs.interrupted() {
                break;
            }
            file.write(&state)?;
            let (level, _) = classify(&state, Some(cfg), None)?;
            let consumers = if matches!(level, "tight" | "critical") {
                let gpu = bytes_or_none(inputs.gpu().as_ref()).map(Value::integer);
                if inputs.interrupted() {
                    break;
                }
                state.set("gpuAllocBytes", gpu.clone().unwrap_or(Value::Null));
                inputs.consumers(gpu.as_ref())
            } else {
                Vec::new()
            };
            let block = memory_block(
                &state,
                Some(cfg),
                &consumers,
                &watchdog.registry.paused()?,
                None,
                None,
                false,
            )?;
            if inputs.interrupted() {
                break;
            }
            let events = watchdog.tick_with_consumers(
                &block,
                || inputs.consumers(block.get("gpuAllocBytes")),
                || inputs.interrupted(),
            );
            if inputs.interrupted() {
                break;
            }
            show(&mut stdout, &events)?;
            if ticks == 0 {
                stdout.progress();
            }
            count += 1;
            if ticks != 0 && count >= ticks {
                break;
            }
            inputs.sleep(interval);
        }
        Ok(0)
    })();
    show(&mut stdout, &watchdog.close(2.0))?;
    if let Err(error) = stdout.flush() {
        if let Err(failure) = result {
            uncaught(&mut ctx.stderr, failure);
        }
        let _ = crate::agiw_program::flush_error(&error, &mut ctx.stderr);
        return Ok(120);
    }
    result
}

// mem_guard.py: def _cmd_hook(ctx)
fn hook_io_code(error: std::io::Error) -> &'static str {
    match error.raw_os_error() {
        Some(_) => crate::fleet::os_error_code(&error),
        None => "OSERROR",
    }
}

// mem_guard.py: def _read_stdin(stream, limit)
fn read_stdin(stream: impl Read, limit: usize) -> Result<Vec<u8>, &'static str> {
    let mut raw = Vec::new();
    stream
        .take(limit as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(hook_io_code)?;
    Ok(raw)
}

// mem_guard.py: def _cmd_hook(ctx)
fn check_hook<O: Write, E: Write>(
    ctx: &mut Context<O, E>,
    inputs: &dyn Inputs,
    stdin: impl Read,
) -> Result<i32, &'static str> {
    let raw = read_stdin(stdin, HOOK_MAX)?;
    if inputs.interrupted() {
        return Err("KEYBOARDINTERRUPT");
    }
    let payload = mem_guard::hook_payload(&raw)?;
    if hook_match(&payload)?.is_none() {
        return Ok(0);
    }
    resume_overdue(ctx, true).map_err(|error| error.code())?;
    let cfg = inputs.cfg().map_err(|error| error.code())?;
    let state = inputs.read(None).map_err(|error| error.code())?;
    if inputs.interrupted() {
        return Err("KEYBOARDINTERRUPT");
    }
    let _ = level_file(&ctx.state_root, ctx.clock, cfg).write(&state);
    let Some((decision, what)) = mem_guard::hook_decide(&payload, &state, Some(cfg))? else {
        return Ok(0);
    };
    let gpu = bytes_or_none(inputs.gpu().as_ref()).map(Value::integer);
    if inputs.interrupted() {
        return Err("KEYBOARDINTERRUPT");
    }
    let consumers = inputs.consumers(gpu.as_ref());
    if inputs.interrupted() {
        return Err("KEYBOARDINTERRUPT");
    }
    ctx.refusal("hook", &what, &decision)
        .map_err(|error| error.code())?;
    writeln!(
        ctx.stderr,
        "{}",
        crate::python_str::fs_text(&mem_guard::hook_message(&decision, &what, &consumers), None)
    )
    .map_err(hook_io_code)?;
    Ok(2)
}

// mem_guard.py: def _cmd_hook(ctx)
pub fn cmd_hook<O: Write, E: Write>(
    ctx: &mut Context<O, E>,
    inputs: &dyn Inputs,
    stdin: impl Read,
) -> i32 {
    match check_hook(ctx, inputs, stdin) {
        Ok(code) => code,
        Err(_) => {
            let _ = writeln!(
                ctx.stderr,
                "mem-guard refused: hook check unavailable; check memory status and retry."
            );
            2
        }
    }
}

// mem_guard.py: def main(argv=None, ctx=None)
pub fn main<O: Write, E: Write>(
    argv: &[String],
    ctx: Context<O, E>,
    inputs: &dyn Inputs,
    stdin: impl Read,
    columns: Option<&str>,
) -> i32 {
    let args = argv.iter().map(json::PyStr::from).collect::<Vec<_>>();
    main_unicode(&args, ctx, inputs, stdin, columns)
}

// mem_guard.py: def main(argv=None, ctx=None)
pub fn main_unicode<O: Write, E: Write>(
    argv: &[json::PyStr],
    mut ctx: Context<O, E>,
    inputs: &dyn Inputs,
    stdin: impl Read,
    columns: Option<&str>,
) -> i32 {
    if argv.first().is_some_and(|arg| arg == "hook") {
        return cmd_hook(&mut ctx, inputs, stdin);
    }
    let args = match parser().parse_py_args(argv, columns) {
        argparse::Parsed::Namespace(args) => args,
        argparse::Parsed::Exit {
            code,
            stdout,
            stderr,
        } => {
            return ctx.finish(i32::from(code), &stdout, &stderr);
        }
    };
    run_command(args, ctx, inputs)
}

// mem_guard.py: def main(argv=None, ctx=None)
pub fn run_command<O: Write, E: Write>(
    args: argparse::Namespace,
    mut ctx: Context<O, E>,
    inputs: &dyn Inputs,
) -> i32 {
    let command = args["command"].as_str().expect("command");
    if matches!(
        command,
        "status" | "admit" | "register" | "unregister" | "resume-overdue"
    ) {
        let resumed = match resume_overdue(&mut ctx, false) {
            Ok(resumed) => resumed,
            Err(error) => return uncaught(&mut ctx.stderr, error),
        };
        if command == "resume-overdue" {
            let count = resumed.len();
            return ctx.out(&format!(
                "resumed {count} overdue paused job{}",
                if count == 1 { "" } else { "s" }
            ));
        }
    }
    let pid = || Value::Integer(args["pid"].as_int().lexeme());
    let label = || Value::string(args["label"].as_pystr().expect("label"));
    let result = match command {
        "status" => cmd_status(&mut ctx, inputs, args["json"].as_bool()),
        "admit" => {
            let need = args["need_gb"].as_float();
            let wait = args["wait"].as_float();
            if !(0.0..=4096.0).contains(&need) || !(0.0..=86400.0).contains(&wait) {
                return ctx.finish(
                    2,
                    "",
                    "mem-guard: --need-gb must be 0..4096 and --wait 0..86400\n",
                );
            }
            cmd_admit(
                &mut ctx,
                inputs,
                need,
                args["kind"].as_str(),
                wait,
                &clean_text(Some(&label()), 80),
            )
        }
        "register" => return cmd_register(&mut ctx, &pid(), &label(), args["json"].as_bool()),
        "unregister" => return cmd_unregister(&mut ctx, &pid()),
        "resume-all" => cmd_resume_all(&mut ctx),
        "watch" => {
            let interval = args["interval"].as_float();
            let interval = if interval.is_nan() {
                0.5
            } else {
                interval.clamp(0.5, 3600.0)
            };
            let ticks = args["ticks"].as_int();
            let ticks = if ticks.is_negative() {
                0
            } else {
                ticks.lexeme().parse().unwrap_or(u64::MAX)
            };
            let watch = Context {
                state_root: ctx.state_root,
                clock: ctx.clock,
                registry: ctx.registry,
                stdout: ctx.stdout,
                stderr: &mut ctx.stderr,
            };
            cmd_watch(watch, inputs, interval, ticks)
        }
        _ => return 2,
    };
    result.unwrap_or_else(|error| uncaught(&mut ctx.stderr, error))
}
