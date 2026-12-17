use std::ffi::c_void;
use std::io;
use std::net::{SocketAddrV4, UdpSocket};
use std::os::fd::AsRawFd;
use std::ptr;

const AF_INET: i32 = 2;
const SOCK_DGRAM: i32 = 2;
#[cfg(target_os = "macos")]
const SOL_SOCKET: i32 = 0xffff;
#[cfg(target_os = "macos")]
const SO_REUSEADDR: i32 = 4;
#[cfg(target_os = "linux")]
const SOL_SOCKET: i32 = 1;
#[cfg(target_os = "linux")]
const SO_REUSEADDR: i32 = 2;

extern "C" {
    // POSIX.1-2017, sys/socket.h: int setsockopt(int, int, int, const void *, socklen_t) as called by peer_link.py: def start(self)
    fn setsockopt(fd: i32, level: i32, option: i32, data: *const c_void, size: u32) -> i32;
}

// peer_link.py: def _build_parser()
pub fn hostname() -> io::Result<String> {
    let name = crate::at::hostname_buffer()?;
    let end = name
        .iter()
        .position(|&c| c == 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    String::from_utf8(name[..end].to_vec()).map_err(|_| io::ErrorKind::InvalidData.into())
}

// peer_link.py: def start(self)
fn datagram() -> io::Result<UdpSocket> {
    #[cfg(target_os = "linux")]
    let kind = SOCK_DGRAM | super::O_CLOEXEC;
    #[cfg(target_os = "macos")]
    let kind = SOCK_DGRAM;
    let udp = UdpSocket::from(crate::at::socket_fd(AF_INET, kind)?);
    #[cfg(target_os = "macos")]
    super::replace_descriptor_flags(udp.as_raw_fd(), super::FD_CLOEXEC)?;
    Ok(udp)
}

// peer_link.py: def start(self)
fn reuse_address(udp: &UdpSocket) -> io::Result<()> {
    let yes = 1i32;
    let status = unsafe {
        setsockopt(
            udp.as_raw_fd(),
            SOL_SOCKET,
            SO_REUSEADDR,
            ptr::from_ref(&yes).cast(),
            size_of::<i32>() as u32,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// peer_link.py: def start(self)
pub fn bind_udp(addr: SocketAddrV4) -> io::Result<UdpSocket> {
    let udp = datagram()?;
    reuse_address(&udp)?;
    udp.set_broadcast(true)?;
    crate::at::bind_v4(&udp, addr.ip().octets(), addr.port())?;
    Ok(udp)
}
