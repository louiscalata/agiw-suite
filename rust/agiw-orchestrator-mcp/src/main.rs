use agiw_orchestrator_mcp::argparse::Parsed;
use agiw_orchestrator_mcp::checkout::checkout_root;
use agiw_orchestrator_mcp::http::{self, Settings};
use agiw_orchestrator_mcp::orchestrator::{parser, Config, Orchestrator, DEFAULT_REPOS};
use agiw_orchestrator_mcp::posix_path;
use agiw_orchestrator_mcp::python_str::{
    fsdecode, fsencode, strip, universal_newlines, utf8_decode,
};
use agiw_orchestrator_mcp::stdio::run_stdio;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::LazyLock;

struct Checkout;

impl AsRef<Path> for Checkout {
    // agiw/orchestrator_mcp.py: def _machines(self)
    fn as_ref(&self) -> &Path {
        static ROOT: LazyLock<PathBuf> = LazyLock::new(|| checkout_root(std::env::current_exe()));
        &ROOT
    }
}

// agiw-suite, agiw/orchestrator_mcp.py: def _read_token(path: Path | str) -> str
fn read_token(path: &Path) -> Result<String, String> {
    if path
        .as_os_str()
        .as_bytes()
        .starts_with(agiw_orchestrator_mcp::fleet::KEYCHAIN_PREFIX.as_bytes())
    {
        let text = path
            .to_str()
            .unwrap_or_else(|| panic!("{}", agiw_orchestrator_mcp::fleet::REFUSED));
        let raw =
            agiw_orchestrator_mcp::fleet::load_token(text).unwrap_or_else(|code| panic!("{code}"));
        return utf8_decode(&raw);
    }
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

// agiw-suite, agiw/orchestrator_mcp.py: def main(argv: list[str] | None = None) -> int
fn main() -> ExitCode {
    let unknown_home = || {
        let _ = writeln!(
            std::io::stderr(),
            "RuntimeError: Could not determine home directory."
        );
        ExitCode::FAILURE
    };
    let Some(home) = std::env::var_os("HOME").or_else(|| agiw_posix_sys::passwd_home(None)) else {
        return unknown_home();
    };
    let home = fsdecode(&home);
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
            print!("{stdout}");
            eprint!("{stderr}");
            return ExitCode::from(code);
        }
    };
    let stdio = arguments["stdio"].as_bool();
    let host = arguments["host"].as_pystr().expect("host").clone();
    let port = arguments["port"].as_int().lexeme();
    if arguments["no_auth"].as_bool() && !stdio {
        eprintln!("--no-auth is allowed only with --stdio");
        return ExitCode::from(2);
    }
    if !stdio && !host.as_str().is_some_and(http::is_loopback) {
        eprintln!("host must be a loopback address");
        return ExitCode::from(2);
    }
    let path = |name: &str| {
        let value = posix_path::pure_text(arguments[name].as_pystr()?);
        let expanded = posix_path::try_expanduser_text(&value, Some(&home)).ok()?;
        if expanded.starts_with("~") {
            return None;
        }
        fsencode(&posix_path::pure_text(&expanded))
            .ok()
            .map(PathBuf::from)
    };
    let token = if stdio {
        None
    } else {
        let Some(token_file) = path("token_file") else {
            return unknown_home();
        };
        match read_token(&token_file) {
            Ok(token) => Some(token),
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::from(2);
            }
        }
    };
    let Some(root) = path("root") else {
        return unknown_home();
    };
    if path("token_file").is_none() {
        return unknown_home();
    }
    let config = Config {
        root,
        free_pool_call: arguments["free_pool_call"].as_pystr().cloned(),
        fleet_configs: arguments["fleet_config"]
            .as_strings()
            .expect("fleet_config"),
        gh: fsencode(arguments["gh"].as_pystr().expect("gh")).expect("filesystem argument"),
        repos: match arguments["repos"].as_strings() {
            Some(repos) if !repos.is_empty() => repos,
            _ => DEFAULT_REPOS.iter().map(|r| r.into()).collect(),
        },
    };
    let orchestrator = Orchestrator::with_checkout(Checkout, config);
    let allow_origins = match arguments["allow_origins"].as_strings() {
        Some(origins) if !origins.is_empty() => origins,
        _ => vec!["https://chatgpt.com".into()],
    };
    let worker = std::thread::Builder::new().stack_size(http::THREAD_STACK);
    let (sender, receiver) = std::sync::mpsc::channel();
    if worker
        .spawn(move || {
            let result = match token {
                None => run_stdio(
                    &orchestrator,
                    std::io::stdin().lock(),
                    std::io::stdout().lock(),
                ),
                Some(token) => {
                    let listener = http::bind(
                        host.as_str().expect("loopback"),
                        port.parse().expect("bind(): port must be 0-65535."),
                    );
                    agiw_posix_sys::exit_zero_on_sigint();
                    http::serve_forever(
                        listener,
                        Settings {
                            orchestrator,
                            token,
                            allow_origins,
                        },
                    );
                    Ok(())
                }
            };
            let _ = sender.send(result);
        })
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    match receiver.recv() {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(error)) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            ExitCode::FAILURE
        }
        Err(_) => ExitCode::FAILURE,
    }
}
