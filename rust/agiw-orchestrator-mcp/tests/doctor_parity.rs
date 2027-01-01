pub mod cli_support;

use agiw_orchestrator_mcp::doctor::{self, BindOption, Options, Row};
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::python_str::fsdecode;
use cli_support::{fuzz, Oracle};
use std::fs::{self, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;

// agiw/doctor.py: def check_state_dir(state_dir, home=None)
fn fixtures(home: &Path) {
    let private = home.join("private");
    let shared = home.join("shared");
    let trusted = private.join("trusted");
    fs::create_dir_all(&trusted).expect("trusted");
    fs::create_dir(&shared).expect("shared");
    fs::write(shared.join("trusted"), []).expect("not a directory");
    fs::set_permissions(&private, Permissions::from_mode(0o700)).expect("private mode");
    fs::set_permissions(&shared, Permissions::from_mode(0o750)).expect("shared mode");
    fs::write(home.join("file"), []).expect("regular file");
    symlink(&private, home.join("linked")).expect("symlink");
    for (name, mode) in [
        ("00000000-0000-4000-8000-000000000000.json", 0o600),
        ("00000000-0000-4000-b000-000000000000.json", 0o644),
        ("00000000-0000-5000-b000-000000000000.json", 0o600),
        ("invalid.JSON", 0o600),
        ("notes", 0o777),
    ] {
        let path = trusted.join(name);
        fs::write(&path, []).expect("empty fixture");
        fs::set_permissions(path, Permissions::from_mode(mode)).expect("fixture mode");
    }
    symlink(home.join("file"), trusted.join("link.json")).expect("file symlink");
}

// agiw/doctor.py: def run(state_dir, tcp, udp, *, kind, probe, service_installed, write, home, version)
fn rows(rows: Vec<Row>) -> Value {
    Value::Array(
        rows.into_iter()
            .map(|(level, message)| {
                Value::Array(vec![Value::string(level), Value::string(message)])
            })
            .collect(),
    )
}

#[test]
// agiw/doctor.py: def run(state_dir, tcp, udp, *, kind, probe, service_installed, write, home, version)
fn diagnostics() {
    let mut oracle = Oracle::new(include_str!("doctor.pyfragment"));
    fixtures(&oracle.home);
    let (mut rng, count) = fuzz(1702, 128);
    let folders = [
        "missing",
        "file",
        "file/nested",
        "linked",
        "private",
        "shared",
    ];
    let states = ["free", "in use", "unknown", "other"];
    let os_types = ["darwin", "win32", "linux"];
    let n = count + folders.len() * os_types.len();
    for i in 0..=n {
        let folder = oracle.home.join(if i < folders.len() * os_types.len() {
            folders[i / os_types.len()]
        } else {
            *rng.choice(&folders)
        });
        let folder = if i == n {
            oracle
                .home
                .join(std::ffi::OsStr::from_bytes(b"folder-\xff"))
        } else {
            folder
        };
        let os = *rng.choice(&os_types);
        let os = if i < folders.len() * os_types.len() {
            os_types[i % os_types.len()]
        } else {
            os
        };
        let windows = os == "win32";
        let kind = *rng.choice(&["mac", "windows"]);
        let version = *rng.choice(&[
            &[3, 13, 18][..],
            &[3, 9],
            &[3, 8, 1],
            &[4],
            &[],
            &[3, 12, 0, 3],
        ]);
        let installed = *rng.choice(&[None, Some(true), Some(false)]);
        let (tcp, udp) = (rng.below(65000) as i64, rng.below(65000) as i64);
        let tcp_state = *rng.choice(&states);
        let udp_state = *rng.choice(&states);
        let proto = *rng.choice(&["tcp", "udp"]);
        let acl_error = rng.below(2) == 0;
        let fault = *rng.choice(&[0, -1, 10048, 10013, 13]);
        let probe = |p: i64, s: &str| {
            if (p, s) == (tcp, "tcp") {
                tcp_state.to_owned()
            } else {
                assert_eq!((p, s), (udp, "udp"));
                udp_state.to_owned()
            }
        };
        let acl = |_: &Path, _: bool| {
            if acl_error {
                Err("PermissionError")
            } else {
                Ok(())
            }
        };
        let request = Value::Array(vec![
            Value::string(fsdecode(folder.as_os_str())),
            Value::string(kind),
            Value::string(os),
            Value::Array(
                version
                    .iter()
                    .map(|v| Value::integer(i128::from(*v)))
                    .collect(),
            ),
            Value::integer(tcp.into()),
            Value::integer(udp.into()),
            installed.map_or(Value::Null, Value::Bool),
            Value::Bool(acl_error),
            Value::Array(vec![Value::string(tcp_state), Value::string(udp_state)]),
            Value::string(proto),
            Value::integer(fault.into()),
        ]);
        let expected = oracle.ask(&request);
        let options = Options {
            kind,
            home: oracle.home.to_str(),
            service_installed: installed,
            version,
            os,
        };
        let mut flags = None;
        let result = doctor::probe_port(
            0,
            proto,
            "127.0.0.1",
            windows,
            |address, port, tcp, option| {
                assert_eq!((address, port), ("127.0.0.1", 0));
                flags = Some((tcp, option));
                match fault {
                    0 => Ok(()),
                    -1 => Err(std::io::ErrorKind::AddrInUse.into()),
                    n => Err(std::io::Error::from_raw_os_error(n)),
                }
            },
        );
        let (stream, option) = flags.expect("bind call");
        let opt = match option {
            BindOption::Exclusive => "exclusive",
            BindOption::Reuse => "reuse",
            BindOption::Default => "default",
        };
        let files = doctor::secret_files(&folder).unwrap();
        let (code, lines) = doctor::run(&folder, tcp, udp, options, probe, acl).unwrap();
        let actual = Value::Array(vec![
            Value::string(result),
            Value::string(opt),
            Value::Bool(stream),
            rows(doctor::firewall_hints(kind, tcp, udp)),
            Value::Array(
                files
                    .into_iter()
                    .map(|p| Value::string(p.to_str().expect("path")))
                    .collect(),
            ),
            doctor::paired_count(&folder).map_or(Value::Null, |n| Value::integer(n as i128)),
            rows(doctor::check_state_dir(&folder, options, acl).unwrap()),
            rows(doctor::check_ports(tcp, udp, probe)),
            Value::integer(code.into()),
            Value::Array(lines.into_iter().map(Value::string).collect()),
        ]);
        assert_eq!(actual, expected, "case {i}: {request:?}");
    }
    oracle.finish();
}
