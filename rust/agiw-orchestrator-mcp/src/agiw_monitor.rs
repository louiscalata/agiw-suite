use crate::argparse::Parsed;
use crate::json::PyStr;
use crate::python_str::{fsdecode, int_from_str};
use crate::server::{self, Services};
use crate::server_runtime_live::LiveServices;
use crate::telemetry_collect::{Collector, Readers};
use crate::telemetry_live::TelemetryRoots;
use crate::telemetry_windows_worker_live::WindowsWorker;
use std::io::{self, BufRead, Write};
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

// server.py: def main()
pub(crate) fn startup_error(error: &io::Error) -> String {
    let line = if let Some(errno) = error.raw_os_error() {
        let failure = crate::mem_guard_common::os_error(error, None, None);
        let code = match crate::peer_feed::errno_name(errno) {
            "ESRCH" => "PROCESSLOOKUPERROR",
            "ECHILD" => "CHILDPROCESSERROR",
            "EALREADY" | "EINPROGRESS" => "BLOCKINGIOERROR",
            "ESHUTDOWN" => "BROKENPIPEERROR",
            _ => failure.code(),
        };
        let class = crate::service::os_error_class(code).unwrap_or("OSError");
        format!("{class}: {}", failure.text())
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
        let result = match server::cli::parse_py_args(args, self.columns) {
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
        if !stdout.is_empty() {
            self.stdout.write_all(stdout.as_bytes())?;
            self.stdout.flush()?;
        }
        if !stderr.is_empty() {
            self.stderr.write_all(stderr.as_bytes())?;
            self.stderr.flush()?;
        }
        Ok(code)
    }
}

// peer_link.py: def directed_broadcasts()
fn addresses() -> io::Result<Vec<Ipv4Addr>> {
    let host = agiw_posix_sys::peer_socket::hostname()?;
    Ok((host.as_str(), 0)
        .to_socket_addrs()?
        .filter_map(|addr| match addr {
            SocketAddr::V4(v4) => Some(*v4.ip()),
            SocketAddr::V6(_) => None,
        })
        .collect())
}

// server.py: def main()
pub fn live_services(root: &Path, home: &Path) -> io::Result<Arc<LiveServices>> {
    let roots = TelemetryRoots {
        home: home.to_owned(),
        current_dir: std::env::current_dir()?,
        default_search_path: agiw_posix_sys::default_search_path()
            .unwrap_or_else(|| "/bin:/usr/bin".into()),
        router_root: home.join(".local/state/codemode-router"),
        router_script: home.join("bin/initiate-online-code-mode"),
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
    Program {
        columns: columns.as_deref(),
        home: &home,
        stdin: &mut io::stdin().lock(),
        stdout: &mut io::stdout(),
        stderr: &mut io::stderr(),
        stop: None,
    }
    .run(&args, || {
        let exe = executable()?.canonicalize()?;
        let start = exe
            .parent()
            .ok_or_else(|| io::Error::other("executable has no directory"))?;
        let root = crate::checkout::require_root(start)?;
        live_services(root, &home)
    })
}
