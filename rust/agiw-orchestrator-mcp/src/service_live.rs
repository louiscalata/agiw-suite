use crate::process::ChildGuard;
use crate::service::{CompletedProcess, ServiceError, ServiceIo};
use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

pub struct LiveServiceIo;

impl ServiceIo for LiveServiceIo {
    // agiw/service.py: def real_runner(argv)
    fn run(&mut self, argv: &[String]) -> Result<CompletedProcess, ServiceError> {
        crate::service::real_runner(argv, |argv, timeout| {
            if argv.is_empty() {
                return Err(ServiceError::new("argv is empty"));
            }
            let mut command = Command::new(&argv[0]);
            command
                .args(&argv[1..])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = match command.spawn() {
                Ok(child) => ChildGuard(child),
                Err(error) => return Err(ServiceError::from_io(&error, Path::new(&argv[0]))),
            };
            let mut stdout_pipe = child
                .0
                .stdout
                .take()
                .ok_or_else(|| ServiceError::new("stdout is not piped"))?;
            let mut stderr_pipe = child
                .0
                .stderr
                .take()
                .ok_or_else(|| ServiceError::new("stderr is not piped"))?;
            let (stdout_tx, stdout_rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let result = stdout_pipe.read_to_end(&mut buffer).map(|_| buffer);
                drop(stdout_tx.send(result));
            });
            let (stderr_tx, stderr_rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let result = stderr_pipe.read_to_end(&mut buffer).map(|_| buffer);
                drop(stderr_tx.send(result));
            });
            let deadline = Instant::now() + timeout;
            let timeout_error = || {
                let rendered = format!(
                    "[{}]",
                    argv.iter()
                        .map(String::as_str)
                        .map(crate::python_str::repr)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                ServiceError {
                    code: "TIMEOUTEXPIRED",
                    message: format!(
                        "Command '{rendered}' timed out after {} seconds",
                        timeout.as_secs()
                    ),
                }
            };
            let recv =
                |pipe: &Receiver<std::io::Result<Vec<u8>>>| -> Result<Vec<u8>, ServiceError> {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(timeout_error());
                    }
                    match pipe.recv_timeout(left) {
                        Ok(Ok(bytes)) => Ok(bytes),
                        Ok(Err(error)) => Err(ServiceError::from_io(&error, Path::new(&argv[0]))),
                        Err(mpsc::RecvTimeoutError::Timeout) => Err(timeout_error()),
                        Err(mpsc::RecvTimeoutError::Disconnected) => Err(ServiceError {
                            code: "SUBPROCESSERROR",
                            message: "child pipe closed".to_string(),
                        }),
                    }
                };
            let stdout = recv(&stdout_rx)?;
            let stderr = recv(&stderr_rx)?;
            loop {
                match child.0.try_wait() {
                    Ok(Some(status)) => {
                        let returncode = status
                            .code()
                            .unwrap_or_else(|| -status.signal().unwrap_or(1));
                        return Ok((returncode, stdout, stderr));
                    }
                    Ok(None) => {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Err(timeout_error());
                        }
                        std::thread::sleep(Duration::from_millis(5).min(left));
                    }
                    Err(error) => {
                        return Err(ServiceError::from_io(&error, Path::new(&argv[0])));
                    }
                }
            }
        })
    }

    // agiw/service.py: def _write_definition(self)
    fn write_definition(
        &mut self,
        path: &Path,
        data: &[u8],
        atomic: bool,
    ) -> Result<(), ServiceError> {
        crate::service::write_definition(path, data, atomic)
    }

    // agiw/service.py: def uninstall(self)
    fn remove_definition(&mut self, path: &Path) -> Result<bool, ServiceError> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(ServiceError::from_io(&error, path)),
        }
    }

    // agiw/service.py: def install(self)
    fn mkdir(&mut self, path: &Path) -> Result<(), ServiceError> {
        std::fs::create_dir_all(path).map_err(|error| ServiceError::from_io(&error, path))
    }
}
