use crate::argparse::{self, ArgumentParser, Help, Kind, Parsed};
use crate::fleet::{ROUTER_CONFIG, WORKERS};
use crate::json::{self, Value};
use crate::posix_path::{expanduser, normpath};
use crate::python_str::repr;
use crate::service::{launchd_plist, plist_path_text, ServiceError, ServiceIo, LAUNCHD_LABEL};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const BASE_PATH: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
const DESCRIPTION: &str = "Render or install a macOS LaunchAgent for the fleet job worker (agiw.windows_worker). \
    launchd starts agents with a minimal PATH, so node in ~/.local/bin or Homebrew is not found at run time. \
    The plist therefore pins AGIW_NODE, AGIW_GIT and a minimal PATH built from the binaries resolved at install time. \
    Nothing here runs launchctl unless --load is given, and no token value is ever written: \
    the worker reads its token from --token-file.";
type Outcome<T> = Result<T, ServiceError>;

pub struct WorkerService {
    checkout: PathBuf,
    pub home: PathBuf,
    pub python: String,
    pub env: BTreeMap<String, String>,
    pub repo_root: PathBuf,
    pub uid: Option<u32>,
    pub fallback_dirs: Vec<String>,
}

// agiw/worker_service.py: def resolve_tools(env=None, which=shutil.which)
pub fn resolve_tools(
    service: &WorkerService,
    which: impl Fn(&str) -> Option<String>,
) -> Outcome<(String, String)> {
    let tool = |name: &str| {
        service
            .env
            .get(&format!("AGIW_{}", name.to_ascii_uppercase()))
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| which(name).filter(|s| !s.is_empty()))
    };
    let node = if let Some(path) = tool("node") {
        Some(path)
    } else {
        let home = std::env::var_os("HOME").or_else(|| agiw_posix_sys::passwd_home(None));
        service
            .fallback_dirs
            .iter()
            .map(|dir| {
                let path = match (dir.strip_prefix("~/"), &home) {
                    (Some(suffix), Some(home)) if !home.is_empty() => {
                        PathBuf::from(home).join(suffix)
                    }
                    _ => PathBuf::from(expanduser(
                        dir,
                        home.as_deref().and_then(std::ffi::OsStr::to_str),
                    )),
                };
                path.join("node")
            })
            .find(|path| path.is_file() && agiw_posix_sys::access_executable(path))
            .map(|path| plist_path_text(&path).map(str::to_owned))
            .transpose()?
    };
    let git = tool("git");
    let node = node.ok_or_else(|| ServiceError::new("NODE_NOT_FOUND"))?;
    let git = git.ok_or_else(|| ServiceError::new("GIT_NOT_FOUND"))?;
    Ok((mac_path(&node)?, mac_path(&git)?))
}

// agiw/worker_service.py: def mac_path(tool)
pub fn mac_path(tool: &str) -> Outcome<String> {
    if !tool.starts_with('/') {
        return Err(ServiceError::new("TOOL_PATH_NOT_ABSOLUTE"));
    }
    Ok(normpath(tool))
}

// agiw/worker_service.py: def minimal_path(*tools)
pub fn minimal_path(tools: &[&str]) -> String {
    let mut dirs = Vec::new();
    for tool in tools {
        if let Some(index) = tool.rfind('/') {
            let head = &tool[..=index];
            let folder = if head.chars().all(|c| c == '/') {
                head
            } else {
                head.trim_end_matches('/')
            };
            if !dirs.contains(&folder) {
                dirs.push(folder);
            }
        }
    }
    for dir in BASE_PATH {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs.join(":")
}

// agiw/fleet_local_pilot.py: def known_workers(path=None)
fn known_workers(root: &Path) -> Outcome<Vec<String>> {
    let path = root.join(ROUTER_CONFIG);
    let data = std::fs::read(&path).map_err(|e| ServiceError::from_io(&e, &path))?;
    let text = crate::python_str::utf8_decode(&data).map_err(|message| ServiceError {
        code: "UNICODEDECODEERROR",
        message,
    })?;
    let config = crate::python_str::universal_newlines(&text);
    let invalid = || ServiceError {
        code: "REFUSEDERROR",
        message: "ROUTER_CONFIG_INVALID".into(),
    };
    let config = json::decode_with_message(&config, json::LOADS, false)
        .map_err(|(code, message)| ServiceError { code, message })?;
    let Some(Value::Array(workers)) = config.get("workers") else {
        return Err(invalid());
    };
    let schema = config.get("schemaVersion");
    if !matches!(schema, Some(Value::Bool(true) | Value::Float(1.0)))
        && schema != Some(&Value::integer(1))
    {
        return Err(invalid());
    }
    let ids: Vec<_> = workers
        .iter()
        .filter_map(|w| match w {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        })
        .collect();
    if ids.is_empty() || ids.iter().collect::<BTreeSet<_>>().len() != workers.len() {
        return Err(invalid());
    }
    if ids.len() != WORKERS.len()
        || !ids
            .iter()
            .all(|id| id.as_str().is_some_and(|s| WORKERS.contains(&s)))
    {
        return Err(ServiceError {
            code: "REFUSEDERROR",
            message: "ROUTER_CONFIG_MISMATCH".into(),
        });
    }
    Ok(ids
        .into_iter()
        .map(|id| id.into_string().expect("worker id"))
        .collect())
}

// agiw/worker_service.py: def worker_id_of(worker_args)
pub fn worker_id_of<'a>(root: &Path, args: &'a [String]) -> Outcome<&'a str> {
    if args
        .iter()
        .any(|a| a == "--token" || a.starts_with("--token="))
    {
        return Err(ServiceError::new("TOKEN_VALUE_REFUSED_USE_TOKEN_FILE"));
    }
    if !args
        .iter()
        .any(|a| a == "--token-file" || a.starts_with("--token-file="))
    {
        return Err(ServiceError::new("TOKEN_FILE_REQUIRED"));
    }
    let id = args
        .iter()
        .enumerate()
        .find_map(|(i, a)| {
            if a == "--worker-id" {
                args.get(i + 1).map(String::as_str)
            } else {
                a.strip_prefix("--worker-id=")
            }
        })
        .ok_or_else(|| ServiceError::new("WORKER_ID_REQUIRED"))?;
    if !known_workers(root)?.iter().any(|w| w == id) {
        return Err(ServiceError::new("UNKNOWN_WORKER_ID"));
    }
    Ok(id)
}

// agiw/worker_service.py: def plist_path(worker, home=None)
fn label(worker: &str) -> String {
    format!(
        "{}.fleet-worker.{worker}",
        LAUNCHD_LABEL.rsplit_once('.').expect("label").0
    )
}

// agiw/worker_service.py: def plist_path(worker, home=None)
pub fn plist_path(worker: &str, home: &Path) -> Outcome<PathBuf> {
    if worker.is_empty()
        || !worker
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return Err(ServiceError::new("UNKNOWN_WORKER_ID"));
    }
    Ok(crate::bundle_nisi::pure_path(home)
        .join(format!("Library/LaunchAgents/{}.plist", label(worker))))
}

impl WorkerService {
    // agiw/worker_service.py: def render_plist(worker_args, *, home=None, python=None, env=None, which=shutil.which, repo_root=None)
    pub fn new(root: &Path, home: &Path, python: &str, env: BTreeMap<String, String>) -> Self {
        Self {
            home: crate::bundle_nisi::pure_path(home),
            python: python.into(),
            env,
            checkout: root.to_owned(),
            repo_root: root.to_owned(),
            uid: Some(agiw_posix_sys::getuid()),
            fallback_dirs: ["~/.local/bin", "/opt/homebrew/bin", "/usr/local/bin"]
                .map(str::to_string)
                .into(),
        }
    }

    // agiw/worker_service.py: def render_plist(worker_args, *, home=None, python=None, env=None, which=shutil.which, repo_root=None)
    pub fn render_plist(&self, worker_args: &[String]) -> Outcome<(String, Vec<u8>)> {
        let worker = worker_id_of(&self.checkout, worker_args)?;
        let (node, git) = resolve_tools(self, |name| {
            crate::free_pool_lane::which(name, self.env.get("PATH").map(String::as_str))
        })?;
        let log = self
            .home
            .join(format!("Library/Logs/agiw/fleet-worker-{worker}.log"));
        let mut args = vec![
            self.python.clone(),
            "-B".into(),
            "-m".into(),
            "agiw.windows_worker".into(),
        ];
        args.extend_from_slice(worker_args);
        let path = minimal_path(&[&node, &git]);
        let data = launchd_plist(
            &label(worker),
            &args,
            plist_path_text(&log)?,
            &[
                ("AGIW_GIT", &git),
                ("AGIW_NODE", &node),
                ("PATH", &path),
                ("PYTHONDONTWRITEBYTECODE", "1"),
            ],
            Some(plist_path_text(&crate::bundle_nisi::pure_path(
                &self.repo_root,
            ))?),
        )?;
        Ok((worker.to_owned(), data))
    }

    // agiw/worker_service.py: def install(worker_args, *, home=None, load=False, runner=subprocess.run, uid=None, **kw)
    pub fn install(
        &self,
        worker_args: &[String],
        load: bool,
        io: &mut impl ServiceIo,
    ) -> Outcome<(PathBuf, Vec<String>)> {
        let uid = self
            .uid
            .ok_or_else(|| ServiceError::new("LAUNCHD_REQUIRES_MACOS"))?;
        let (worker, data) = self.render_plist(worker_args)?;
        let target = plist_path(&worker, &self.home)?;
        io.mkdir(target.parent().expect("LaunchAgents"))?;
        io.mkdir(&self.home.join("Library/Logs/agiw"))?;
        io.write_definition(&target, &data, true)?;
        let cmd = vec![
            "launchctl".into(),
            "bootstrap".into(),
            format!("gui/{uid}"),
            plist_path_text(&target)?.to_owned(),
        ];
        if load {
            let p = io.run(&cmd)?;
            if p.returncode != 0 {
                return Err(called_process_error(&cmd, p.returncode));
            }
        }
        Ok((target, cmd))
    }
}

// CPython 3.13, Lib/subprocess.py: def __str__(self) in CalledProcessError
pub(crate) fn called_process_error(cmd: &[String], code: i32) -> ServiceError {
    #[cfg(target_os = "macos")]
    const SIGNALS: [&str; 31] = [
        "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "EMT", "FPE", "KILL", "BUS", "SEGV", "SYS",
        "PIPE", "ALRM", "TERM", "URG", "STOP", "TSTP", "CONT", "CHLD", "TTIN", "TTOU", "IO",
        "XCPU", "XFSZ", "VTALRM", "PROF", "WINCH", "INFO", "USR1", "USR2",
    ];
    #[cfg(target_os = "linux")]
    const SIGNALS: [&str; 31] = [
        "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "BUS", "FPE", "KILL", "USR1", "SEGV", "USR2",
        "PIPE", "ALRM", "TERM", "STKFLT", "CHLD", "CONT", "STOP", "TSTP", "TTIN", "TTOU", "URG",
        "XCPU", "XFSZ", "VTALRM", "PROF", "WINCH", "IO", "PWR", "SYS",
    ];
    let args = cmd.iter().map(repr).collect::<Vec<_>>().join(", ");
    let reason = if code < 0 {
        let number = code.unsigned_abs();
        let name = match number {
            #[cfg(target_os = "linux")]
            34 => Some("RTMIN"),
            #[cfg(target_os = "linux")]
            64 => Some("RTMAX"),
            _ => SIGNALS.get(number as usize - 1).copied(),
        };
        match name {
            Some(name) => format!("died with <Signals.SIG{name}: {number}>"),
            None => format!("died with unknown signal {number}"),
        }
    } else {
        format!("returned non-zero exit status {code}")
    };
    ServiceError {
        code: "CALLEDPROCESSERROR",
        message: format!("Command '[{args}]' {reason}."),
    }
}

pub struct WorkerExit {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub system_exit: bool,
}

// agiw/worker_service.py: def main(argv=None)
pub fn main(
    prog: &str,
    argv: &[String],
    columns: Option<&str>,
    service: &WorkerService,
    io: &mut impl ServiceIo,
) -> Outcome<WorkerExit> {
    main_with(prog, argv, columns, || Ok(service), io)
}

// agiw/worker_service.py: def main(argv=None)
pub(crate) fn main_with<S: std::borrow::Borrow<WorkerService>>(
    prog: &str,
    argv: &[String],
    columns: Option<&str>,
    service: impl FnOnce() -> Outcome<S>,
    io: &mut impl ServiceIo,
) -> Outcome<WorkerExit> {
    let mut p = ArgumentParser::new(prog, Some(DESCRIPTION));
    p.add_argument(&["action"], Kind::Store).choices =
        Some(vec!["render".into(), "install".into()]);
    p.add_argument(&["--load"], Kind::StoreTrue).help =
        Help::Text("also run launchctl bootstrap (otherwise only printed)".into());
    p.add_argument(&["worker_args"], Kind::ZeroOrMore).help =
        Help::Text("-- then the agiw.windows_worker arguments".into());
    let split = argv.iter().position(|arg| arg == "--");
    let end = argv
        .iter()
        .enumerate()
        .position(|(i, a)| {
            split.is_some_and(|s| i > s) || !a.starts_with('-') || a == "-" || a.contains(' ')
        })
        .map_or(argv.len(), |i| i + 1);
    let parsed = p.parse_args(&argv[..end], columns);
    let ns = match parsed {
        Parsed::Namespace(ns) => ns,
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => {
            let width = argparse::terminal_columns(columns);
            let old = p.format_usage(width);
            let rest = p.actions.last_mut().expect("worker_args");
            rest.kind = Kind::Store;
            rest.required = true;
            rest.dest = "...".into();
            let new = p.format_usage(width);
            return Ok(WorkerExit {
                code: i32::from(code),
                stdout: stdout.replacen(&old, &new, 1),
                stderr: stderr.replacen(&old, &new, 1),
                system_exit: true,
            });
        }
    };
    let mut args = &argv[end..];
    for _ in 0..if split == Some(end) { 2 } else { 1 } {
        if args.first().is_some_and(|a| a == "--") {
            args = &args[1..];
        }
    }
    let service = service()?;
    let service = service.borrow();
    let load = ns["load"].as_bool();
    let output = if ns["action"].as_str() == Some("render") {
        service
            .render_plist(args)
            .map(|(_, data)| String::from_utf8(data).expect("UTF8 plist"))
    } else {
        service.install(args, load, io).map(|(target, command)| {
            format!(
                "wrote {}\n{}: {}\n",
                target.display(),
                if load { "loaded" } else { "to load" },
                command.join(" ")
            )
        })
    };
    match output {
        Ok(stdout) => Ok(WorkerExit {
            code: 0,
            stdout,
            stderr: String::new(),
            system_exit: false,
        }),
        Err(e)
            if matches!(
                e.code,
                "VALUEERROR" | "UNICODEDECODEERROR" | "JSONDECODEERROR" | "RECURSIONERROR"
            ) =>
        {
            Err(e)
        }
        Err(e) => Ok(WorkerExit {
            code: 2,
            stdout: String::new(),
            stderr: format!("agiw.worker_service: {}\n", e.message),
            system_exit: false,
        }),
    }
}
