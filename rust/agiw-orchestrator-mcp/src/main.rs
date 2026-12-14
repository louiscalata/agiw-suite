use agiw_orchestrator_mcp::http::{self, Settings};
use agiw_orchestrator_mcp::orchestrator::{Config, Orchestrator, DEFAULT_REPOS};
use agiw_orchestrator_mcp::posix_path;
use agiw_orchestrator_mcp::python_str::{strip, universal_newlines, utf8_decode};
use agiw_orchestrator_mcp::stdio::run_stdio;
use std::os::unix::fs::PermissionsExt;
use std::process::ExitCode;

const USAGE: &str = "usage: agiw-orchestrator [-h] [--stdio] [--host HOST] [--port PORT]\n                         [--token-file TOKEN_FILE] [--no-auth]\n                         [--allow-origin ALLOW_ORIGINS] [--root ROOT]\n                         [--free-pool-call FREE_POOL_CALL]\n                         [--fleet-config FLEET_CONFIG] [--gh GH]\n                         [--repo REPOS]\n";

struct Arguments {
    stdio: bool,
    host: String,
    port: u16,
    token_file: String,
    no_auth: bool,
    allow_origins: Vec<String>,
    root: String,
    free_pool_call: Option<String>,
    fleet_configs: Vec<String>,
    gh: String,
    repos: Vec<String>,
}

// CPython 3.13, Lib/argparse.py: def error(self, message)
fn usage_error(message: &str) -> ! {
    eprintln!("{USAGE}agiw-orchestrator: error: {message}");
    std::process::exit(2);
}

// agiw-suite, agiw/orchestrator_mcp.py: def _parser() -> argparse.ArgumentParser
fn parse_arguments(argv: &[String], home: &str) -> Arguments {
    let mut arguments = Arguments {
        stdio: false,
        host: "127.0.0.1".to_string(),
        port: 18795,
        token_file: format!("{home}/.config/agiw/orchestrator-mcp.token"),
        no_auth: false,
        allow_origins: Vec::new(),
        root: format!("{home}/pending-review/dot-orchestrator"),
        free_pool_call: None,
        fleet_configs: Vec::new(),
        gh: "gh".to_string(),
        repos: Vec::new(),
    };
    let mut index = 0;
    while index < argv.len() {
        let (flag, inline) = match argv[index].split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => {
                (flag.to_string(), Some(value.to_string()))
            }
            _ => (argv[index].clone(), None),
        };
        index += 1;
        match flag.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "--stdio" => arguments.stdio = true,
            "--no-auth" => arguments.no_auth = true,
            "--host" | "--port" | "--token-file" | "--allow-origin" | "--root"
            | "--free-pool-call" | "--fleet-config" | "--gh" | "--repo" => {
                let value = match inline {
                    Some(value) => value,
                    None if index < argv.len() && !argv[index].starts_with('-') => {
                        index += 1;
                        argv[index - 1].clone()
                    }
                    None => usage_error(&format!("argument {flag}: expected one argument")),
                };
                match flag.as_str() {
                    "--host" => arguments.host = value,
                    "--port" => {
                        arguments.port = match strip(&value).parse::<u16>() {
                            Ok(port) => port,
                            Err(_) => usage_error(&format!(
                                "argument --port: invalid int value: '{value}'"
                            )),
                        }
                    }
                    "--token-file" => arguments.token_file = value,
                    "--allow-origin" => arguments.allow_origins.push(value),
                    "--root" => arguments.root = value,
                    "--free-pool-call" => arguments.free_pool_call = Some(value),
                    "--fleet-config" => arguments.fleet_configs.push(value),
                    "--gh" => arguments.gh = value,
                    _ => arguments.repos.push(value),
                }
            }
            other => usage_error(&format!("unrecognized arguments: {other}")),
        }
    }
    arguments
}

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
    let arguments = parse_arguments(&argv, &home);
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
        fleet_configs: arguments.fleet_configs,
        gh: arguments.gh,
        repos: if arguments.repos.is_empty() {
            DEFAULT_REPOS.iter().map(|r| r.to_string()).collect()
        } else {
            arguments.repos
        },
    };
    let orchestrator = Orchestrator::new(config);
    let allow_origins = if arguments.allow_origins.is_empty() {
        vec!["https://chatgpt.com".to_string()]
    } else {
        arguments.allow_origins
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
                Some(token) => http::serve_forever(
                    http::bind(&arguments.host, arguments.port),
                    Settings {
                        orchestrator,
                        token,
                        allow_origins,
                    },
                ),
            }
            sender.send(()).expect("main thread waits");
        })
        .expect("spawn main worker");
    receiver.recv().expect("worker finished");
    ExitCode::SUCCESS
}
