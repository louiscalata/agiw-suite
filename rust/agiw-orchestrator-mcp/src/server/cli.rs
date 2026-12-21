use crate::argparse::{terminal_columns, ArgumentParser, Help, Kind, Parsed, Type, Value};
use crate::json::{PyStr, INT_MAX_STR_DIGITS};
use crate::model_control::{ControlError, Outcome};
use crate::posix_path;
use crate::py_int::PyInt;
use crate::python_str::{int_digits_unbounded, repr};
use std::io::BufRead;
use std::path::Path;

// server.py: def read_native_capability(parent_pid, stream=None)
pub fn read_native_capability(parent_pid: i32, stream: impl BufRead) -> Option<String> {
    try_read_native_capability(parent_pid, stream)
        .ok()
        .flatten()
}

// server.py: def read_native_capability(parent_pid, stream=None)
pub(super) fn try_read_native_capability(
    parent_pid: i32,
    stream: impl BufRead,
) -> std::io::Result<Option<String>> {
    if parent_pid == 0 || parent_pid != agiw_posix_sys::getppid() {
        return Ok(None);
    }
    let mut bytes = stream.bytes();
    let mut line = String::with_capacity(64);
    let mut valid = true;
    for _ in 0..66 {
        let Some(byte) = bytes.next().transpose()? else {
            return Ok(None);
        };
        match byte {
            b'\n' => return Ok((valid && line.len() == 64).then_some(line)),
            b'0'..=b'9' | b'a'..=b'f' => line.push(char::from(byte)),
            _ => {
                valid = false;
                for _ in 1..byte.leading_ones() {
                    if bytes.next().transpose()?.is_none() {
                        return Ok(None);
                    }
                }
            }
        }
    }
    Ok(None)
}

// server.py: def parse_port(value)
pub fn parse_port(value: &str) -> Outcome<u16> {
    let Some((negative, digits)) = int_digits_unbounded(value) else {
        let quoted = repr(value).chars().take(200).collect::<String>();
        return Err(ControlError::exception(
            "ValueError",
            format!("invalid literal for int() with base 10: {quoted}"),
        ));
    };
    if digits.len() > INT_MAX_STR_DIGITS {
        return Err(ControlError::exception(
            "ValueError",
            format!("Exceeds the limit ({INT_MAX_STR_DIGITS} digits) for integer string conversion: value has {} digits; use sys.set_int_max_str_digits() to increase the limit", digits.len()),
        ));
    }
    digits
        .parse::<u16>()
        .ok()
        .filter(|port| !negative || *port == 0)
        .ok_or_else(|| {
            ControlError::exception("ArgumentTypeError", "port must be between 0 and 65535")
        })
}

// server.py: def main()
fn parser() -> ArgumentParser {
    let mut parser = ArgumentParser::new("server.py", None);
    let port = parser.add_argument(&["--port"], Kind::Store);
    port.type_func = Type::Port;
    port.default = Some(Value::Int(PyInt::from_i128(0)));
    port.help = Help::Text("TCP port (0 asks the OS for a free port)".into());
    parser
        .add_argument(&["--parent-pid"], Kind::Store)
        .type_func = Type::Int;
    parser.add_argument(&["--durable-model-control"], Kind::StoreTrue);
    parser.add_argument(&["--l2-open"], Kind::StoreTrue).help = Help::Text(
        "enable owner actions after the L2 handover has been verified (default: read-only)".into(),
    );
    parser
        .add_argument(&["--publish-status"], Kind::StoreTrue)
        .help = Help::Text(
        concat!(
        "write this Mac's presence to llm-lab/status/agiw-peers/<host>.json on SharedChami ",
        "every 10 s for the PC edition (opt-in; mac-status.json belongs to the Mac status script)"
    )
        .into(),
    );
    parser.add_argument(&["--peer-link"], Kind::StoreTrue).help = Help::Text(
        concat!(
        "publish presence as --publish-status does, and announce this Mac on the LAN and serve ",
        "its status to paired AGIW machines (read-only)"
    )
        .into(),
    );
    parser.add_argument(&["--config"], Kind::Store).help = Help::Text(
        concat!(
            "JSON with publishStatus / peerLink booleans ",
            "(default: ~/Library/Application Support/AGIW/config.json)"
        )
        .into(),
    );
    parser
        .add_argument(&["--check-jobs-config"], Kind::Store)
        .help = Help::Text(
        concat!(
            "absolute JSON path that names the check-job state, dataset, sample sets, ",
            "lanes and budget; serves the read-only check-job routes with the ",
            "submission gate closed (default: none)"
        )
        .into(),
    );
    parser
}

// server.py: def main()
pub fn config_error(columns: Option<&str>) -> Parsed {
    parser().error("--config file does not exist", terminal_columns(columns))
}

// server.py: def main()
pub fn parse_args(args: &[String], columns: Option<&str>) -> Parsed {
    let args = args.iter().map(PyStr::from).collect::<Vec<_>>();
    parse_py_args(&args, columns)
}

// server.py: def main()
pub fn parse_py_args(args: &[PyStr], columns: Option<&str>) -> Parsed {
    let mut parsed = parser().parse_py_args(args, columns);
    if let Parsed::Namespace(namespace) = &mut parsed {
        for key in ["config", "check_jobs_config"] {
            if let Some(Value::Str(path)) = namespace.get_mut(key) {
                *path = posix_path::pure_text(path);
                if key == "config"
                    && !crate::python_str::fsencode(path)
                        .is_ok_and(|name| Path::new(&name).exists())
                {
                    return config_error(columns);
                }
            }
        }
    }
    parsed
}
