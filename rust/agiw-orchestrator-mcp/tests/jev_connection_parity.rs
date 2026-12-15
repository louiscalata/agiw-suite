mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::jev_connection::{
    default_helper, parse_key_status, parse_probe_result, CredentialState, JevConnection,
};
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use fuzz_support::{soup, XorShift64Star};
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import json, os, pathlib, subprocess, sys, types
sys.path.insert(0, sys.argv[1])
import jev_connection
for line in sys.stdin:
    case=json.loads(line)
    if case['kind']=='bundle_path':
        os.uname=lambda: types.SimpleNamespace(sysname='Darwin')
        jev_connection.__file__=bytes.fromhex(case['path_hex']).decode()
        answer=jev_connection._default_helper()
        answer=str(answer) if answer is not None else None
        print(json.dumps({'ok':answer},sort_keys=True,separators=(',',':')))
        continue
    if case['kind']=='nonutf_helper':
        path=os.fsdecode(bytes.fromhex(case['path_hex']))
        answer=jev_connection.JevConnection(path).status()
        print(json.dumps({'ok':answer},sort_keys=True,separators=(',',':')))
        continue
    obj=jev_connection.JevConnection('/unused')
    raw=bytes.fromhex(case['hex'])
    result=subprocess.CompletedProcess([], case['code'], raw, b'')
    obj._helper_command=lambda *args, **kwargs: result
    if case['kind']=='credential':
        value=obj._key_status()
        answer={'state': value.state.name, 'revision': value.revision}
    else:
        # Mirrors the receipt decision inside _run_probe after a successful helper call.
        try: receipt=json.loads(raw.decode('utf-8'))
        except (UnicodeError, ValueError): receipt=None
        state=receipt.get('state') if isinstance(receipt,dict) and set(receipt)=={'state'} else None
        answer=state if state in jev_connection._CHECK_STATES else 'error'
    print(json.dumps({'ok':answer},sort_keys=True,separators=(',',':')))
"#;

// jev_connection.py: def _key_status(self) -> Credential; def _run_probe(self, revision: str) -> None; def _default_helper() -> Path | None
fn rust_result(case: &Value) -> Value {
    let kind = match case.get("kind") {
        Some(Value::String(s)) => s.as_str(),
        _ => panic!("kind"),
    };
    if kind == "bundle_path" {
        let path = match case.get("path") {
            Some(Value::String(path)) => path,
            _ => panic!("path"),
        };
        let answer = default_helper(std::path::Path::new(path), "Darwin")
            .map_or(Value::Null, |p| {
                Value::string(p.to_str().expect("UTF-8 bundle path"))
            });
        return Value::object(vec![("ok", answer)]);
    }
    if kind == "nonutf_helper" {
        let hex = match case.get("path_hex") {
            Some(Value::String(path)) => path,
            _ => panic!("path hex"),
        };
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("path byte"))
            .collect::<Vec<_>>();
        let path = PathBuf::from(OsString::from_vec(bytes));
        return Value::object(vec![("ok", JevConnection::init(Some(path)).status())]);
    }
    let code = match case.get("code") {
        Some(Value::Integer(s)) => s.parse::<i32>().expect("code"),
        _ => panic!("code"),
    };
    let hex = match case.get("hex") {
        Some(Value::String(s)) => s,
        _ => panic!("hex"),
    };
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex byte"))
        .collect::<Vec<_>>();
    let answer = if kind == "credential" {
        let value = parse_key_status(Some(code), &bytes);
        let state = match value.state {
            CredentialState::Unavailable => "UNAVAILABLE",
            CredentialState::Unconfigured => "UNCONFIGURED",
            CredentialState::Configured => "CONFIGURED",
        };
        Value::object(vec![
            ("state", Value::string(state)),
            (
                "revision",
                value
                    .revision
                    .map_or(Value::Null, |revision| Value::string(&revision)),
            ),
        ])
    } else {
        Value::string(parse_probe_result(Some(code), &bytes))
    };
    Value::object(vec![("ok", answer)])
}

#[test]
// jev_connection.py: def _key_status(self) -> Credential; def _run_probe(self, revision: str) -> None; def _default_helper() -> Path | None
fn helper_receipts_match_python() {
    python_version::require_python();
    let mut rng = XorShift64Star::new(
        std::env::var("AGIW_FUZZ_SEED").map_or(0x4A45_565F_434F_4E4E, |s| s.parse().expect("seed")),
    );
    let rounds = std::env::var("AGIW_FUZZ_CASES").map_or(600, |s| s.parse().expect("cases"));
    let mut cases = Vec::new();
    let mut samples = vec![
        "{}",
        "{\"configured\":false,\"available\":false,\"revision\":null}",
        "{\"configured\":false,\"available\":true,\"revision\":null}",
        "{\"configured\":true,\"available\":true,\"revision\":\"r1\"}",
        "{\"configured\":true,\"available\":false,\"revision\":\"r1\"}",
        "{\"state\":\"connected\"}",
        "{\"state\":\"error\"}",
        "{\"state\":\"connected\",\"extra\":1}",
        "not json",
        "[]",
    ];
    for _ in 0..rounds {
        samples.push(Box::leak(soup(&mut rng, 8).into_boxed_str()));
    }
    let fixture =
        std::env::temp_dir().join(format!("jev-connection-parity-{}", std::process::id()));
    let contents = fixture.join("Contents");
    let resources = contents.join("Resources");
    let macos = contents.join("MacOS");
    let redirect = fixture.join("redirect");
    std::fs::create_dir_all(&resources).expect("create Resources fixture");
    std::fs::create_dir_all(&macos).expect("create MacOS fixture");
    std::fs::create_dir_all(&redirect).expect("create redirect fixture");
    std::fs::write(resources.join("jev_connection.py"), b"# fixture")
        .expect("write module fixture");
    std::fs::write(macos.join("JevKeychain"), b"helper").expect("write helper fixture");
    std::os::unix::fs::symlink(
        resources.join("jev_connection.py"),
        redirect.join("alias.py"),
    )
    .expect("symlink module fixture");
    let symlink_path = redirect.join("../redirect/alias.py");
    let path_hex = symlink_path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    cases.push(Value::object(vec![
        ("kind", Value::string("bundle_path")),
        (
            "path",
            Value::String(symlink_path.to_string_lossy().into_owned()),
        ),
        ("path_hex", Value::String(path_hex)),
    ]));
    let invalid_name = OsString::from_vec(vec![b'h', b'e', b'l', b'p', b'e', b'r', 0xff]);
    let invalid_path = fixture.join(invalid_name);
    let invalid_hex = invalid_path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    cases.push(Value::object(vec![
        ("kind", Value::string("nonutf_helper")),
        ("path_hex", Value::String(invalid_hex)),
    ]));
    for (i, text) in samples.iter().enumerate() {
        for kind in ["credential", "receipt"] {
            let raw = text.as_bytes();
            let hex = raw.iter().map(|b| format!("{b:02x}")).collect::<String>();
            cases.push(Value::object(vec![
                ("kind", Value::string(kind)),
                ("code", Value::integer(if i % 7 == 0 { 1 } else { 0 })),
                ("hex", Value::String(hex)),
            ]));
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root");
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", ORACLE])
        .arg(root.to_str().expect("UTF-8 path"))
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    let input = cases
        .iter()
        .map(|case| format!("{}\n", json::dumps(case, json::DUMPS_COMPACT)))
        .collect::<String>();
    let write_result = child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes());
    let output = child.wait_with_output().expect("oracle output");
    assert!(
        output.status.success(),
        "oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = String::from_utf8(output.stdout)
        .expect("oracle UTF-8")
        .lines()
        .map(|line| match json::loads(line, json::LOADS) {
            Parsed::Value(value) => value,
            other => panic!("oracle JSON {other:?}"),
        })
        .collect::<Vec<_>>();
    write_result.expect("oracle input");
    assert_eq!(expected.len(), cases.len());
    for (case, python) in cases.iter().zip(expected.iter()) {
        let rust = rust_result(case);
        assert_eq!(
            json::dumps(&rust, json::DUMPS_COMPACT_SORTED),
            json::dumps(python, json::DUMPS_COMPACT_SORTED),
            "case {}",
            json::dumps(case, json::DUMPS_COMPACT)
        );
    }
    std::fs::remove_dir_all(&fixture).expect("remove parity fixture");
}
