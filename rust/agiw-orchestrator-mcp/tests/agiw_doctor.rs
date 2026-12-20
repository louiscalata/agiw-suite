pub mod cli_fixture;
mod fixture_dir;
#[path = "cli_fixture/program.rs"]
mod program;
pub mod suite_oracle;

use agiw_orchestrator_mcp::cli_live::LiveInputs;
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::{agiw_program, cli};
use agiw_posix_sys::gap_tcp_probe::tcp_probe_socket;
use fixture_dir::FixtureDir;
use program::{isolate, python};
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use suite_oracle::{corpus, oracle_io};

// agiw/cli.py: def cmd_doctor(args, out, manager)
fn doctor_round(
    listener: TcpListener,
    prefix: &str,
    ctx: &cli::Context<'_>,
    inputs: &mut LiveInputs,
    oracle: &mut oracle_io::Oracle,
) -> io::Result<()> {
    let port = listener.local_addr().unwrap().port();
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let control = || tcp_probe_socket().expect("open control socket")(address);
    let argv = [
        "--state-dir".into(),
        ctx.home.join("state").display().to_string(),
        "--status-port".into(),
        format!("{prefix}{port}"),
        "doctor".into(),
        "--beacon-port".into(),
        "0".into(),
    ];
    let request = json::dumps(&cli_fixture::strings(&argv), json::DUMPS_COMPACT);
    let mut answers = || (oracle.ask(&request), cli::main(&argv, ctx, inputs));
    let check = |(expected, actual): (String, cli::Output), state: &str| {
        assert_eq!(actual.code, 0);
        assert!(actual.stderr.is_empty());
        assert!(actual.stdout.contains(&format!("tcp/{port}: {state}")));
        assert_eq!(
            json::loads(&expected, json::LOADS),
            json::Parsed::Value(Value::String(actual.stdout))
        );
    };
    check(answers(), "in use");
    drop(listener);
    control()?;
    let free = answers();
    control()?;
    check(free, "free for the peer link");
    Ok(())
}

#[test]
// agiw/cli.py: def cmd_doctor(args, out, manager)
fn doctor_tcp_ports() {
    const MAX_ROUNDS: usize = 20;
    let home = FixtureDir::new("agiw-doctor-");
    let mut command = python("doctor");
    isolate(&mut command, &home.0);
    let mut oracle = oracle_io::Oracle::new(&mut command);
    let version: Vec<i64> = oracle
        .read()
        .trim()
        .split('.')
        .map(|s| s.parse().unwrap())
        .collect();
    let mut ctx = cli_fixture::context(&home.0, "mac", "80");
    ctx.version = &version;
    let open: agiw_program::TcpProbe = Box::new(tcp_probe_socket);
    let mut inputs = LiveInputs::new(
        Box::new(|_| unreachable!()),
        Box::new(|| unreachable!()),
        Box::new(move |tcp| agiw_program::socket(tcp, &open)),
        Box::new(|_| unreachable!()),
    )
    .with_address(Ipv4Addr::LOCALHOST);
    let (mut rng, count) = corpus(4);
    for i in 0..=count {
        let prefix = if i == 0 {
            ""
        } else {
            rng.choice(&["", "+", "00", "+0"])
        };
        let mut attempted = Vec::new();
        for round in 1..=MAX_ROUNDS {
            let listener = (0..64)
                .map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap())
                .find(|s| {
                    let port = s.local_addr().unwrap().port();
                    port > 40000 && !attempted.contains(&port)
                })
                .expect("new high ephemeral port");
            let port = listener.local_addr().unwrap().port();
            attempted.push(port);
            match doctor_round(listener, prefix, &ctx, &mut inputs, &mut oracle) {
                Ok(()) => break,
                Err(error) => assert!(
                    round < MAX_ROUNDS,
                    "control bind failed on port {port} after {round} rounds: {error}"
                ),
            }
        }
    }
    oracle.finish();
}
