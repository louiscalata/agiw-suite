use crate::json::PyStr;
use crate::posix_path::PathResult;
use crate::python_casefold::casefold;
use crate::redact::{redact_text, show_path};
use std::fmt::Display;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub type Row = (&'static str, PyStr);

#[derive(Clone, Copy)]
pub struct Options<'a> {
    pub kind: &'a str,
    pub home: Option<&'a str>,
    pub service_installed: Option<bool>,
    pub version: &'a [i64],
    pub os: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindOption {
    Exclusive,
    Reuse,
    Default,
}

// agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
pub fn probe_port(
    port: i64,
    proto: &str,
    address: &str,
    windows: bool,
    bind: impl FnOnce(&str, i64, bool, BindOption) -> std::io::Result<()>,
) -> &'static str {
    let tcp = proto == "tcp";
    let option = if windows {
        BindOption::Exclusive
    } else if tcp {
        BindOption::Reuse
    } else {
        BindOption::Default
    };
    match bind(address, port, tcp, option) {
        Ok(()) => "free",
        Err(err)
            if err.kind() == std::io::ErrorKind::AddrInUse
                || matches!(err.raw_os_error(), Some(10048 | 10013)) =>
        {
            "in use"
        }
        Err(_) => "unknown",
    }
}

// agiw/doctor.py: def firewall_hints(kind, tcp, udp)
pub fn firewall_hints(kind: &str, tcp: impl Display, udp: impl Display) -> Vec<Row> {
    let text = if kind == "mac" {
        format!("firewall (macOS): if the firewall is on, allow incoming connections for the Python that \
runs agiw (System Settings > Network > Firewall > Options). Paired machines reach this \
one on tcp/{tcp}; discovery uses udp/{udp}.")
    } else {
        format!("firewall (Windows): add inbound rules yourself in an administrator PowerShell, Private \
profile only: New-NetFirewallRule -DisplayName 'AGIW peer link TCP' -Direction Inbound \
-Protocol TCP -LocalPort {tcp} -Profile Private -Action Allow; \
New-NetFirewallRule -DisplayName 'AGIW peer link UDP' -Direction Inbound \
-Protocol UDP -LocalPort {udp} -Profile Private -Action Allow. \
agiw changes no firewall settings.")
    };
    vec![("info", text.into())]
}

// agiw/doctor.py: def _secret_files(state_dir)
fn trusted_entries(state_dir: &Path) -> std::io::Result<Vec<fs::DirEntry>> {
    fs::read_dir(state_dir.join("trusted")).and_then(Iterator::collect)
}

// agiw/doctor.py: def _secret_files(state_dir)
pub fn secret_files(state_dir: &Path) -> PathResult<Vec<PathBuf>> {
    let mut names = vec![
        state_dir.join("control-token"),
        state_dir.join("identity.json"),
    ];
    names.extend(
        trusted_entries(state_dir)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| casefold(&e.file_name().to_string_lossy()).ends_with(".json"))
            .map(|e| e.path()),
    );
    let mut files = Vec::new();
    for path in names {
        let check = |result: std::io::Result<bool>| {
            const EBADF: i32 = 9;
            const ELOOP: i32 = if cfg!(target_os = "linux") { 40 } else { 62 };
            match result {
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) || matches!(e.raw_os_error(), Some(ELOOP | EBADF)) =>
                {
                    Ok(false)
                }
                other => {
                    other.map_err(|e| crate::mem_guard_common::io_error_parts(&e, Some(&path)))
                }
            }
        };
        if check(path.metadata().map(|info| info.is_file()))?
            && !check(path.symlink_metadata().map(|info| info.is_symlink()))?
        {
            files.push(path);
        }
    }
    Ok(files)
}

// agiw/doctor.py: def paired_count(state_dir)
pub fn uuid_matches(text: &str) -> bool {
    let s = text.strip_suffix('\n').unwrap_or(text);
    s.len() == 36
        && s.bytes().enumerate().all(|(i, ch)| match i {
            8 | 13 | 18 | 23 => ch == b'-',
            14 => ch == b'4',
            19 => matches!(ch, b'8' | b'9' | b'a' | b'b'),
            _ => ch.is_ascii_digit() || matches!(ch, b'a'..=b'f'),
        })
}

// agiw/doctor.py: def paired_count(state_dir)
pub fn paired_count(state_dir: &Path) -> Option<usize> {
    let entries = trusted_entries(state_dir).ok()?;
    let count = entries
        .into_iter()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .strip_suffix(".json")
                .is_some_and(uuid_matches)
        })
        .count();
    Some(count)
}

// agiw/doctor.py: def check_state_dir(state_dir, home=None)
pub fn check_state_dir(
    state_dir: &Path,
    options: Options<'_>,
    mut acl: impl FnMut(&Path, bool) -> Result<(), &'static str>,
) -> PathResult<Vec<Row>> {
    let shown = PyStr::from("state folder ") + &show_path(state_dir, options.home)?;
    let state = |tail: &str| shown.clone() + tail;
    let info = match state_dir.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(vec![(
                "info",
                state(": not created yet (`agiw serve` creates it, private to you)"),
            )]);
        }
        Err(err) => {
            let class = match err.kind() {
                std::io::ErrorKind::PermissionDenied => "PermissionError",
                std::io::ErrorKind::NotADirectory => "NotADirectoryError",
                _ => "OSError",
            };
            return Ok(vec![(
                "fail",
                state(&format!(": cannot be read ({class})")),
            )]);
        }
        Ok(info) if !info.is_dir() => {
            return Ok(vec![(
                "fail",
                state(": not a plain folder (a link or a file); the peer link refuses it"),
            )]);
        }
        Ok(info) => info,
    };
    let uid = agiw_posix_sys::getuid();
    let windows = options.os == "win32";
    let mac = options.os == "darwin";
    let folder = if windows {
        match acl(state_dir, true) {
            Ok(()) => ("ok", state(": owned by you and closed to other accounts")),
            Err(class) => (
                "warn",
                state(&format!(
                    ": not private ({class}). The peer link tightens \
it at start and retires any secret others could read; pair again if asked."
                )),
            ),
        }
    } else if info.uid() != uid {
        (
            "fail",
            state(": belongs to another user; the peer link refuses it"),
        )
    } else if info.mode() & 0o077 != 0 {
        (
            "warn",
            state(&format!(
                ": open to other users (mode {:o}); \
the peer link resets it to 700 at start and retires exposed secrets",
                info.mode() & 0o7777
            )),
        )
    } else if let Some(class) = mac.then(|| acl(state_dir, true).err()).flatten() {
        (
            "warn",
            state(&format!(
                ": has an extended ACL ({class}); the peer link removes it at start"
            )),
        )
    } else {
        ("ok", state(": owned by you, mode 700"))
    };
    let mut rows = vec![folder];
    let mut loose = 0;
    for path in secret_files(state_dir)? {
        let info = || {
            path.symlink_metadata()
                .map_err(|e| crate::mem_guard_common::io_error_parts(&e, Some(&path)))
        };
        let exposed = if windows {
            acl(&path, false).is_err()
        } else {
            info()?.mode() & 0o077 != 0
                || info()?.uid() != uid
                || (mac && acl(&path, false).is_err())
        };
        loose += usize::from(exposed);
    }
    if loose != 0 {
        rows.push((
            "warn",
            format!(
                "{loose} key file(s) could have been read by others; the peer link replaces \
the control token and sets such pairings aside (pair those machines again)"
            )
            .into(),
        ));
    }
    rows.push(match paired_count(state_dir) {
        Some(count) => (
            "info",
            format!("{count} paired machine(s) on record").into(),
        ),
        None => (
            "warn",
            "paired machine count unknown (could not list the trust folder)".into(),
        ),
    });
    Ok(rows)
}

// agiw/doctor.py: def check_ports(tcp, udp, probe)
pub fn check_ports<P: Copy + Display>(
    tcp: P,
    udp: P,
    mut probe: impl FnMut(P, &str) -> String,
) -> Vec<Row> {
    let mut rows = vec![];
    for (port, proto) in [(tcp, "tcp"), (udp, "udp")] {
        let state = probe(port, proto);
        if proto == "tcp" {
            let status = match state.as_str() {
                "in use" => {
                    "peer link: port in use (probably the peer link; run `agiw status` to check)"
                }
                "free" => "peer link: not running",
                _ => "peer link: could not be checked; run `agiw status` to check",
            };
            rows.push(("info", status.into()));
        }
        rows.push(match state.as_str() {
            "free" => (
                "ok",
                format!("{proto}/{port}: free for the peer link").into(),
            ),
            "in use" => ("info", format!("{proto}/{port}: in use").into()),
            _ => (
                "info",
                format!("{proto}/{port}: could not be checked").into(),
            ),
        });
    }
    rows
}

// agiw/doctor.py: def run(state_dir, tcp, udp, *, kind, probe, service_installed, write, home, version)
pub fn run<P: Copy + Display>(
    state_dir: &Path,
    tcp: P,
    udp: P,
    options: Options<'_>,
    probe: impl FnMut(P, &str) -> String,
    acl: impl FnMut(&Path, bool) -> Result<(), &'static str>,
) -> PathResult<(i32, Vec<PyStr>)> {
    let version = options
        .version
        .iter()
        .take(3)
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(".");
    let mut rows: Vec<Row> = vec![
        (
            if options.version >= &[3, 9][..] {
                "ok"
            } else {
                "fail"
            },
            format!("Python {version} (3.9 or later needed)").into(),
        ),
        (
            "info",
            format!(
                "this machine: {} (agiw-peer/2, tcp/{tcp} status, udp/{udp} discovery)",
                options.kind
            )
            .into(),
        ),
    ];
    rows.extend(check_state_dir(state_dir, options, acl)?);
    rows.extend(check_ports(tcp, udp, probe));
    rows.extend(firewall_hints(options.kind, tcp, udp));
    if let Some(installed) = options.service_installed {
        let label = if installed {
            "installed"
        } else {
            "not installed (`agiw service install` starts agiw at login)"
        };
        rows.push(("info", format!("login service: {label}").into()));
    }
    let code = i32::from(rows.iter().any(|(level, _)| *level == "fail"));
    let output = rows
        .into_iter()
        .map(|(level, text)| {
            let label = match level {
                "ok" => "[ok]  ",
                "warn" => "[warn]",
                "fail" => "[FAIL]",
                "info" => "[info]",
                _ => unreachable!(),
            };
            redact_text(&(PyStr::from(label) + " " + &text), options.home)
        })
        .collect::<PathResult<_>>()?;
    Ok((code, output))
}
