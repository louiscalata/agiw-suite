use agiw_orchestrator_mcp::cli::{CliError, Context, Inputs, Result};
use agiw_orchestrator_mcp::json::{PyStr, Value};
use agiw_orchestrator_mcp::py_int::PyInt;
use agiw_orchestrator_mcp::service::{CompletedProcess, ServiceError, ServiceIo};
use agiw_orchestrator_mcp::state_lock::{self, StateLock};
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

pub static LOCK_CLOSES: AtomicUsize = AtomicUsize::new(0);

pub struct Fixture<'a> {
    pub home: &'a Path,
    pub scenario: &'a str,
    pub doc: Value,
    pub calls: RefCell<Vec<Value>>,
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub fn context<'a>(home: &'a Path, kind: &'a str, columns: &'a str) -> Context<'a> {
    Context {
        kind,
        detected: kind,
        hostname: "local.example",
        platform: if cfg!(target_os = "linux") {
            "linux"
        } else {
            "darwin"
        },
        version: &[3, 13, 18],
        home,
        python: "python3",
        env: Default::default(),
        now: Value::Float(1_700_000_000.5),
        columns: Some(columns),
    }
}

// agiw/cli.py: def cmd_serve(args, out)
pub fn strings(args: &[impl Clone + Into<PyStr>]) -> Value {
    Value::Array(args.iter().cloned().map(Value::string).collect())
}

impl Fixture<'_> {
    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn call(&self, values: Vec<Value>) {
        assert_ne!(self.scenario, "forbid");
        self.calls.borrow_mut().push(Value::Array(values));
    }
}

impl ServiceIo for Fixture<'_> {
    // agiw/cli.py: def cmd_service(args, out, manager)
    fn run(&mut self, argv: &[String]) -> std::result::Result<CompletedProcess, ServiceError> {
        let op = argv[1].as_str();
        self.call(vec![Value::string("run"), Value::string(op)]);
        let failure = match self.scenario {
            "runner_value" => Some(("VALUEERROR", "invalid runner input")),
            "runner_decode" => Some((
                "UNICODEDECODEERROR",
                "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte",
            )),
            "runner_subprocess" => Some(("SUBPROCESSERROR", "runner failed")),
            "runner_called" => Some((
                "CALLEDPROCESSERROR",
                "Command 'fixture' returned non-zero exit status 3.",
            )),
            "runner_timeout" => Some((
                "TIMEOUTEXPIRED",
                "Command 'fixture' timed out after 1 seconds",
            )),
            "runner_os" => Some(("CHILDPROCESSERROR", "no child")),
            "runner_unsupported" => Some(("UNSUPPORTEDOPERATION", "closed")),
            "runner_csv" => Some(("ERROR", "bad row")),
            "windows_cli" => Some(("CLIERROR", "runner refused")),
            "windows_unreachable" => Some((
                "CONTROLUNREACHABLE",
                "the peer link is running but did not answer: read error",
            )),
            _ => None,
        };
        if let Some((code, message)) = failure {
            return Err(ServiceError {
                code,
                message: message.into(),
            });
        }
        let running = self.scenario == "running";
        Ok(CompletedProcess {
            returncode: if running || op == "bootstrap" { 0 } else { 113 },
            stdout: if running {
                "state = running\n".into()
            } else {
                String::new()
            },
            stderr: String::new(),
        })
    }
    // agiw/cli.py: def cmd_service(args, out, manager)
    fn write_definition(
        &mut self,
        path: &Path,
        _: &[u8],
        _: bool,
    ) -> std::result::Result<(), ServiceError> {
        assert!(path.starts_with(self.home));
        Ok(())
    }
    // agiw/cli.py: def cmd_service(args, out, manager)
    fn mkdir(&mut self, path: &Path) -> std::result::Result<(), ServiceError> {
        assert!(path.starts_with(self.home));
        Ok(())
    }
    // agiw/cli.py: def cmd_uninstall(args, out, manager, probe=None)
    fn remove_definition(&mut self, path: &Path) -> std::result::Result<bool, ServiceError> {
        assert!(path.starts_with(self.home));
        Ok(false)
    }
}

impl Inputs for Fixture<'_> {
    // agiw/cli.py: def cmd_status(args, out)
    fn status_sample(&self, ctx: &Context<'_>) -> Result<(String, Value)> {
        let now = if self.scenario == "elapsed" && !self.calls.borrow().is_empty() {
            Value::Float(1_700_000_002.5)
        } else {
            ctx.now.clone()
        };
        Ok((ctx.hostname.into(), now))
    }

    // agiw/cli.py: def hold_state_lock(state_dir, *, busy_code=EXIT_FAILED)
    fn state_lock(&self, path: &Path) -> std::result::Result<StateLock, state_lock::Error> {
        match self.scenario {
            "verify_denied" => StateLock::with_io(
                path,
                |_| Err(std::io::Error::from_raw_os_error(13)),
                agiw_posix_sys::peer_feed::finish_write,
            ),
            "close_eio" => StateLock::with_io(path, Path::metadata, |file| {
                LOCK_CLOSES.fetch_add(1, Ordering::SeqCst);
                agiw_posix_sys::peer_feed::finish_write(file)?;
                Err(std::io::Error::from_raw_os_error(5))
            }),
            _ => StateLock::new(path),
        }
    }

    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn uncaught(&self, name: &str, message: &PyStr) -> PyStr {
        panic!("{name}: {}", message.as_str().unwrap_or_default())
    }

    // agiw/cli.py: def control(state_dir, port, method, path, body=None)
    fn control_request(
        &mut self,
        state_dir: &Path,
        port: &PyInt,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<(i32, Value)> {
        self.call(vec![
            Value::string(agiw_orchestrator_mcp::python_str::fsdecode(
                state_dir.as_os_str(),
            )),
            Value::Integer(port.lexeme()),
            Value::string(method),
            Value::string(path),
            body.unwrap_or(Value::Null),
        ]);
        match self.scenario {
            "home_error" => {
                let Value::String(message) = &self.doc else {
                    panic!("expected path text")
                };
                Err(CliError::raised(
                    "PERMISSIONERROR",
                    message.as_str().unwrap(),
                ))
            }
            "control_subprocess" => Err(CliError::raised("SUBPROCESSERROR", "control failed")),
            "denied_doc" => Ok((403, self.doc.clone())),
            "denied" => Err(CliError::raised("PERMISSIONERROR", "no access")),
            "missing" => Err(CliError::raised("FILENOTFOUNDERROR", "absent")),
            "refused" => Err(CliError::raised("CONNECTIONREFUSEDERROR", "refused")),
            "timeout" => Err(CliError::raised("TIMEOUTERROR", "timeout")),
            "http" => Err(CliError::raised("HTTPEXCEPTION", "bad")),
            "read" => Err(CliError::raised("VALUEERROR", "bad")),
            "interrupt" => Err(CliError::raised("KEYBOARDINTERRUPT", "")),
            "bad" => Ok((200, Value::Array(vec![]))),
            "error" => Ok((
                403,
                Value::object(vec![("error", Value::string("not allowed"))]),
            )),
            "other" => Ok((503, Value::Null)),
            _ => Ok((200, self.doc.clone())),
        }
    }
    // agiw/cli.py: def cmd_accept(args, out, read_pin)
    fn read_pin(&mut self, prompt: &str) -> Result<PyStr> {
        self.call(vec![Value::string("prompt"), Value::string(prompt)]);
        Ok("\t  000001\u{2002}".into())
    }
    // agiw/cli.py: def cmd_serve(args, out)
    fn serve(&mut self, argv: &[PyStr]) -> Result<i32> {
        self.call(vec![Value::string("serve"), strings(argv)]);
        Ok(7)
    }
    // agiw/cli.py: def cmd_restore_identity(args, out)
    fn restore_identity(&mut self, state_dir: &Path) -> Result<String> {
        self.call(vec![
            Value::string("restore"),
            Value::string(agiw_orchestrator_mcp::python_str::fsdecode(
                state_dir.as_os_str(),
            )),
        ]);
        Ok("fixture".into())
    }
    // agiw/cli.py: def peer_link_answers(state_dir, port, probe=None)
    fn probe(&self, port: &PyInt, proto: &str) -> Result<String> {
        self.call(vec![
            Value::string("probe"),
            Value::Integer(port.lexeme()),
            Value::string(proto),
        ]);
        match self.scenario {
            "probe_error" => Err(CliError::raised("PERMISSIONERROR", "denied")),
            "occupied" => Ok("in use".into()),
            "unknown" => Ok("unknown".into()),
            _ => Ok("free".into()),
        }
    }
    // agiw/cli.py: def cmd_doctor(args, out, manager)
    fn acl(&self, path: &Path, _: bool) -> std::result::Result<(), &'static str> {
        if self.scenario == "doctor_vanished" && path.ends_with("identity.json") {
            std::fs::remove_file(self.home.join("state/trusted/dummy.json")).unwrap();
        }
        Ok(())
    }
    // agiw/cli.py: def _link_or_reparse(path, info)
    fn is_reparse(&self, path: &Path, _: &std::fs::Metadata) -> bool {
        self.scenario == "junction" && path.ends_with("trusted")
    }
    // agiw/cli.py: def _purge_token(state_dir)
    fn unseal_private(&self, path: &Path, purpose: &str) -> Result<String> {
        assert!(path.starts_with(self.home));
        assert_eq!(purpose, "agiw-peer control-token");
        Ok("a".repeat(if self.scenario == "invalid" { 63 } else { 64 }))
    }
    // agiw/cli.py: def _cmd_uninstall(args, out, manager, probe=None)
    fn revoke_all(&mut self) -> Result<()> {
        self.call(vec![Value::string("revoke")]);
        Ok(())
    }
}
