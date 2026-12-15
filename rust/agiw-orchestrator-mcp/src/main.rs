use agiw_orchestrator_mcp::argparse::{parse_args, Parsed};
use agiw_orchestrator_mcp::http::{self, Settings};
use agiw_orchestrator_mcp::orchestrator::{Config, Orchestrator, DEFAULT_REPOS};
use agiw_orchestrator_mcp::posix_path;
use agiw_orchestrator_mcp::python_str::{strip, universal_newlines, utf8_decode};
use agiw_orchestrator_mcp::stdio::run_stdio;
use std::os::unix::fs::PermissionsExt;
use std::process::ExitCode;

// agiw-suite, agiw/orchestrator_mcp.py: def _read_token(path: Path) -> str
fn read_token(path: &str) -> Result<String, String> {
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
    let home = std::env::var("HOME").expect("HOME is set");
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let columns = std::env::var("COLUMNS").ok();
    let arguments = match parse_args(&argv, &home, columns.as_deref()) {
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
    if arguments.no_auth && !arguments.stdio {
        eprintln!("--no-auth is allowed only with --stdio");
        return ExitCode::from(2);
    }
    if !arguments.stdio && !http::is_loopback(&arguments.host) {
        eprintln!("host must be a loopback address");
        return ExitCode::from(2);
    }
    let token_file = posix_path::pure(&posix_path::expanduser(&arguments.token_file, Some(&home)));
    let token = if arguments.stdio {
        None
    } else {
        match read_token(&token_file) {
            Ok(token) => Some(token),
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::from(2);
            }
        }
    };
    let config = Config {
        root: posix_path::pure(&posix_path::expanduser(&arguments.root, Some(&home))),
        free_pool_call: arguments.free_pool_call,
        fleet_configs: arguments.fleet_config,
        gh: arguments.gh,
        repos: match arguments.repos {
            Some(repos) if !repos.is_empty() => repos,
            _ => DEFAULT_REPOS.iter().map(|r| r.to_string()).collect(),
        },
    };
    let orchestrator = Orchestrator::new(config);
    let allow_origins = match arguments.allow_origins {
        Some(origins) if !origins.is_empty() => origins,
        _ => vec!["https://chatgpt.com".to_string()],
    };
    let worker = std::thread::Builder::new().stack_size(http::THREAD_STACK);
    let (sender, receiver) = std::sync::mpsc::channel();
    worker
        .spawn(move || {
            match token {
                None => run_stdio(
                    &orchestrator,
                    std::io::stdin().lock(),
                    std::io::stdout().lock(),
                ),
                Some(token) => {
                    let listener = http::bind(
                        &arguments.host,
                        arguments
                            .port
                            .lexeme()
                            .parse()
                            .expect("bind(): port must be 0-65535."),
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
                }
            }
            sender.send(()).expect("main thread waits");
        })
        .expect("spawn main worker");
    receiver.recv().expect("worker finished");
    ExitCode::SUCCESS
}
