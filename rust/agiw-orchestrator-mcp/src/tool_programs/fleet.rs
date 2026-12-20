use crate::fleet_local_pilot::{self as pilot, Command, Output, PilotError};
use crate::json::Value;
use crate::process::{self, Outcome};
use crate::python_str::{fsdecode, fsencode_with_message, universal_newlines, utf8_decode};
use crate::windows_worker_receipt_check::path_error;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::time::Duration;

// fleet_local_pilot.py: def node_binary()
pub fn pilot_env() -> Value {
    let mut env = Value::Object(Vec::new());
    for name in ["HOME", "PATH", "AGIW_NODE", "AGIW_GIT"] {
        if let Some(value) = std::env::var_os(name) {
            env.set(name, Value::string(fsdecode(&value)));
        }
    }
    env
}

// fleet_local_pilot.py: def get(url)
pub fn metadata(url: &str) -> Result<Value, PilotError> {
    pilot::get(url, |url, seconds, limit| {
        let failed = || PilotError {
            code: crate::fleet::REFUSED,
            message: "HEALTH_HTTP".into(),
        };
        let (port, path) = crate::inference_collect::loopback_port(url, true)
            .map_err(|_| failed())?
            .ok_or_else(failed)?;
        if !matches!(
            path.as_str(),
            "/health" | "/slots" | "/v1/models" | "/api/v0/models"
        ) {
            return Err(failed());
        }
        let reply = crate::http_client::get(
            "127.0.0.1",
            &format!("127.0.0.1:{port}"),
            port,
            &path,
            &[],
            Duration::from_secs(seconds),
            limit,
        )
        .ok_or_else(failed)?;
        Ok((reply.status, reply.body))
    })
}

// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
pub fn run_pilot(spec: Command<'_>) -> Result<Output, PilotError> {
    let invalid = || PilotError {
        code: "VALUEERROR",
        message: "invalid pilot command".into(),
    };
    let encode = |value| {
        fsencode_with_message(value).map_err(|(code, message)| PilotError { code, message })
    };
    let argv = spec
        .argv
        .iter()
        .map(encode)
        .collect::<Result<Vec<_>, _>>()?;
    let (program, args) = argv.split_first().ok_or_else(invalid)?;
    let Value::Object(entries) = &spec.env else {
        return Err(invalid());
    };
    let mut env = Vec::new();
    for (key, value) in entries {
        env.push((encode(key)?, encode(value.as_pystr().ok_or_else(invalid)?)?));
    }
    let timeout = Duration::from_secs(u64::try_from(spec.timeout_s).map_err(|_| invalid())?);
    let timed_out = || PilotError {
        code: "TIMEOUTEXPIRED",
        message: format!("Command timed out after {} seconds", spec.timeout_s),
    };
    let Some(input) = spec.input else {
        return match process::run_os(&argv, spec.cwd, &env, timeout) {
            Outcome::Exited {
                code,
                stdout,
                stderr,
            } => Ok(Output {
                code: code.unwrap_or(-1),
                stdout,
                stderr,
            }),
            Outcome::TimedOut => Err(timed_out()),
            Outcome::NotStarted(kind) => Err(PilotError {
                code: "OSERROR",
                message: io::Error::from(kind).to_string(),
            }),
            Outcome::Undecodable => Err(PilotError {
                code: "UNICODEDECODEERROR",
                message: "invalid UTF-8".into(),
            }),
        };
    };
    let mut command = std::process::Command::new(program);
    command.args(args).env_clear().envs(env);
    if let Some(dir) = spec.cwd {
        command.current_dir(dir);
    }
    let output = super::communicate(&mut command, input, timeout).map_err(|e| {
        if e.kind() == io::ErrorKind::TimedOut {
            timed_out()
        } else if e.raw_os_error().is_some() {
            path_error(e, Path::new(program))
        } else {
            PilotError {
                code: "OSERROR",
                message: e.to_string(),
            }
        }
    })?;
    let decode = |bytes: &[u8]| {
        utf8_decode(bytes)
            .map(|text| universal_newlines(&text))
            .map_err(|message| PilotError {
                code: "UNICODEDECODEERROR",
                message,
            })
    };
    Ok(Output {
        code: output
            .status
            .code()
            .unwrap_or_else(|| -output.status.signal().unwrap_or(1)),
        stdout: decode(&output.stdout)?,
        stderr: decode(&output.stderr)?,
    })
}
