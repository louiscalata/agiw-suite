use super::*;
use crate::argparse::{self, ArgumentParser, Kind, Namespace, Parsed, Type, Value as Arg};
use crate::mem_guard_common::{filename, finite, os_error};
use crate::python_str::{is_word, lstrip};
use crate::tool_programs::{finish_buffered_to, WatchOutput};
use std::io::{self, Read, Write};

pub struct Runtime<'a> {
    pub paths: &'a dyn Fn() -> Outcome<(PathBuf, PathBuf)>,
    pub prog: &'a str,
    pub columns: Option<&'a str>,
    pub clock: &'a dyn Fn() -> f64,
    pub collect: &'a mut dyn FnMut() -> Outcome<Value>,
    pub sleep: &'a mut dyn FnMut(f64),
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
}

// suite_monitor.py: def main(argv=None)
fn parser(prog: &str) -> ArgumentParser {
    let mut p = ArgumentParser::new(prog, None);
    p.add_subparsers("command", false);
    let route = p.add_parser("route", None);
    route.add_argument(&["--task"], Kind::Store).required = true;
    route.add_argument(&["--lane"], Kind::Store).required = true;
    route.add_argument(&["--outcome"], Kind::Store).default = Some(Arg::Str("ok".into()));
    route.add_argument(&["--from"], Kind::Store).dest = "from_lane".into();
    let record = p.add_parser("record", None);
    record.add_argument(&["--lane"], Kind::Store).required = true;
    record.add_argument(&["--model"], Kind::Store);
    record.add_argument(&["--exit-code"], Kind::Store).type_func = Type::Int;
    record.add_argument(&["--stderr-file"], Kind::Store);
    record.add_argument(&["--duration"], Kind::Store).type_func = Type::Float;
    record.add_argument(&["--task"], Kind::Store);
    p.add_argument(&["--once"], Kind::StoreTrue);
    p.add_argument(&["--json"], Kind::StoreTrue);
    let watch = p.add_argument(&["--watch"], Kind::Store);
    watch.dest = "n".into();
    watch.type_func = Type::Float;
    p
}

// suite_monitor.py: def main(argv=None)
fn io_failure(error: io::Error, path: &Path) -> Exception {
    if error.raw_os_error().is_none() && error.kind() == io::ErrorKind::InvalidInput {
        return Exception {
            class: "ValueError",
            message: "embedded null byte".into(),
        };
    }
    let e = os_error(&error, Some(filename(path)), None);
    let class = match e.code() {
        "FILENOTFOUNDERROR" => "FileNotFoundError",
        "PERMISSIONERROR" => "PermissionError",
        "ISADIRECTORYERROR" => "IsADirectoryError",
        "NOTADIRECTORYERROR" => "NotADirectoryError",
        "FILEEXISTSERROR" => "FileExistsError",
        "INTERRUPTEDERROR" => "InterruptedError",
        "BLOCKINGIOERROR" => "BlockingIOError",
        "TIMEOUTERROR" => "TimeoutError",
        "BROKENPIPEERROR" => "BrokenPipeError",
        _ => "OSError",
    };
    Exception {
        class,
        message: e.text(),
    }
}

// suite_monitor.py: def main(argv=None)
fn compact(record: &Value) -> Outcome<String> {
    if !finite(record) {
        return Err(Exception {
            class: "ValueError",
            message: "Out of range float values are not JSON compliant".into(),
        });
    }
    Ok(json::dumps(record, json::DUMPS_COMPACT) + "\n")
}

// suite_monitor.py: def main(argv=None)
fn append(path: &Path, record: &Value) -> Outcome<()> {
    let parent = path.parent().unwrap_or(path);
    fs::create_dir_all(parent).map_err(|e| io_failure(e, parent))?;
    let mut file = File::options()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| io_failure(e, path))?;
    file.write_all(compact(record)?.as_bytes())
        .map_err(|e| io_failure(e, path))
}

// suite_monitor.py: def main(argv=None)
fn diagnostic_failure(_: io::Error) -> Exception {
    Exception {
        class: "SystemExit",
        message: "120".into(),
    }
}

// suite_monitor.py: def main(argv=None)
fn route_command(args: &Namespace, parser: &ArgumentParser, rt: &mut Runtime<'_>) -> Outcome<u8> {
    let lane = args["lane"].as_str().expect("lane");
    let from = args["from_lane"].as_str();
    if tier(lane).is_none() || from.is_some_and(|v| !v.is_empty() && tier(v).is_none()) {
        let usage = parser.format_usage(argparse::terminal_columns(rt.columns));
        writeln!(rt.stderr, "{usage}{}: error: unknown lane id", parser.prog)
            .map_err(diagnostic_failure)?;
        return Err(Exception {
            class: "SystemExit",
            message: "2".into(),
        });
    }
    let (home, config) = (rt.paths)()?;
    let cfg = load_config_at(&config)?;
    let path = route_path(&cfg, &home)?;
    let record = Value::object(vec![
        ("at", Value::string(iso(&Float((rt.clock)()))?)),
        ("task", Text(clean(args["task"].as_str().expect("task")))),
        ("lane", s(lane)),
        ("tier", num(tier(lane).expect("valid lane"))),
        (
            "outcome",
            Text(clean(args["outcome"].as_str().expect("outcome"))),
        ),
        ("escalated_from", from.map_or(Null, s)),
    ]);
    let record = redact_in(record, MAIN_FRAMES)?;
    if let Err(e) = append(&path, &record) {
        if e.class == "ValueError" {
            return Err(e);
        }
        let message = clean_message(&e.message, &home);
        writeln!(
            rt.stderr,
            "suite_monitor: route write failed: {}: {message}",
            e.class
        )
        .map_err(diagnostic_failure)?;
        return Ok(1);
    }
    Ok(0)
}

// suite_monitor.py: def main(argv=None)
fn throttle(stderr: &str) -> bool {
    stderr.contains("resource_exhausted")
        || stderr.match_indices("429").any(|(i, _)| {
            !stderr[..i].chars().next_back().is_some_and(is_word)
                && !stderr[i + 3..].chars().next().is_some_and(is_word)
        })
}

// suite_monitor.py: def main(argv=None)
fn delay_at(rest: &str, kind: usize) -> Option<f64> {
    let suffix = if kind == 1 {
        if !rest.starts_with(isspace) {
            return None;
        }
        let after = lstrip(rest).strip_prefix("after")?;
        if !after.starts_with(isspace) {
            return None;
        }
        lstrip(after)
    } else {
        let digits = lstrip(lstrip(rest).strip_prefix(':')?);
        if kind == 0 {
            digits.strip_prefix('"')?
        } else {
            digits
        }
    };
    let digits = |v: &str| v.bytes().take_while(u8::is_ascii_digit).count();
    let mut length = digits(suffix);
    if length == 0 {
        return None;
    }
    if let Some(tail) = suffix[length..].strip_prefix('.') {
        let n = digits(tail);
        if n > 0 {
            length += 1 + n;
        }
    }
    let tail = &suffix[length..];
    if (kind == 0 && !tail.starts_with("s\"")) || (kind == 1 && !lstrip(tail).starts_with('s')) {
        return None;
    }
    suffix[..length].parse().ok()
}

// suite_monitor.py: def main(argv=None)
fn delay(stderr: &str) -> Option<f64> {
    for (kind, prefix) in ["\"retrydelay\"", "retry", "retry-after"]
        .iter()
        .enumerate()
    {
        if let Some(value) = stderr
            .match_indices(prefix)
            .find_map(|(i, _)| delay_at(&stderr[i + prefix.len()..], kind))
        {
            return Some(value);
        }
    }
    None
}

// suite_monitor.py: def main(argv=None)
fn read_stderr(path: &Path) -> Outcome<String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(65536).read_to_end(&mut bytes))
        .map_err(|e| io_failure(e, path))?;
    Ok(String::from_utf8_lossy(&bytes)
        .chars()
        .map(|c| match c {
            'ı' | 'İ' => 'i',
            'ſ' => 's',
            _ => c.to_ascii_lowercase(),
        })
        .collect())
}

// suite_monitor.py: def main(argv=None)
fn record_command(args: &Namespace, rt: &mut Runtime<'_>) -> Outcome<u8> {
    let lane = args["lane"].as_str().expect("lane");
    if !matches!(lane, "gemini-neon" | "codex-free-pool" | "mythos" | "astra") {
        writeln!(rt.stderr, "suite_monitor: record failed: unknown lane")
            .map_err(diagnostic_failure)?;
        return Ok(1);
    }
    let stderr = if let Some(path) = args["stderr_file"].as_str() {
        match read_stderr(Path::new(path)) {
            Ok(text) => text,
            Err(e) if e.class == "ValueError" => return Err(e),
            Err(e) => {
                writeln!(
                    rt.stderr,
                    "suite_monitor: stderr file unreadable: {}",
                    e.class
                )
                .map_err(diagnostic_failure)?;
                return Ok(1);
            }
        }
    } else {
        String::new()
    };
    let exit = match &args["exit_code"] {
        Arg::Int(i) => Integer(i.lexeme()),
        _ => Null,
    };
    let throttled = exit.truthy() && throttle(&stderr);
    let outcome = if throttled {
        "429"
    } else if exit == num(5) {
        "empty"
    } else if exit.truthy() {
        "error"
    } else {
        "ok"
    };
    let (home, config) = (rt.paths)()?;
    let cfg = load_config_at(&config)?;
    let path = match get(&cfg, "ledgers").get(lane) {
        Some(value) => home.join(expanded(&path_value(value)?, &home)?),
        None => home.join(format!(".local/state/agiw/lanes/{lane}.jsonl")),
    };
    let cleaned = |key: &str| {
        args[key]
            .as_str()
            .filter(|v| !v.is_empty())
            .map_or(Null, |v| Text(clean(v)))
    };
    let record = Value::object(vec![
        ("at", Value::string(iso(&Float((rt.clock)()))?)),
        ("lane", s(lane)),
        ("model", cleaned("model")),
        ("exit_code", exit),
        ("outcome", s(outcome)),
        ("http_status", if throttled { num(429) } else { Null }),
        ("retry_after_s", delay(&stderr).map_or(Null, Float)),
        (
            "duration_s",
            match args["duration"] {
                Arg::Float(n) => Float(n),
                _ => Null,
            },
        ),
        ("task", cleaned("task")),
    ]);
    append(&path, &record)?;
    Ok(0)
}

// suite_monitor.py: def main(argv=None)
pub fn main_with(argv: &[String], rt: &mut Runtime<'_>) -> Outcome<u8> {
    let p = parser(rt.prog);
    let args = match p.parse_args(argv, rt.columns) {
        Parsed::Namespace(args) => args,
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => {
            return Ok(finish_buffered_to(
                code,
                stdout.as_bytes(),
                stderr.as_bytes(),
                rt.stdout,
                rt.stderr,
            ));
        }
    };
    match args["command"].as_str() {
        Some("route") => return route_command(&args, &p, rt),
        Some("record") => {
            return record_command(&args, rt).or_else(|e| {
                if e.class == "SystemExit" {
                    return Err(e);
                }
                writeln!(rt.stderr, "suite_monitor: record write failed: {}", e.class)
                    .map_err(diagnostic_failure)?;
                Ok(1)
            })
        }
        _ => {}
    }
    let watch = match args["n"] {
        Arg::Float(n) if n != 0.0 => Some(n.max(0.1)),
        _ => None,
    };
    loop {
        match (rt.collect)() {
            Err(e) if watch.is_none() => return Err(e),
            Err(_) => {}
            Ok(data) => {
                let output = if args["json"].as_bool() {
                    compact(&data)?.into_bytes()
                } else {
                    fsencode_with_message(&table(&data, (rt.clock)())?)
                        .map_err(|(_, message)| Exception {
                            class: "UnicodeEncodeError",
                            message,
                        })?
                        .into_encoded_bytes()
                };
                rt.stdout.write_all(&output).map_err(|error| {
                    let (code, message) = crate::mem_guard_common::io_error_parts(&error, None);
                    Exception {
                        class: crate::cli::class(code),
                        message,
                    }
                })?;
                if args["once"].as_bool() || watch.is_none() {
                    return Ok(0);
                }
            }
        }
        let seconds = watch.expect("watch interval");
        if seconds >= i64::MAX as f64 / 1e9 {
            return Err(Exception {
                class: "OverflowError",
                message: "timestamp out of range for C PyTime_t".into(),
            });
        }
        (rt.sleep)(seconds);
    }
}

// suite_monitor.py: def main(argv=None)
pub fn main(root: &Path, argv: &[String]) -> Outcome<u8> {
    let mut stdout = WatchOutput::new(io::stdout());
    let mut stderr = io::stderr();
    let result = main_with(
        argv,
        &mut Runtime {
            paths: &|| {
                let home = home_dir()?;
                let config = config_path(&home);
                Ok((home, config))
            },
            prog: "suite_monitor.py",
            columns: std::env::var("COLUMNS").ok().as_deref(),
            clock: &wall_time,
            collect: &mut || collect_suite_in(root, None, None, ProbeContext::DIRECT, MAIN_FRAMES),
            sleep: &mut |s| std::thread::sleep(Duration::from_secs_f64(s)),
            stdout: &mut stdout,
            stderr: &mut stderr,
        },
    );
    if result == Ok(120) {
        return result;
    }
    if let Err(error) = stdout.flush() {
        if let Err(e) = &result {
            if e.class != "SystemExit" {
                let _ = writeln!(stderr, "{}: {}", e.class, e.message);
            }
        }
        let _ = crate::agiw_program::flush_error(&error, &mut stderr);
        return Ok(120);
    }
    result
}
