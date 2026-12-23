use crate::{at, peer_socket};
use std::io;
use std::net::SocketAddrV4;

const SOCK_STREAM: i32 = 1;

// agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
pub fn tcp_probe_socket() -> io::Result<Box<dyn FnOnce(SocketAddrV4) -> io::Result<()>>> {
    let socket = at::socket_fd(peer_socket::AF_INET, SOCK_STREAM)?;
    Ok(Box::new(move |addr| {
        peer_socket::reuse_address(&socket)?;
        at::bind_v4(&socket, addr.ip().octets(), addr.port())
    }))
}

// agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
pub fn udp_probe_socket() -> io::Result<Box<dyn FnOnce(SocketAddrV4) -> io::Result<()>>> {
    const SOCK_DGRAM: i32 = 2;
    let socket = at::socket_fd(peer_socket::AF_INET, SOCK_DGRAM)?;
    Ok(Box::new(move |addr| {
        at::bind_v4(&socket, addr.ip().octets(), addr.port())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gap_getpass::tests::{oracle_io, ChildGuard};
    use std::net::{Ipv4Addr, TcpListener};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    const LOOPBACK: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
    const CHILD_MODE: &str = "AGIW_TCP_PROBE_CHILD";

    // agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
    fn check_child(command: &mut Command) {
        let temp = std::env::temp_dir();
        let mut child = ChildGuard(
            command
                .env_clear()
                .env("HOME", &temp)
                .env("TMPDIR", &temp)
                .env("XDG_CONFIG_HOME", &temp)
                .env("XDG_STATE_HOME", &temp)
                .env(CHILD_MODE, "1")
                .current_dir(&temp)
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .expect("probe child"),
        );
        assert!(child.wait_bounded().expect("probe child timeout").success());
    }

    #[test]
    // agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
    fn loopback_bind_matches_python() {
        let listener = TcpListener::bind(LOOPBACK).unwrap();
        let port = listener.local_addr().unwrap().port();
        tcp_probe_socket().unwrap()(LOOPBACK).unwrap();
        let occupied = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        let error = tcp_probe_socket().unwrap()(occupied).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
        check_child(
            Command::new(oracle_io::python())
                .args([
                    "-I",
                    "-B",
                    "-c",
                    include_str!("../tests/gap_tcp_probe.pyfragment"),
                ])
                .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
                .arg(port.to_string())
                .arg(error.raw_os_error().unwrap().to_string()),
        );
    }

    #[test]
    // agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
    fn isolated_descriptor_lifetime() {
        if std::env::var_os(CHILD_MODE).is_none() {
            return check_child(Command::new(std::env::current_exe().unwrap()).args([
                "--exact",
                "gap_tcp_probe::tests::isolated_descriptor_lifetime",
            ]));
        }
        const EBADF: i32 = 9;
        let listener = TcpListener::bind(LOOPBACK).unwrap();
        let occupied =
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
        let slot = listener.try_clone().unwrap();
        let fd = slot.as_raw_fd();
        drop(slot);
        for addr in [Some(LOOPBACK), Some(occupied), None] {
            let probe = tcp_probe_socket().unwrap();
            assert_ne!(crate::descriptor_flags(fd).unwrap() & crate::FD_CLOEXEC, 0);
            match addr {
                Some(addr) if addr == LOOPBACK => probe(addr).unwrap(),
                Some(addr) => assert_eq!(probe(addr).unwrap_err().kind(), io::ErrorKind::AddrInUse),
                None => drop(probe),
            }
            let error = crate::descriptor_flags(fd).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(EBADF));
        }
    }
}
