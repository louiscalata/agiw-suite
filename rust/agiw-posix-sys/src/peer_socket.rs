use std::ffi::{c_char, c_void};
use std::io;
use std::net::{SocketAddrV4, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd};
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

#[repr(C)]
struct SockAddrIn {
    #[cfg(target_os = "macos")]
    len: u8,
    #[cfg(target_os = "macos")]
    family: u8,
    #[cfg(target_os = "linux")]
    family: u16,
    port: u16,
    address: u32,
    padding: [u8; 8],
}

extern "C" {
    // POSIX.1-2017, sys/socket.h: int socket(int, int, int) as called by peer_link.py: def start(self)
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    // POSIX.1-2017, sys/socket.h: int setsockopt(int, int, int, const void *, socklen_t) as called by peer_link.py: def start(self)
    fn setsockopt(fd: i32, level: i32, option: i32, data: *const c_void, size: u32) -> i32;
    // POSIX.1-2017, sys/socket.h: int bind(int, const struct sockaddr *, socklen_t) as called by peer_link.py: def start(self)
    fn bind(fd: i32, addr: *const SockAddrIn, size: u32) -> i32;
    // POSIX.1-2017, unistd.h: int gethostname(char *, size_t) as called by peer_link.py: def _build_parser()
    fn gethostname(name: *mut c_char, len: usize) -> i32;
}

// peer_link.py: def _build_parser()
pub fn hostname() -> io::Result<String> {
    let mut name = [0u8; 1024];
    let status = unsafe { gethostname(name.as_mut_ptr().cast(), name.len()) };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    let end = name
        .iter()
        .position(|&c| c == 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    String::from_utf8(name[..end].to_vec()).map_err(|_| io::ErrorKind::InvalidData.into())
}

// peer_link.py: def start(self)
fn udp_descriptor() -> io::Result<i32> {
    #[cfg(target_os = "linux")]
    let kind = SOCK_DGRAM | super::O_CLOEXEC;
    #[cfg(target_os = "macos")]
    let kind = SOCK_DGRAM;
    let fd = unsafe { socket(AF_INET, kind, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

// peer_link.py: def start(self)
fn datagram() -> io::Result<UdpSocket> {
    let fd = udp_descriptor()?;
    let udp = unsafe { UdpSocket::from_raw_fd(fd) };
    #[cfg(target_os = "macos")]
    super::replace_descriptor_flags(fd, super::FD_CLOEXEC)?;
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
    let address = SockAddrIn {
        #[cfg(target_os = "macos")]
        len: size_of::<SockAddrIn>() as u8,
        family: AF_INET as _,
        port: addr.port().to_be(),
        address: u32::from_ne_bytes(addr.ip().octets()),
        padding: [0; 8],
    };
    let status = unsafe {
        bind(
            udp.as_raw_fd(),
            ptr::from_ref(&address),
            size_of::<SockAddrIn>() as u32,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(udp)
}
