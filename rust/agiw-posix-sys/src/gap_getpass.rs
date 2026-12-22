use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};

mod input;
use input::read_line;
pub use input::PasswordError;

static SIGINT_RECEIVED: AtomicBool = AtomicBool::new(false);
const KEYBOARD_INTERRUPT: &str = "KeyboardInterrupt";

#[cfg(target_os = "macos")]
const O_NOCTTY: i32 = 0x0002_0000;
#[cfg(target_os = "linux")]
const O_NOCTTY: i32 = 0o400;
#[cfg(target_os = "macos")]
const ECHO: u64 = 8;
#[cfg(target_os = "linux")]
const ECHO: u32 = 8;
const TCSAFLUSH: i32 = 2;
#[cfg(target_os = "macos")]
const TCSASOFT: i32 = 0x10;
#[cfg(target_os = "macos")]
const SETATTR_FLAGS: i32 = TCSAFLUSH | TCSASOFT;
#[cfg(target_os = "linux")]
const SETATTR_FLAGS: i32 = TCSAFLUSH;

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Copy, Clone)]
struct Termios {
    c_iflag: u64,
    c_oflag: u64,
    c_cflag: u64,
    c_lflag: u64,
    c_cc: [u8; 20],
    c_ispeed: u64,
    c_ospeed: u64,
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Copy, Clone)]
struct Termios {
    c_iflag: u32,
    c_oflag: u32,
    c_cflag: u32,
    c_lflag: u32,
    c_line: u8,
    c_cc: [u8; 32],
    c_ispeed: u32,
    c_ospeed: u32,
}

mod ffi {
    extern "C" {
        // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
        pub fn tcgetattr(fd: i32, termios_p: *mut super::Termios) -> i32;
        // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
        pub fn tcsetattr(fd: i32, optional_actions: i32, termios_p: *const super::Termios) -> i32;
    }
}

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
pub fn is_keyboard_interrupt(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Interrupted
        && error.raw_os_error().is_none()
        && error.to_string() == KEYBOARD_INTERRUPT
}

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
extern "C" fn record_sigint(_sig: i32) {
    SIGINT_RECEIVED.store(true, Ordering::Relaxed);
}

pub struct RestoreSigint(crate::SigAction);

impl RestoreSigint {
    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    pub fn received(&self) -> bool {
        SIGINT_RECEIVED.load(Ordering::Relaxed)
    }
}

impl Drop for RestoreSigint {
    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn drop(&mut self) {
        let _ = crate::try_sigint_action(Some(&self.0));
    }
}

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
pub fn capture_sigint() -> io::Result<Option<RestoreSigint>> {
    SIGINT_RECEIVED.store(false, Ordering::Relaxed);
    if crate::try_sigint_action(None)?.handler == crate::SIG_IGN {
        return Ok(None);
    }
    let previous = crate::try_sigint_action(Some(&crate::SigAction {
        handler: record_sigint as *const () as usize,
        ..crate::SigAction::default()
    }))?;
    Ok(Some(RestoreSigint(previous)))
}

struct Restore {
    fd: i32,
    saved: Termios,
    file_flags: i32,
    active: bool,
}

impl Restore {
    // getpass.py: def unix_getpass(prompt, stream)
    fn restore(&mut self) -> Result<(), PasswordError> {
        self.active = false;
        let terminal = loop {
            match tcsetattr(self.fd, SETATTR_FLAGS, &self.saved) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                result => break result,
            }
        };
        crate::replace_file_status_flags(self.fd, self.file_flags)?;
        terminal.map_err(PasswordError::Restore)
    }
}

impl Drop for Restore {
    // getpass.py: def unix_getpass(prompt, stream)
    fn drop(&mut self) {
        if self.active {
            let _ = self.restore();
        }
    }
}

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
pub fn getpass(prompt: &str) -> std::io::Result<String> {
    getpass_checked(prompt).map_err(Into::into)
}

// getpass.py: def unix_getpass(prompt, stream)
pub fn getpass_checked(prompt: &str) -> Result<String, PasswordError> {
    match open_tty() {
        Ok(tty) => read_password(&tty, &tty, prompt, true),
        Err(_) => read_from_stdio(prompt),
    }
}

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
fn open_tty() -> io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .custom_flags(O_NOCTTY)
        .open("/dev/tty")
}

// getpass.py: def unix_getpass(prompt, stream)
fn read_from_stdio(prompt: &str) -> Result<String, PasswordError> {
    read_password(io::stdin().lock(), io::stderr().lock(), prompt, true)
}

#[cfg(test)]
// getpass.py: def unix_getpass(prompt, stream)
fn read_hidden(tty: &File, prompt: &str) -> io::Result<String> {
    read_password(tty, tty, prompt, false).map_err(Into::into)
}

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
fn read_password(
    mut input: impl Read + AsFd,
    mut output: impl Write,
    prompt: &str,
    allow_fallback: bool,
) -> Result<String, PasswordError> {
    let _scope = crate::SIGINT_SCOPE
        .lock()
        .map_err(|_| io::Error::other("SIGINT lock poisoned"))?;
    let signal = capture_sigint()?;
    let fd = input.as_fd().as_raw_fd();
    let hidden = if let Some(mut terminal) = echo_off(fd)? {
        let line = emit(&mut output, prompt.as_bytes())
            .map_err(PasswordError::Io)
            .and_then(|()| read_line(&mut input, fd));
        match terminal.restore() {
            Ok(()) => Some(line),
            Err(PasswordError::Restore(_)) if line.is_err() => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let result = if let Some(line) = hidden {
        line
    } else if !allow_fallback {
        return Err(io::Error::from(io::ErrorKind::Unsupported).into());
    } else {
        drop(input);
        emit(&mut output, b"Warning: Password input may be echoed.\n")?;
        emit(&mut output, prompt.as_bytes())?;
        let stdin = io::stdin().lock();
        let fd = stdin.as_fd().as_raw_fd();
        read_line(stdin, fd)
    };
    drop(signal);
    if SIGINT_RECEIVED.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, KEYBOARD_INTERRUPT).into());
    }
    let line = result?;
    emit(&mut output, b"\n")?;
    Ok(line)
}

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
fn echo_off(fd: i32) -> Result<Option<Restore>, PasswordError> {
    let Ok(saved) = tcgetattr(fd) else {
        return Ok(None);
    };
    let file_flags = crate::file_status_flags(fd)?;
    let mut hidden = saved;
    hidden.c_lflag &= !ECHO;
    let mut guard = Restore {
        fd,
        saved,
        file_flags,
        active: true,
    };
    if tcsetattr(fd, SETATTR_FLAGS, &hidden).is_err() {
        if let Err(error @ PasswordError::Io(_)) = guard.restore() {
            return Err(error);
        }
        return Ok(None);
    }
    crate::replace_file_status_flags(fd, file_flags | crate::O_NONBLOCK)?;
    Ok(Some(guard))
}

// CPython 3.13, Lib/getpass.py: def _raw_input(prompt="", stream=None, input=None)
fn emit(mut output: impl Write, data: &[u8]) -> io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    output.write_all(data)?;
    output.flush()
}

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
fn tcgetattr(fd: i32) -> io::Result<Termios> {
    #[cfg(test)]
    r6_restore::before_get()?;
    let mut termios = empty_termios();
    let status = unsafe { ffi::tcgetattr(fd, &mut termios) };
    if status == 0 {
        Ok(termios)
    } else {
        Err(io::Error::last_os_error())
    }
}

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
fn tcsetattr(fd: i32, flags: i32, termios: &Termios) -> io::Result<()> {
    #[cfg(test)]
    r6_restore::before_set()?;
    let status = unsafe { ffi::tcsetattr(fd, flags, termios) };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
fn empty_termios() -> Termios {
    #[cfg(target_os = "macos")]
    {
        Termios {
            c_iflag: 0,
            c_oflag: 0,
            c_cflag: 0,
            c_lflag: 0,
            c_cc: [0; 20],
            c_ispeed: 0,
            c_ospeed: 0,
        }
    }
    #[cfg(target_os = "linux")]
    {
        Termios {
            c_iflag: 0,
            c_oflag: 0,
            c_cflag: 0,
            c_lflag: 0,
            c_line: 0,
            c_cc: [0; 32],
            c_ispeed: 0,
            c_ospeed: 0,
        }
    }
}

#[cfg(test)]
mod r6_restore;

#[cfg(test)]
pub(crate) mod tests {
    use std::fs::File;
    use std::io::{Read, Seek, Write};
    use std::os::fd::{AsFd, AsRawFd, FromRawFd};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    #[cfg(target_os = "macos")]
    const VEOF: usize = 0;
    #[cfg(target_os = "linux")]
    const VEOF: usize = 4;
    const LIMIT: Duration = Duration::from_secs(2);

    pub(crate) mod oracle_io {
        use crate as agiw_posix_sys;
        include!("../../agiw-orchestrator-mcp/tests/oracle_io/python.rs");
    }

    mod ffi {
        #[cfg_attr(
            all(target_os = "linux", not(target_env = "musl")),
            link(name = "util")
        )]
        extern "C" {
            // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
            pub fn openpty(
                amaster: *mut i32,
                aslave: *mut i32,
                name: *mut std::ffi::c_char,
                termp: *const std::ffi::c_void,
                winp: *const std::ffi::c_void,
            ) -> i32;
        }
    }

    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn open_pty(master: *mut i32, slave: *mut i32) -> i32 {
        unsafe {
            ffi::openpty(
                master,
                slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        }
    }

    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn owned(fd: i32) -> File {
        unsafe { File::from_raw_fd(fd) }
    }

    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    pub(super) fn open_pty_pair() -> std::io::Result<(File, File)> {
        let mut master = -1;
        let mut slave = -1;
        if open_pty(&mut master, &mut slave) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((owned(master), owned(slave)))
    }

    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    pub(super) fn write_all(mut master: &File, data: &[u8]) -> std::io::Result<()> {
        let deadline = Instant::now() + LIMIT;
        let mut offset = 0;
        while offset < data.len() {
            if Instant::now() >= deadline {
                return Err(std::io::Error::from(std::io::ErrorKind::TimedOut));
            }
            match master.write(&data[offset..]) {
                Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::WriteZero)),
                Ok(count) => offset += count,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.kind() == std::io::ErrorKind::Interrupted =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn read_until(
        mut master: &File,
        needle: &[u8],
        worker: Option<&mpsc::Receiver<std::io::Result<String>>>,
        limit: Duration,
    ) -> std::io::Result<()> {
        let deadline = Instant::now() + limit;
        let mut seen = Vec::new();
        let mut buf = [0_u8; 64];
        while Instant::now() < deadline {
            match worker.map(mpsc::Receiver::try_recv) {
                Some(Ok(Err(error))) => return Err(error),
                Some(Ok(Ok(_))) => {
                    return Err(std::io::Error::other(
                        "hidden input finished before the prompt",
                    ));
                }
                None | Some(Err(mpsc::TryRecvError::Empty)) => {}
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    return Err(std::io::Error::other(
                        "hidden input stopped before the prompt",
                    ));
                }
            }
            match master.read(&mut buf) {
                Ok(0) => {
                    return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
                }
                Ok(count) => {
                    let count = count.min(buf.len());
                    seen.extend_from_slice(&buf[..count]);
                    if !needle.is_empty()
                        && seen.windows(needle.len()).any(|window| window == needle)
                    {
                        return Ok(());
                    }
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.kind() == std::io::ErrorKind::Interrupted =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        }
        Err(std::io::Error::from(std::io::ErrorKind::TimedOut))
    }

    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn read_for(mut master: &File, limit: Duration) -> Vec<u8> {
        let deadline = Instant::now() + limit;
        let mut seen = Vec::new();
        let mut buf = [0_u8; 64];
        while Instant::now() < deadline {
            match master.read(&mut buf) {
                Ok(0) => break,
                Ok(count) => {
                    let count = count.min(buf.len());
                    seen.extend_from_slice(&buf[..count]);
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.kind() == std::io::ErrorKind::Interrupted =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        seen
    }

    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn assert_echo_restored(tty: &File, before: &super::Termios) {
        let after = super::tcgetattr(tty.as_raw_fd()).expect("tcgetattr");
        assert_eq!(after.c_lflag, before.c_lflag);
        assert_ne!(after.c_lflag & super::ECHO, 0);
    }

    pub(crate) struct ChildGuard(pub(crate) Child);

    impl ChildGuard {
        // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
        pub(crate) fn wait_bounded(&mut self) -> std::io::Result<ExitStatus> {
            let deadline = Instant::now() + LIMIT;
            while Instant::now() < deadline {
                if let Some(status) = self.0.try_wait()? {
                    return Ok(status);
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(std::io::ErrorKind::TimedOut.into())
        }
    }

    impl Drop for ChildGuard {
        // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
        fn drop(&mut self) {
            if !matches!(self.0.try_wait(), Ok(Some(_))) {
                let _ = self.0.kill();
                let _ = self.wait_bounded();
            }
        }
    }

    const CHILD_MODE: &str = "AGIW_GETPASS_SIGINT_CHILD";

    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn sigint_child(mode: &str) {
        let handler = match mode {
            "ignore" => crate::SIG_IGN,
            "default" => 0,
            "custom" => crate::record_interrupt as *const () as usize,
            _ => panic!("unexpected child mode"),
        };
        crate::try_sigint_action(Some(&crate::SigAction {
            handler,
            ..crate::SigAction::default()
        }))
        .expect("initial disposition");
        let result = if mode == "custom" {
            let tty = File::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
            super::read_hidden(&tty, "PIN: ")
        } else {
            super::read_from_stdio("PIN: ").map_err(std::io::Error::from)
        };
        assert_eq!(crate::try_sigint_action(None).unwrap().handler, handler);
        assert!(!crate::interrupted());
        if mode == "ignore" {
            assert_eq!(result.unwrap(), "sample");
        } else {
            let error = result.expect_err("SIGINT");
            assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
            assert!(super::is_keyboard_interrupt(&error));
            assert!(!super::is_keyboard_interrupt(
                &std::io::ErrorKind::Interrupted.into()
            ));
            std::process::exit(130);
        }
    }

    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn interrupt_prompt(command: &mut Command, mode: &str) -> i32 {
        const O_ACCMODE: i32 = 0x0003;
        #[cfg(target_os = "macos")]
        const O_APPEND: i32 = 0x0008;
        #[cfg(target_os = "linux")]
        const O_APPEND: i32 = 0o2000;
        const CHECKED_FLAGS: i32 = crate::O_NONBLOCK | O_APPEND | O_ACCMODE;

        let (master, slave) = open_pty_pair().expect("pty");
        crate::set_nonblocking(&master).unwrap();
        let fd = slave.as_raw_fd();
        let before = super::tcgetattr(fd).unwrap();
        assert_ne!(before.c_lflag & super::ECHO, 0);
        let flags = crate::file_status_flags(fd).unwrap();
        let temp = std::env::temp_dir();
        crate::start_new_session(command).unwrap();
        let mut child = ChildGuard(
            command
                .env_clear()
                .env("HOME", &temp)
                .env("TMPDIR", &temp)
                .env("XDG_CONFIG_HOME", &temp)
                .env("XDG_STATE_HOME", &temp)
                .env(CHILD_MODE, mode)
                .current_dir(&temp)
                .stdin(slave.try_clone().unwrap())
                .stderr(slave.try_clone().unwrap())
                .stdout(Stdio::null())
                .spawn()
                .expect("getpass child"),
        );
        read_until(&master, b"PIN: ", None, LIMIT).expect("child prompt");
        assert_eq!(super::tcgetattr(fd).unwrap().c_lflag & super::ECHO, 0);
        let pid = i32::try_from(child.0.id()).unwrap();
        assert!(pid > 0);
        crate::kill(pid, crate::SIGINT).expect("SIGINT child");
        if mode == "ignore" {
            write_all(&master, b"sample\n").expect("input after ignored SIGINT");
        }
        let status = child.wait_bounded().expect("child timeout");
        assert_echo_restored(&slave, &before);
        let restored = crate::file_status_flags(fd).unwrap();
        assert_eq!(restored & CHECKED_FLAGS, flags & CHECKED_FLAGS);
        status.code().expect("child died by signal")
    }

    #[test]
    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn sigint_restores_echo_and_disposition() {
        if let Ok(mode) = std::env::var(CHILD_MODE) {
            return sigint_child(&mode);
        }
        for (mode, expected) in [("default", 130), ("custom", 130), ("ignore", 0)] {
            let mut python = Command::new(oracle_io::python());
            python.args([
                "-I",
                "-B",
                "-c",
                include_str!("../tests/gap_getpass.pyfragment"),
            ]);
            let oracle = interrupt_prompt(&mut python, mode);
            assert_eq!(oracle, expected);
            let mut rust = Command::new(std::env::current_exe().unwrap());
            rust.args([
                "--exact",
                "gap_getpass::tests::sigint_restores_echo_and_disposition",
            ]);
            assert_eq!(interrupt_prompt(&mut rust, mode), oracle);
        }
    }

    #[test]
    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn hidden_line_has_no_newline_and_is_not_echoed() {
        let prompt = "Password: ";
        let (master, slave) = open_pty_pair().expect("pty");
        let before = super::tcgetattr(slave.as_raw_fd()).expect("tcgetattr");
        assert_ne!(before.c_lflag & super::ECHO, 0);
        let watched = slave.try_clone().expect("clone");
        crate::set_nonblocking(&master).expect("nonblock");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(super::read_hidden(&slave, prompt));
        });
        read_until(&master, prompt.as_bytes(), Some(&rx), LIMIT).expect("prompt");
        let typed = master.try_clone().expect("clone");
        thread::spawn(move || {
            write_all(&typed, b"secret\n").expect("type");
        });
        let echoed = read_for(&master, Duration::from_millis(500));
        assert!(!echoed.windows(6).any(|window| window == b"secret"));
        let text = rx.recv_timeout(LIMIT).expect("timed out").expect("hidden");
        assert_eq!(text, "secret");
        assert!(!text.contains('\n'));
        assert_echo_restored(&watched, &before);
    }

    #[test]
    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn eof_character_is_unexpected_and_restores_echo() {
        let prompt = "Password: ";
        let (master, slave) = open_pty_pair().expect("pty");
        let before = super::tcgetattr(slave.as_raw_fd()).expect("tcgetattr");
        let eof = before.c_cc[VEOF];
        let watched = slave.try_clone().expect("clone");
        crate::set_nonblocking(&master).expect("nonblock");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(super::read_hidden(&slave, prompt));
        });
        read_until(&master, prompt.as_bytes(), Some(&rx), LIMIT).expect("prompt");
        let typed = master.try_clone().expect("clone");
        thread::spawn(move || {
            write_all(&typed, &[eof]).expect("eof");
        });
        let error = rx.recv_timeout(LIMIT).expect("timed out").expect_err("eof");
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
        assert_echo_restored(&watched, &before);
    }

    #[test]
    // CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
    fn plain_file_errors_and_reads_nothing() {
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("agiw-gap-getpass-{pid}"));
        let _ = std::fs::remove_file(&path);
        let payload = b"do-not-read\n";
        std::fs::write(&path, payload).expect("seed");
        let mut file = File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("open");
        assert_eq!(file.stream_position().expect("pos"), 0);
        assert!(super::read_hidden(&file, "PIN: ").is_err());
        assert_eq!(file.stream_position().expect("pos"), 0);
        drop(file);
        assert_eq!(std::fs::read(&path).expect("reread"), payload);
        let _ = std::fs::remove_file(&path);
    }
}
