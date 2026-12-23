use crate::argparse::Parsed;
use crate::json::PyStr;
use crate::python_str::{fsdecode, int_from_str};
use crate::server::{self, Services};
use crate::server_runtime_live::LiveServices;
use crate::telemetry_collect::{Collector, Readers};
use crate::telemetry_live::TelemetryRoots;
use crate::telemetry_windows_worker_live::WindowsWorker;
use agiw_posix_sys::status_stdio::was_closed;
use std::io::{self, BufRead, Write};
use std::net::Ipv4Addr;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

// server.py: def main()
pub(crate) fn startup_error(error: &io::Error) -> String {
    let line = if error.raw_os_error().is_some() {
        let failure = crate::mem_guard_common::os_error(error, None, None);
        format!("{}: {}", failure.os_error_class(), failure.text())
    } else if let Some(class) =
        crate::fleet::io_error_code(error.kind()).and_then(crate::service::os_error_class)
    {
        format!("{class}: {error}")
    } else {
        error.to_string()
    };
    line.replace('\r', "\\r").replace('\n', "\\n")
}

// server.py: def main()
pub fn finish(result: io::Result<u8>, mut stderr: impl Write) -> u8 {
    match result {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(stderr, "{}", startup_error(&error)).and_then(|()| stderr.flush());
            1
        }
    }
}

#[derive(Clone, Default)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    // server.py: def shutdown(*_)
    pub fn stop(&self) {
        self.0.store(true, Ordering::Release);
    }

    // server.py: def shutdown(*_)
    pub(crate) fn requested(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

pub struct Program<'a> {
    pub columns: Option<&'a str>,
    pub home: &'a Path,
    pub stdin: &'a mut dyn BufRead,
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
    pub stop: Option<Stop>,
}

impl Program<'_> {
    // server.py: def main()
    pub fn run<S: Services>(
        &mut self,
        args: &[PyStr],
        services: impl FnOnce() -> io::Result<Arc<S>>,
    ) -> io::Result<u8> {
        self.run_parsed(server::cli::parse_py_args(args, self.columns), services)
    }

    // server.py: def main()
    fn run_parsed<S: Services>(
        &mut self,
        parsed: Parsed,
        services: impl FnOnce() -> io::Result<Arc<S>>,
    ) -> io::Result<u8> {
        let result = match parsed {
            Parsed::Namespace(ns) => server::launch(self, ns, services()?)?,
            exit => exit,
        };
        let Parsed::Exit {
            code,
            stdout,
            stderr,
        } = result
        else {
            return Err(io::Error::other("missing exit status"));
        };
        if stdout.is_empty() && stderr.is_empty() {
            return Ok(code);
        }
        Ok(crate::tool_programs::finish_buffered_to(
            code,
            stdout.as_bytes(),
            stderr.as_bytes(),
            self.stdout,
            self.stderr,
        ))
    }
}

// peer_link.py: def directed_broadcasts()
fn addresses() -> io::Result<Vec<Ipv4Addr>> {
    let host = agiw_posix_sys::peer_socket::hostname()?;
    crate::peer_link::resolve_ipv4(&host)
}

// server.py: def main()
pub fn live_services(root: &Path, home: &Path) -> io::Result<Arc<LiveServices>> {
    let roots = TelemetryRoots {
        home: home.to_owned(),
        current_dir: PathBuf::new(),
        default_search_path: agiw_posix_sys::default_search_path()
            .unwrap_or_else(|| "/bin:/usr/bin".into()),
        router_root: home.join(".local/state/codemode-router"),
        router_script: home.join(".codex/skills/local-llm-orchestrator/scripts/pipeline_router.py"),
        system_applications: "/Applications".into(),
        uid: agiw_posix_sys::getuid(),
    };
    let worker = WindowsWorker::production()?;
    let collector = Collector::new(Readers::with_worker(roots.clone(), worker.clone()));
    let cancel = worker.clone();
    Ok(Arc::new(LiveServices::new(
        root,
        roots,
        Box::new(addresses),
        collector.into_sampler(),
        Box::new(move || cancel.cancel()),
        Box::new(move |timeout| worker.stop(timeout)),
    )))
}

// server.py: def main()
pub fn main(executable: impl FnOnce() -> io::Result<PathBuf>) -> io::Result<u8> {
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|arg| fsdecode(&arg))
        .collect();
    let columns = std::env::var("COLUMNS")
        .ok()
        .filter(|s| int_from_str(s).is_some_and(|n| n > 0))
        .or_else(|| agiw_posix_sys::terminal_columns(&io::stdout()).map(|n| n.to_string()));
    let home = std::env::home_dir()
        .ok_or_else(|| io::Error::other("RuntimeError: Could not determine home directory."))?;
    let home = if home.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        home
    };
    let mut parsed = server::cli::parse_py_args(&args, columns.as_deref());
    let mut stdin = io::stdin().lock();
    match &mut parsed {
        Parsed::Namespace(ns) => {
            let parent = server::cli::parent_pid(ns);
            if let Some(exit) = server::cli::check_native_stdin(parent, &stdin)? {
                parsed = exit;
            }
        }
        Parsed::Exit { stdout, stderr, .. } => {
            if !stdout.is_empty() && was_closed(io::stdout().as_fd())? {
                *stderr = std::mem::take(stdout);
            } else if !stderr.is_empty() && was_closed(io::stderr().as_fd())? {
                if let Some((usage, _)) = stderr.split_once("server.py: error:") {
                    *stdout = usage.to_owned();
                }
                stderr.clear();
            }
        }
    }
    let mut stdout = io::BufWriter::new(io::stdout());
    let mut stderr = io::BufWriter::new(io::stderr());
    let result = Program {
        columns: columns.as_deref(),
        home: &home,
        stdin: &mut stdin,
        stdout: &mut stdout,
        stderr: &mut stderr,
        stop: None,
    }
    .run_parsed(parsed, || {
        let exe = executable()?.canonicalize()?;
        let start = exe
            .parent()
            .ok_or_else(|| io::Error::other("executable has no directory"))?;
        let root = crate::checkout::monitor_root(start)?;
        live_services(root, &home)
    });
    match result {
        Err(error) if !stdout.buffer().is_empty() => {
            let _ = writeln!(stderr, "{}", startup_error(&error));
            let _ = crate::agiw_program::flush_error(&error, &mut stderr);
            Ok(120)
        }
        Err(_) if !stderr.buffer().is_empty() => Ok(120),
        other => other,
    }
}
