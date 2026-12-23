use crate::oracle_child::Process;
use agiw_orchestrator_mcp::machine_links::RESERVED_PORTS;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

// CPython 3.13, Lib/socket.py: def create_connection(address, timeout=..., source_address=None, *, all_errors=False)
fn address(port: u16) -> SocketAddr {
    assert!(!RESERVED_PORTS.contains(&port) && !matches!(port, 0 | 38400 | 38511));
    (Ipv4Addr::LOCALHOST, port).into()
}

// CPython 3.13, Lib/socket.py: def close(self)
pub fn reset(home: &Path, port: u16, payload: &[u8], count: usize) {
    let mut process = Process::spawn(
        Command::new(crate::python_version::python())
            .args([
                "-I",
                "-B",
                "-c",
                include_str!("../socket_resets.pyfragment"),
            ])
            .arg(address(port).port().to_string())
            .arg(count.to_string())
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .current_dir(home),
    );
    process
        .child
        .0
        .stdin
        .take()
        .expect("input")
        .write_all(payload)
        .expect("request");
    process.check();
    assert_eq!(
        std::io::read_to_string(process.child.0.stdout.take().expect("output")).unwrap(),
        ""
    );
}

// CPython 3.13, Lib/socket.py: def create_connection(address, timeout=..., source_address=None, *, all_errors=False)
pub fn idle(port: u16, count: usize) -> Vec<TcpStream> {
    let endpoint = address(port);
    (0..count)
        .map(|_| {
            TcpStream::connect_timeout(&endpoint, Duration::from_secs(5)).expect("idle client")
        })
        .collect()
}
