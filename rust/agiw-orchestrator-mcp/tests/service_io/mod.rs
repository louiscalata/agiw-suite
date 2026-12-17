use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::service::{self, CompletedProcess, ServiceError, ServiceIo};
use std::fmt::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub struct Fixture {
    pub home: PathBuf,
    pub calls: Vec<Value>,
    pub responses: std::vec::IntoIter<CompletedProcess>,
}

// agiw/service.py: def command(self)
pub fn strings(values: &[String]) -> Value {
    Value::Array(values.iter().cloned().map(Value::string).collect())
}

// agiw/service.py: def render(self)
pub fn hex(data: &[u8]) -> Value {
    let mut bytes = String::with_capacity(data.len() * 2);
    for b in data {
        write!(bytes, "{b:02x}").expect("byte");
    }
    Value::string(bytes)
}

// agiw/service.py: def _write_definition(self)
pub fn written(path: &Path) -> Value {
    if !path.exists() {
        return Value::Null;
    }
    Value::Array(vec![
        hex(&std::fs::read(path).expect("read definition")),
        Value::integer(i128::from(
            path.metadata().expect("metadata").permissions().mode() & 0o777,
        )),
    ])
}

// agiw/service.py: def _run(self, argv, check=True)
pub fn exception(error: ServiceError) -> Value {
    Value::Array(vec![
        Value::string(error.code),
        Value::string(error.message),
    ])
}

impl ServiceIo for Fixture {
    // agiw/service.py: def real_runner(argv)
    fn run(&mut self, argv: &[String]) -> Result<CompletedProcess, ServiceError> {
        self.calls.push(strings(argv));
        let result = self.responses.next().expect("scheduled callback");
        match result.returncode {
            -999 => Err(ServiceError {
                code: "OSERROR",
                message: result.stderr,
            }),
            -998 => Err(ServiceError {
                code: "SUBPROCESSERROR",
                message: result.stderr,
            }),
            -997 => Err(ServiceError {
                code: "VALUEERROR",
                message: result.stderr,
            }),
            -996 => Err(ServiceError {
                code: "TYPEERROR",
                message: result.stderr,
            }),
            _ => Ok(result),
        }
    }
    // agiw/service.py: def _write_definition(self)
    fn write_definition(
        &mut self,
        path: &Path,
        data: &[u8],
        atomic: bool,
    ) -> Result<(), ServiceError> {
        assert!(path.starts_with(&self.home));
        service::write_definition(path, data, atomic)
    }
    // agiw/service.py: def uninstall(self)
    fn remove_definition(&mut self, path: &Path) -> Result<bool, ServiceError> {
        assert!(path.starts_with(&self.home));
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(ServiceError::from_io(&e, path)),
        }
    }
    // agiw/service.py: def install(self)
    fn mkdir(&mut self, path: &Path) -> Result<(), ServiceError> {
        assert!(path.starts_with(&self.home));
        std::fs::create_dir_all(path).map_err(|e| ServiceError::from_io(&e, path))
    }
    // agiw/service.py: def _confirm_windows_running(self, task)
    fn sleep(&mut self, seconds: f64) {
        self.calls.push(Value::Float(seconds));
    }
}
