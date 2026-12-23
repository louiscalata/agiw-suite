#[path = "peer_link/cli.rs"]
mod cli;
#[path = "peer_link/client.rs"]
mod client;
#[path = "peer_link/crypto.rs"]
mod crypto;
use suite_oracle::{fuzz_support, oracle_io as interpreter};
#[path = "peer_link/link.rs"]
mod link;
use suite_oracle::oracle_io::child as oracle_child;
use suite_oracle::python_version;
#[path = "peer_link/server.rs"]
mod server;
mod socket_resets;
#[path = "peer_link/status.rs"]
mod status;
#[path = "peer_link/storage.rs"]
mod storage;
pub mod suite_oracle;
#[path = "peer_link/windows.rs"]
mod windows;

use agiw_orchestrator_mcp::{
    json::{self, Parsed, Value},
    urandom,
};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    time::Duration,
};

struct Temp(PathBuf);
impl Temp {
    // peer_link.py: def default_state_dir()
    fn new() -> Self {
        Self(urandom::mkdtemp("peer-link-").expect("mkdtemp"))
    }
}
impl Drop for Temp {
    // peer_link.py: def default_state_dir()
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// peer_link.py: def strict_json(raw)
fn parse(s: &str) -> Value {
    let Parsed::Value(v) = json::loads(s, json::LOADS) else {
        panic!("invalid oracle response")
    };
    v
}

// peer_link.py: def main(argv=None)
fn oracle(script: &str, cases: &[Value], home: &Path) -> Vec<Value> {
    python_version::require_python();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("root");
    let mut oracle = oracle_child::Process::spawn(
        Command::new(interpreter::python())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("COLUMNS", "80")
            .current_dir(home)
            .args(["-I", "-B", "-c", script])
            .arg(root)
            .arg(home),
    );
    let mut input = oracle.child.0.stdin.take().expect("stdin");
    let stdout = oracle.child.0.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        drop(tx.send(std::io::read_to_string(stdout)));
    });
    for case in cases {
        if let Err(error) = writeln!(input, "{}", json::dumps(case, json::DUMPS_COMPACT)) {
            drop(input);
            oracle.fail(format_args!("write request: {error:?}"));
        }
    }
    drop(input);
    let lines = rx
        .recv_timeout(Duration::from_secs(120))
        .unwrap_or_else(|error| oracle.fail(format_args!("bounded oracle: {error}")))
        .unwrap_or_else(|error| oracle.fail(format_args!("read reply: {error:?}")));
    oracle.check();
    let results: Vec<_> = lines.lines().map(parse).collect();
    assert_eq!(results.len(), cases.len());
    results
}

use agiw_orchestrator_mcp::peer_link as peer;
use fuzz_support::{soup, XorShift64Star};
use Value::{Array, Bool, Float, Null};

// peer_link.py: def main(argv=None)
fn fuzz() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x117e_4532, |s| s.parse().expect("seed"));
    let cases = std::env::var("AGIW_FUZZ_CASES").map_or(256, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), cases)
}

// peer_link.py: def strict_json(raw)
fn outcome(result: Result<Value, peer::Error>) -> Value {
    match result {
        Ok(v) => Array(vec![Value::string("ok"), v]),
        Err(e) => Array(vec![Value::string(e.code), Value::string(&e.message)]),
    }
}

#[test]
// peer_link.py: def read_hello(data)
fn wire_and_discovery() {
    let (mut rng, count) = fuzz();
    let mut cases = vec![];
    let mut expected = vec![];
    let mut add = |op: &str, args: Vec<Value>, result: Result<Value, peer::Error>| {
        cases.push(Array([vec![Value::string(op)], args].concat()));
        expected.push(outcome(result))
    };
    for (label, value) in [
        ("nan", f64::NAN),
        ("inf", f64::INFINITY),
        ("-inf", f64::NEG_INFINITY),
    ] {
        let doc = Value::object(vec![("peers", Array(vec![Float(value)]))]);
        for (op, result) in [
            ("nested", peer::try_canonical(&doc)),
            ("beacon", peer::make_hello("", "mac", "", 0, value)),
        ] {
            add(
                op,
                vec![Value::string(label)],
                result.map(|bytes| Value::string(String::from_utf8(bytes).unwrap())),
            );
        }
    }
    let node = "00000000-0000-4000-8000-000000000001";
    let Value::String(name) = &mut parse(&format!(r#""{}\ud800x""#, "a".repeat(63))) else {
        unreachable!()
    };
    let name = std::mem::take(name);
    let hello = peer::make_hello(node, "mac", &name, 46000, 0.).expect("hello");
    let encoded = std::str::from_utf8(&hello).unwrap();
    add(
        "make_hello",
        vec![
            Value::string(node),
            Value::string("mac"),
            Value::string(name),
            Value::integer(46000),
            Float(0.),
        ],
        Ok(Value::string(encoded)),
    );
    add(
        "read_hello",
        vec![Value::string(encoded)],
        Ok(peer::read_hello(&hello).unwrap_or(Null)),
    );
    for raw in [
        "",
        "[",
        r#"{"name":"a","name":"b"}"#,
        r#"{"a":[{"x":1,"\u0078":2}]}"#,
        r#"{"\ud800":"\udfff","\ufffd":2}"#,
        r#"{"\ud801":true,"\uD801":false}"#,
        "NaN",
        "[Infinity]",
        "-Infinity",
        "true",
        "null",
        "\u{feff}0",
        "[] 3",
        "[1,]",
    ] {
        add(
            "strict_json",
            vec![Value::string(raw)],
            peer::strict_json_text(raw),
        );
        add(
            "read_hello",
            vec![Value::string(raw)],
            Ok(peer::read_hello(raw.as_bytes()).unwrap_or(Null)),
        );
    }
    for raw in [
        &b"\xff"[..],
        b"\xef\xbb\xbf\xff",
        b"\xff\xfe\0",
        b"\xfe\xff\0",
        b"\xff\xfe\0\0\x11",
        b"\0\0\xfe\xff\0\x11\0\0",
        b"\0\0\xfe\xff\x01\x02",
        b"\0\x31\0\x30\0",
        b"\x31\0\x30\0",
        b"\xef\xbb\xbf{}",
        b"\"\xed\xa0\x80\"",
        b"\xff\xfe\"\0\0\xd8\"\0",
        b"\0\0\xfe\xff\0\0\0\"\0\0\xdc\xff\0\0\0\"",
        b"{\"\\ud800\":1,\"\xed\xa0\x80\":2}",
        b"{\"\\ufffd\":1,\"\xed\xa0\x80\":2}",
        b"\"\xed\xa0\x80\",",
        b"[\"\xed\xb0\x80\",-Infinity]",
        b"\"\xed\xa0\x80\xff\"",
        b"\xef\xbb\xbf\"\xed\xb0\x80\xf0\x90",
        b"\xef\xbb\xbf\xef\xbb\xbf{}",
        b"\0\0\xfe\xff\0\x11\0\0\x01",
        b"[\"\xed\xa0\x80\",\n\"\xed\xbf\xbf\" 0]",
    ] {
        add(
            "bytes",
            vec![Value::string(peer::crypto::hex(raw))],
            peer::strict_json(raw),
        );
    }
    for addr in [
        "0.0.0.0",
        "127.0.0.1",
        "::1",
        "::",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:0.0.0.0",
        "fe80::1%scope",
        "2001:20::",
        "2001:1::1",
        "2001:1::2",
        "2001:4:112::1",
        "100::9",
        "64:ff9b:1::1",
        "192.0.0.9",
        "192.0.0.11",
        "100.64.0.1",
        "239.0.0.1",
        "240.0.0.1",
        "10.0.0.1",
        "3fff::1",
        "bad",
    ] {
        for allow in [false, true] {
            add(
                "lan_source",
                vec![Value::string(addr), Bool(allow)],
                Ok(Bool(peer::lan_source(addr, allow))),
            )
        }
    }
    for _ in 0..count {
        let ip = std::net::Ipv4Addr::from(rng.next_u64() as u32);
        let addr = if rng.below(2) == 0 {
            ip.to_string()
        } else {
            std::net::Ipv6Addr::from(
                (u128::from(rng.next_u64()) << 64) | u128::from(rng.next_u64()),
            )
            .to_string()
        };
        let allow = rng.below(2) == 0;
        add(
            "lan_source",
            vec![Value::string(&addr), Bool(allow)],
            Ok(Bool(peer::lan_source(&addr, allow))),
        );
        let addresses = [ip, ip, std::net::Ipv4Addr::LOCALHOST];
        add(
            "directed_broadcasts",
            addresses
                .iter()
                .map(|a| Value::string(a.to_string()))
                .collect(),
            Ok(Array(
                peer::directed_broadcasts(addresses)
                    .into_iter()
                    .map(Value::string)
                    .collect(),
            )),
        );
        let raw = soup(&mut rng, 12);
        let name = if rng.below(2) == 0 { "sample" } else { &raw };
        let port = *rng.choice(&[1023i64, 1024, 65535, 65536, 40000, 55555]);
        let now = (rng.next_u64() as i32) as f64 / 128.0;
        let host = *rng.choice(&["mac", "linux", "windows", "mac", "bad"]);
        let hello = peer::make_hello(node, host, name, port, now).expect("hello");
        let encoded = std::str::from_utf8(&hello).expect("hello");
        add(
            "make_hello",
            vec![
                Value::string(node),
                Value::string(host),
                Value::string(name),
                Value::integer(port.into()),
                Float(now),
            ],
            Ok(Value::string(encoded)),
        );
        add(
            "read_hello",
            vec![Value::string(encoded)],
            Ok(peer::read_hello(&hello).unwrap_or(Null)),
        );
        let obj = Value::object(vec![("z", Value::string(&raw)), ("a", Float(now))]);
        add(
            "canonical",
            vec![obj.clone()],
            Ok(Value::string(
                String::from_utf8(peer::try_canonical(&obj).expect("fixture")).expect("ASCII"),
            )),
        );
        add(
            "strict_json",
            vec![Value::string(&raw)],
            peer::strict_json_text(&raw),
        );
        let cache = peer::NonceCache::new(5.0, 3);
        let mut args = vec![];
        let mut results = vec![];
        for i in 0..12 {
            let nonce = rng.below(5).to_string();
            args.push(Array(vec![Value::string(&nonce), Float(i as f64)]));
            results.push(Bool(cache.fresh(&nonce, i as f64)));
        }
        add(
            "fresh",
            vec![Float(5.0), Value::integer(3), Array(args)],
            Ok(Array(results)),
        );
    }
    for _ in 0..count {
        let code = 0xd800 + rng.below(0x800) as u16;
        let [lo, hi] = code.to_le_bytes();
        let raw = [0xff, 0xfe, b'"', 0, lo, hi, b'"', 0];
        add(
            "bytes",
            vec![Value::string(peer::crypto::hex(&raw))],
            peer::strict_json(&raw),
        );
    }
    let temp = Temp::new();
    for (i, (actual, want)) in expected
        .into_iter()
        .zip(oracle(
            include_str!("peer_link.pyfragment"),
            &cases,
            &temp.0,
        ))
        .enumerate()
    {
        assert_eq!(
            json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
            json::dumps(&want, json::DUMPS_COMPACT_SORTED),
            "case {i} {:?}",
            cases[i]
        );
    }
}
