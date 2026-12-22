use agiw_orchestrator_mcp::argparse::Parsed;
use agiw_orchestrator_mcp::http::{self, Settings};
use agiw_orchestrator_mcp::json::PyStr;
use agiw_orchestrator_mcp::orchestrator::{parser, Config, Orchestrator, DEFAULT_REPOS};
use agiw_orchestrator_mcp::orchestrator_http::{make_http_server, startup_error};
use agiw_orchestrator_mcp::posix_path;
use agiw_orchestrator_mcp::python_str::{
    fsdecode, fsencode_with_message, strip, universal_newlines, utf8_decode,
};
use agiw_orchestrator_mcp::stdio::run_stdio;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

// agiw-suite, agiw/orchestrator_mcp.py: def _read_token(path: Path | str) -> str
fn read_token(
    path: &Path,
    lookup: impl FnOnce(&str) -> Result<Vec<u8>, &'static str>,
) -> Result<String, (u8, String)> {
    if path
        .as_os_str()
        .as_bytes()
        .starts_with(agiw_orchestrator_mcp::fleet::KEYCHAIN_PREFIX.as_bytes())
    {
        let raw = path
            .to_str()
            .ok_or(agiw_orchestrator_mcp::fleet::REFUSED)
            .and_then(lookup)
            .map_err(|code| (1, code.to_owned()))?;
        return utf8_decode(&raw).map_err(|message| (2, message));
    }
    file_token(path).map_err(|message| (2, message))
}

// agiw/orchestrator_mcp.py: def _read_token(path)
fn file_token(path: &Path) -> Result<String, String> {
    let required = || "token file is required".to_string();
    let info = std::fs::metadata(path).map_err(|_| required())?;
    let bytes = std::fs::read(path).map_err(|_| required())?;
    let text = universal_newlines(&utf8_decode(&bytes)?);
    let token = strip(&text).to_string();
    if token.is_empty() {
        return Err("token file is empty".to_string());
    }
    if info.permissions().mode() & 0o077 != 0 {
        return Err("token file permissions are too broad".to_string());
    }
    Ok(token)
}

// agiw/orchestrator_mcp.py: def main(argv=None)
fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(message) => {
            let _ = writeln!(std::io::stderr().lock(), "{message}");
            ExitCode::FAILURE
        }
    }
}

// agiw/orchestrator_mcp.py: def main(argv=None), class Config
fn run() -> Result<ExitCode, String> {
    const NO_HOME: &str = "RuntimeError: Could not determine home directory.";
    let home = std::env::var_os("HOME")
        .or_else(|| agiw_posix_sys::passwd_home(None))
        .ok_or(NO_HOME)?;
    let home = fsdecode(&home);
    if home.starts_with("~") {
        return Err(NO_HOME.into());
    }
    let argv: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|arg| fsdecode(&arg))
        .collect();
    let columns = std::env::var("COLUMNS").ok();
    let arguments = match parser(&home).parse_py_args(&argv, columns.as_deref()) {
        Parsed::Namespace(arguments) => arguments,
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => {
            let _ = std::io::stdout().lock().write_all(stdout.as_bytes());
            let _ = std::io::stderr().lock().write_all(stderr.as_bytes());
            return Ok(ExitCode::from(code));
        }
    };
    let stdio = arguments["stdio"].as_bool();
    let host = arguments["host"].as_pystr().cloned().unwrap_or_default();
    let address: String = host
        .codepoints()
        .map(|c| char::from_u32(c).unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    let port = arguments["port"].as_int().lexeme();
    if arguments["no_auth"].as_bool() && !stdio {
        let _ = writeln!(
            std::io::stderr().lock(),
            "--no-auth is allowed only with --stdio"
        );
        return Ok(ExitCode::from(2));
    }
    if !stdio && !http::is_loopback(&address) {
        let _ = writeln!(std::io::stderr().lock(), "host must be a loopback address");
        return Ok(ExitCode::from(2));
    }
    let encode = |value: &PyStr| {
        fsencode_with_message(value)
            .map_err(|(_, message)| format!("UnicodeEncodeError: {message}"))
    };
    let path = |name: &str| -> Result<PathBuf, String> {
        let value = arguments[name]
            .as_pystr()
            .ok_or("TypeError: expected str or os.PathLike object, not NoneType")?;
        let expanded = posix_path::try_expanduser_text(&posix_path::pure_text(value), Some(&home))
            .map_err(|message| format!("ValueError: {message}"))?;
        if expanded.starts_with("~") {
            return Err(NO_HOME.into());
        }
        encode(&posix_path::pure_text(&expanded)).map(PathBuf::from)
    };
    let token = if stdio {
        None
    } else {
        match read_token(&path("token_file")?, |text| {
            agiw_orchestrator_mcp::fleet::load_token(text)
        }) {
            Ok(token) => Some(token),
            Err((code, message)) => {
                let _ = writeln!(std::io::stderr().lock(), "{message}");
                return Ok(ExitCode::from(code));
            }
        }
    };
    let root = path("root")?;
    if stdio {
        path("token_file")?;
    }
    let config = Config {
        root,
        free_pool_call: arguments["free_pool_call"].as_pystr().cloned(),
        fleet_configs: arguments["fleet_config"]
            .as_strings()
            .ok_or("TypeError: expected a list of fleet configurations")?,
        gh: encode(
            arguments["gh"]
                .as_pystr()
                .ok_or("TypeError: expected str, not NoneType")?,
        )?,
        repos: match arguments["repos"].as_strings() {
            Some(repos) if !repos.is_empty() => repos,
            _ => DEFAULT_REPOS.iter().map(|r| r.into()).collect(),
        },
    };
    let orchestrator = Orchestrator::for_executable(config);
    let allow_origins = match arguments["allow_origins"].as_strings() {
        Some(origins) if !origins.is_empty() => origins,
        _ => vec!["https://chatgpt.com".into()],
    };
    let worker = std::thread::Builder::new().stack_size(http::THREAD_STACK);
    let (sender, receiver) = std::sync::mpsc::channel();
    let work = move || -> Result<ExitCode, String> {
        match token {
            None => run_stdio(
                &orchestrator,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            )
            .map_err(|error| error.to_string())?,
            Some(token) => {
                let port = port
                    .parse()
                    .map_err(|_| "OverflowError: bind(): port must be 0-65535.")?;
                if let Some((index, code)) = host
                    .codepoints()
                    .enumerate()
                    .find(|(_, c)| char::from_u32(*c).is_none())
                {
                    return Err(format!("UnicodeEncodeError: 'idna' codec can't encode character '\\u{code:04x}' in position {index}: Invalid character '\\u{code:04x}'"));
                }
                let server = make_http_server(
                    &address,
                    port,
                    Settings {
                        orchestrator,
                        token,
                        allow_origins,
                    },
                )
                .map_err(startup_error)?;
                agiw_posix_sys::exit_zero_on_sigint();
                server.serve_forever();
            }
        }
        Ok(ExitCode::SUCCESS)
    };
    worker
        .spawn(move || {
            let _ = sender.send(work());
        })
        .map_err(|_| "RuntimeError: can't start new thread")?;
    receiver
        .recv()
        .map_err(|_| "RuntimeError: worker exited without a result")?
}

#[cfg(test)]
#[path = "../tests/suite_oracle/mod.rs"]
pub mod suite_oracle;

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn keychain_failures() {
    use agiw_orchestrator_mcp::json::Value;
    let mut oracle =
        suite_oracle::Oracle::new(include_str!("../tests/fleet_router_client_live.pyfragment"));
    for failure in ["CALLEDPROCESSERROR", "TIMEOUTEXPIRED", "FILENOTFOUNDERROR"] {
        let (code, message) = read_token(Path::new("keychain:demo"), |_| Err(failure)).unwrap_err();
        let case = Value::object(vec![
            ("lookup", Value::string(failure)),
            ("orchestrator", Value::Bool(true)),
        ]);
        assert_eq!(
            Value::Array(vec![Value::integer(code.into()), Value::string(message)]),
            oracle.ask(&case)
        );
    }
}
