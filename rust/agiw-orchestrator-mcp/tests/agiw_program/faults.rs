use super::*;

// agiw/cli.py: def main(argv=None)
fn oracle(name: &str) -> String {
    let home = crate::urandom::mkdtemp("cli-fault-").unwrap();
    let output = std::process::Command::new("python3")
        .args(["-IB", "-c", include_str!("faults.pyfragment")])
        .arg(crate::checkout::fixture::root())
        .arg(name)
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .current_dir(&home)
        .output()
        .unwrap();
    std::fs::remove_dir_all(home).unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
// agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
fn udp_creation_error_precedes_bind() {
    let tcp: TcpProbe = Box::new(|| panic!("unexpected TCP"));
    let result = socket_with(false, &tcp, || Err(io::Error::from_raw_os_error(24)));
    assert_eq!(
        result.err().and_then(|e| e.raw_os_error()),
        oracle("udp").trim().parse().ok()
    );
}

#[test]
// CPython 3.13, Lib/getpass.py: def fallback_getpass(prompt="Password: ", stream=None)
fn fallback_preserves_stdin_bytes_and_warning() {
    let mut actual = Vec::new();
    for data in [b"000000\n".as_slice(), b" \xff\t\n", b"a\xfe\xc3\xa9\n"] {
        let mut err = Vec::new();
        let result = fallback("demo: ", data, &mut err, || Ok(true));
        actual.push(Value::Array(vec![
            result.map_or(Value::Null, |s| Value::string(s.strip())),
            Value::string(String::from_utf8(err).unwrap()),
        ]));
    }
    let expected: Vec<_> = oracle("prompt")
        .lines()
        .map(|line| crate::json::loads_with_message(line).unwrap())
        .collect();
    assert_eq!(actual, expected);
}
