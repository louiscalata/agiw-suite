use crate::fleet_local_pilot::{self as pilot, Command, Output, PilotError};
use crate::json::Value;
use crate::process::{self, ChildGuard};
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
    metadata_with(url, |port, path, timeout| {
        crate::http_client::send_get(
            "127.0.0.1",
            &format!("127.0.0.1:{port}"),
            port,
            path,
            &[],
            timeout,
        )
    })
}

// fleet_local_pilot.py: def get(url)
fn metadata_with<R: io::Read>(
    url: &str,
    send: impl FnOnce(u16, &str, Duration) -> io::Result<R>,
) -> Result<Value, PilotError> {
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
        let stream = send(port, &path, Duration::from_secs(seconds)).map_err(|error| {
            let (_, reason) = crate::mem_guard_common::io_error_parts(&error, None);
            PilotError {
                code: "URLERROR",
                message: format!("<urlopen error {reason}>"),
            }
        })?;
        let mut reader = io::BufReader::new(stream);
        let (_, status, reason, headers) =
            crate::peer_link::client::response_head(&mut reader).map_err(|_| failed())?;
        if status != 200 {
            if (200..300).contains(&status)
                || matches!(status, 301 | 302 | 303 | 307 | 308)
                    && headers.iter().any(|(name, _)| {
                        name.eq_ignore_ascii_case("location") || name.eq_ignore_ascii_case("uri")
                    })
            {
                return Ok((status, Vec::new()));
            }
            return Err(PilotError {
                code: "HTTPERROR",
                message: format!("HTTP Error {status}: {reason}"),
            });
        }
        let body = crate::inference_collect::read_body(
            &mut reader,
            i32::from(status),
            &headers,
            limit.saturating_sub(1),
            false,
        )
        .map_err(|error| {
            if error.message == "oversize" {
                PilotError {
                    code: crate::fleet::REFUSED,
                    message: "METADATA_CAP".into(),
                }
            } else {
                failed()
            }
        })?;
        Ok((status, body))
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
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    if let Some(dir) = spec.cwd {
        command.current_dir(dir);
    }
    let deadline = std::time::Instant::now()
        .checked_add(timeout)
        .ok_or_else(invalid)?;
    if spec.input.is_some() {
        command.stdin(std::process::Stdio::piped());
    }
    command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let paths = process::executable_list(&command, false);
    let failure = |e: io::Error, path: &Path| {
        if e.kind() == io::ErrorKind::TimedOut {
            timed_out()
        } else if e.raw_os_error().is_some() {
            path_error(e, path)
        } else {
            PilotError {
                code: "OSERROR",
                message: e.to_string(),
            }
        }
    };
    let child = agiw_posix_sys::subprocess::spawn_ordered(command, &paths, &env).map_err(|e| {
        let path = spec.cwd.filter(|dir| match dir.metadata() {
            Ok(meta) => !meta.is_dir() && e.kind() == io::ErrorKind::NotADirectory,
            Err(err) => err.raw_os_error() == e.raw_os_error(),
        });
        failure(e, path.unwrap_or_else(|| Path::new(program)))
    })?;
    let output = super::collect_output(ChildGuard(child), spec.input, deadline)
        .map_err(|e| failure(e, Path::new(program)))?;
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

#[cfg(test)]
// fleet_local_pilot.py: def get(url)
fn metadata_oracle(module: &str, input: &str) -> String {
    let expected = std::process::Command::new("python3")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", "/tmp/pilot-fixture")
        .args([
            "-I",
            "-B",
            "-c",
            include_str!("../../tests/tool_programs_batch4.pyfragment"),
        ])
        .arg(crate::checkout::fixture::root())
        .args([module, input])
        .output()
        .unwrap();
    assert!(
        expected.status.success() && expected.stderr.is_empty(),
        "{expected:?}"
    );
    String::from_utf8(expected.stdout).unwrap()
}

#[cfg(all(test, target_os = "macos"))]
const ECONNREFUSED: i32 = 61;
#[cfg(all(test, target_os = "linux"))]
const ECONNREFUSED: i32 = 111;

#[test]
// fleet_local_pilot.py: def get(url)
fn metadata_connect_error() {
    for (name, errno) in [("ECONNREFUSED", ECONNREFUSED), ("EACCES", 13)] {
        let error = metadata_with("http://127.0.0.1:1/health", |port, path, timeout| {
            assert_eq!(
                (port, path, timeout),
                (1, "/health", Duration::from_secs(2))
            );
            Err::<&[u8], _>(io::Error::from_raw_os_error(errno))
        })
        .unwrap_err();
        assert_eq!(
            metadata_oracle("connect", name),
            format!("{} {}\n", error.code, error.message)
        );
    }
}

#[test]
// fleet_local_pilot.py: def readiness(url, model, getter=get)
fn metadata_health_and_readiness() {
    use crate::json::{dumps, loads_with_message, DUMPS_COMPACT};

    let wire = |status: &str, body: &str| {
        Value::string(format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ))
    };
    let models = wire(
        "200 OK",
        r#"{"data":[{"id":"demo","state":"loaded","loaded_context_length":10}]}"#,
    );
    let ok = r#"{"status":"ok"}"#;
    let padded = |size: usize| ok.to_owned() + &" ".repeat(size - ok.len());
    for health in [
        wire("200 OK", ok),
        Value::Null,
        wire("404 Not Found", ""),
        wire("500 Internal Server Error", ""),
        wire("503 Model warming up", ""),
        wire("204 No Content", ""),
        wire("302 Found", ""),
        wire("302 Found\r\nLocation: /other", ""),
        wire("200 OK", &padded(65536)),
        wire("200 OK", &padded(65537)),
    ] {
        let replies = Value::object(vec![
            ("/health", health),
            ("/v1/models", models.clone()),
            ("/slots", wire("200 OK", r#"[{"is_processing":false}]"#)),
            ("/api/v0/models", models.clone()),
        ]);
        let expected = metadata_oracle("health", &dumps(&replies, DUMPS_COMPACT));
        let mut trace = Vec::new();
        let getter = |url: &str| {
            let path = url.strip_prefix("http://127.0.0.1:1").unwrap();
            let result = metadata_with(url, |_, route, _| {
                assert_eq!(path, route);
                replies
                    .get(route)
                    .unwrap()
                    .as_str()
                    .map(str::as_bytes)
                    .ok_or_else(|| io::Error::from_raw_os_error(ECONNREFUSED))
            });
            let outcome = match &result {
                Ok(value) => value.clone(),
                Err(e) => Value::Array(vec![Value::string(e.code), Value::string(&e.message)]),
            };
            trace.push(Value::Array(vec![Value::string(path), outcome]));
            result
        };
        let ready = pilot::readiness(
            "http://127.0.0.1:1/v1/chat/completions",
            "demo",
            getter,
            || 88.0,
        )
        .unwrap();
        assert_eq!(
            Value::Array(vec![Value::Array(trace), ready.as_dict()]),
            loads_with_message(&expected).unwrap()
        );
    }
}
