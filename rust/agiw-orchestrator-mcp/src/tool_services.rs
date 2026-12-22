use crate::fleet_jev::{self, JevJudge};
use crate::process::{executable_list, ChildGuard};
use crate::service::{CompletedProcess, ServiceError, ServiceIo};
use crate::service_live::LiveServiceIo;
use crate::worker_service::{self, WorkerService};
use crate::{fleet_router_client_live, free_pool_lane, json::Value, tool_programs};
use std::collections::BTreeMap;
use std::env;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct LaunchAgent;

impl ServiceIo for LaunchAgent {
    // worker_service.py: def install(worker_args, *, home=None, load=False, runner=subprocess.run, uid=None, **kw)
    fn run(&mut self, argv: &[String]) -> Result<CompletedProcess, ServiceError> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| ServiceError::new("empty command"))?;
        let mut command = Command::new(program);
        command.args(args);
        let paths = executable_list(&command, true);
        let error = |e| ServiceError::from_io(&e, Path::new(program));
        let mut child =
            ChildGuard(agiw_posix_sys::subprocess::spawn(command, &paths, true).map_err(error)?);
        let start = Instant::now();
        loop {
            if let Some(status) = child.0.try_wait().map_err(error)? {
                return Ok(CompletedProcess {
                    returncode: status
                        .code()
                        .unwrap_or_else(|| -status.signal().unwrap_or(1)),
                    ..CompletedProcess::default()
                });
            }
            if start.elapsed() >= Duration::from_secs(60) {
                return Err(ServiceError::new("launchctl timed out after 60 seconds"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // worker_service.py: def install(worker_args, *, home=None, load=False, runner=subprocess.run, uid=None, **kw)
    fn write_definition(
        &mut self,
        path: &Path,
        data: &[u8],
        atomic: bool,
    ) -> Result<(), ServiceError> {
        LiveServiceIo.write_definition(path, data, atomic)
    }

    // service.py: def uninstall(self)
    fn remove_definition(&mut self, path: &Path) -> Result<bool, ServiceError> {
        LiveServiceIo.remove_definition(path)
    }

    // worker_service.py: def install(worker_args, *, home=None, load=False, runner=subprocess.run, uid=None, **kw)
    fn mkdir(&mut self, path: &Path) -> Result<(), ServiceError> {
        LiveServiceIo.mkdir(path)
    }
}

// worker_service.py: def main(argv=None)
pub fn worker(root: &Path, argv: &[String], columns: Option<&str>) -> ExitCode {
    let Some(home) = env::var_os("HOME").or_else(|| agiw_posix_sys::passwd_home(None)) else {
        return tool_programs::finish_buffered(
            1,
            "",
            "RuntimeError: Could not determine home directory.\n",
        );
    };
    let env = ["AGIW_NODE", "AGIW_GIT", "PATH"]
        .into_iter()
        .filter_map(|key| env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect::<BTreeMap<_, _>>();
    let python = free_pool_lane::which("python3", env.get("PATH").map(String::as_str))
        .and_then(|path| std::path::absolute(path).ok())
        .unwrap_or_else(|| "/usr/bin/python3".into());
    let python = match crate::python_str::utf8_decode(python.as_os_str().as_encoded_bytes()) {
        Ok(path) => path,
        Err(message) => {
            return tool_programs::finish_buffered(
                1,
                "",
                &format!("UnicodeDecodeError: {message}\n"),
            )
        }
    };
    let home = if home.is_empty() {
        Path::new("/")
    } else {
        Path::new(&home)
    };
    let service = WorkerService::new(root, home, &python, env);
    match worker_service::main(
        "worker_service.py",
        argv,
        columns,
        &service,
        &mut LaunchAgent,
    ) {
        Ok(exit) => tool_programs::finish_buffered(
            u8::try_from(exit.code).unwrap_or(1),
            &exit.stdout,
            &exit.stderr,
        ),
        Err(error) => {
            tool_programs::finish_buffered(1, "", &format!("ValueError: {}\n", error.message))
        }
    }
}

pub type JevOpener = Box<dyn FnMut(fleet_jev::Request<'_>) -> Option<(u16, Vec<u8>)>>;

// fleet_router_client.py: def main(argv=None)
pub fn router(
    root: &Path,
    argv: &[String],
    columns: Option<&str>,
    mut open: Option<JevOpener>,
) -> ExitCode {
    let mut judge = |state: &Value, questions: &Value| {
        let credential = env::var(fleet_jev::KEY_ENV).unwrap_or_default();
        JevJudge::new(&credential, fleet_jev::JEV_MODEL, 60.0)
            .call(state, questions, |request| open.as_mut()?(request))
    };
    let clock = || SystemTime::now().duration_since(UNIX_EPOCH);
    let (code, out, err) = fleet_router_client_live::main(
        argv,
        columns,
        root,
        Some(&mut judge),
        &mut || clock().map_or_else(|e| -e.duration().as_secs_f64(), |t| t.as_secs_f64()),
        || {
            clock().map_or_else(
                |e| -(e.duration().as_nanos() as i128),
                |t| t.as_nanos() as i128,
            )
        },
    );
    tool_programs::finish_buffered(code, &out, &err)
}
