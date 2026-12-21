pub mod suite_oracle;

use agiw_orchestrator_mcp::agiw_status::{self as status, Outcome};
use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::json::Value;
use std::cell::RefCell;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::time::Duration;
use suite_oracle::{corpus, soup, Oracle};
use Value::{Array, Bool, Float, Null, Object};

const ORACLE: &str = include_str!("agiw_status.pyfragment");
const NOW: f64 = 1000.5;

// agiw_status.py: def _summary(data, now)
fn answer(result: Outcome<Value>) -> Value {
    match result {
        Ok(value) => Array(vec![s("ok"), value]),
        Err(e) => Array(vec![s(e.code), s(&e.message)]),
    }
}

// agiw_status.py: def _summary(data, now)
fn compare(oracle: &mut Oracle, case: Vec<Value>, result: Outcome<Value>) {
    let request = Array(case);
    let expected = oracle.ask(&request);
    assert_eq!(
        Array(vec![answer(result), s(""), s(""), s("")]),
        expected,
        "{request:?}"
    );
}

// agiw_status.py: def _summary(data, now)
fn row(name: &str) -> Value {
    Value::object(vec![
        ("id", s(name)),
        ("platform", s(name)),
        ("host", s(name)),
        ("state", s("up")),
        ("trust", s("authenticated")),
        ("reasonCode", s("observed")),
        ("ageSeconds", Float(0.25)),
        ("modelsComplete", Bool(true)),
        ("loadedCount", num(2)),
        ("busyCount", num(1)),
        ("generationTokensPerSecond", Float(4.5)),
        ("promptTokensPerSecond", Float(1.0e-6)),
    ])
}

// agiw_status.py: def _summary(data, now)
fn document(rows: Vec<Value>) -> Value {
    Value::object(vec![
        ("schemaVersion", num(1)),
        ("sampledAt", Float(NOW)),
        ("machines", Array(rows)),
    ])
}

#[test]
// agiw_status.py: def _json(raw)
fn json() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, count) = corpus(128);
    let mut cases: Vec<_> = [
        "",
        "{}",
        "null",
        "1e400",
        r#"{"n":1e999,"n":0}"#,
        r#"{"\ud800":"\udfff"}"#,
        r#"{"\ud800":1e999,"\ud800":0}"#,
        r#"{"\ud800":1,"\ud800":2}"#,
        "\"\u{d7ff}\u{10f800}\"",
        r#"{"n":"1e999","n":0}"#,
        "NaN",
        "[-Infinity]",
        "{\"id\":1,\"id\":2}",
        "\u{feff}true",
        "[1,2,3]",
        "-0",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for _ in 0..count {
        let body = *rng.choice(&["true", "null", "0", "0.125", "1e400", "{}", "[]"]);
        let depth = rng.below(44);
        let raw = if rng.below(3) == 0 {
            soup(&mut rng, 8)
        } else {
            format!("{}{body}{}", "[".repeat(depth), "]".repeat(depth))
        };
        cases.push(raw);
    }
    for raw in cases {
        compare(
            &mut oracle,
            vec![s("json"), s(&raw)],
            status::parse_json(raw.as_bytes()),
        );
    }
}

#[test]
// agiw_status.py: def _summary(data, now)
fn summaries() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, count) = corpus(160);
    let mut registry = Value::object(vec![
        ("id", s("registry:demo")),
        ("host", s("registry:demo")),
        ("platform", s("remote")),
        ("observationSource", s("registry")),
        ("state", s("up")),
        ("trust", s("registry")),
        ("replaces", s("legacy-pc")),
    ]);
    let mut cases = vec![
        Null,
        Object(vec![]),
        document(vec![row("mac")]),
        document(vec![row("mac"), row("windows")]),
        document(vec![row("mac"), row("windows"), row("linux")]),
        document(vec![row("mac"), registry.clone()]),
        document(vec![row("mac"), registry.clone(), registry.clone()]),
    ];
    let mut reason = row("mac");
    reason.set(
        "reasonCode",
        s(agiw_orchestrator_mcp::json::PyStr::from_iter([0xd800])),
    );
    cases.push(document(vec![reason, row("windows")]));
    registry.set("id", s("registry:Bad"));
    cases.push(document(vec![row("mac"), registry]));
    let mut fleet = document(vec![row("mac"), row("windows")]);
    fleet.set(
        "fleetState",
        Value::object(vec![
            ("summary", s("Ready")),
            ("registry", Value::object(vec![("reason", s("invalid"))])),
        ]),
    );
    cases.push(fleet);
    cases.push(document(vec![row("mac"); 66]));
    for _ in 0..count {
        let mut mac = row("mac");
        let mut peer = row("windows");
        let target = if rng.below(2) == 0 {
            &mut mac
        } else {
            &mut peer
        };
        let field = *rng.choice(&[
            "id",
            "host",
            "platform",
            "trust",
            "ageSeconds",
            "modelsComplete",
            "generationTokensPerSecond",
            "busyCount",
            "state",
            "reasonCode",
            "observedAt",
            "handsOff",
        ]);
        let value = rng
            .choice(&[
                Null,
                num(0),
                num(2),
                Float(-1.0),
                Bool(false),
                Float(2.0),
                s("unverified"),
                s("macos"),
                s("unknown"),
                s("1970-01-01T00:16:40Z"),
                s("x"),
            ])
            .clone();
        target.set(field, value);
        let mut input = document(vec![mac, peer]);
        input.set(
            "sampledAt",
            Float(NOW - *rng.choice(&[-2.5, -1.0, 0.0, 1.5, 9.0, 33.0])),
        );
        cases.push(input);
    }
    for case in cases {
        compare(
            &mut oracle,
            vec![s("summary"), case.clone()],
            status::summarize(&case, NOW),
        );
    }
    for reason in [
        "timeout",
        "refused",
        "non_json",
        "unknown",
        "untrusted",
        "unavailable",
        "clock_skew",
    ] {
        compare(
            &mut oracle,
            vec![s("unknown"), s(reason)],
            Ok(status::unknown(reason, NOW)),
        );
    }
}

#[test]
// agiw_status.py: def _summary(data, now)
fn integer_ages() {
    let mut oracle = Oracle::new(ORACLE);
    let mut mac = row("mac");
    mac.set("ageSeconds", num(1));
    let mut pc = row("windows");
    pc.set("ageSeconds", num(0));
    for sampled_at in [NOW, NOW - 0.5, NOW - 1.0, NOW + 0.5] {
        let mut data = document(vec![mac.clone(), pc.clone()]);
        data.set("sampledAt", Float(sampled_at));
        compare(
            &mut oracle,
            vec![s("summary"), data.clone()],
            status::summarize(&data, NOW),
        );
    }
    mac.set("observedAt", s("1970-01-01T00:16:39.500000Z"));
    let data = document(vec![mac, pc]);
    compare(
        &mut oracle,
        vec![s("summary"), data.clone()],
        status::summarize(&data, NOW),
    );
}

#[test]
// agiw_status.py: def summary(endpoint_path=None, timeout=TIMEOUT, now=None)
fn default_endpoint_path() {
    let mut oracle = Oracle::new(ORACLE);
    for home in [
        None,
        Some(oracle.home.as_os_str().to_owned()),
        Some("".into()),
    ] {
        let input = home.as_ref().map_or(Null, |h| s(h.to_str().unwrap()));
        let data = document(vec![row("mac"), row("windows")]);
        let mut selected = Null;
        let result = status::summary_from(None, Some(NOW), home, |path| {
            selected = Value::string(agiw_orchestrator_mcp::sha256::hexdigest(
                path.as_os_str().as_encoded_bytes(),
            ));
            Ok(data.clone())
        });
        compare(
            &mut oracle,
            vec![s("default_endpoint"), input, data],
            result.map(|result| Array(vec![result, selected])),
        );
    }
}

#[test]
// agiw_status.py: def _endpoint_port(path)
fn endpoints() {
    let mut oracle = Oracle::new(ORACLE);
    let path = oracle.home.join("endpoint.json");
    let snapshot = document(vec![row("mac"), row("windows")]);
    let entries = [
        "{}",
        "null",
        "{\"port\":true}",
        "{\"port\":0}",
        "{\"port\":65536}",
        "{\"port\":44000,\"pid\":0}",
        "{\"port\":44000,\"host\":\"::1\"}",
        "{\"port\":44000,\"startedUnix\":-1}",
        "{\"port\":44000}",
        "{\"port\":44000,\"pid\":1,\"startedUnix\":0.0}",
    ];
    for index in 0..entries.len() + 6 {
        let item = match index {
            0 => oracle.home.join("missing"),
            1 => oracle.home.clone(),
            2 => {
                let link = oracle.home.join("symlink");
                symlink(&path, &link).unwrap();
                link
            }
            _ => {
                let raw = match index {
                    3 => vec![b' '; 4097],
                    4 => vec![0xff],
                    5 => entries[8].as_bytes().to_vec(),
                    i => entries[i - 6].as_bytes().to_vec(),
                };
                fs::write(&path, raw).unwrap();
                fs::set_permissions(
                    &path,
                    fs::Permissions::from_mode(if index == 5 { 0o620 } else { 0o600 }),
                )
                .unwrap();
                path.clone()
            }
        };
        let name = s(item.to_str().unwrap());
        compare(
            &mut oracle,
            vec![s("endpoint"), name.clone()],
            status::endpoint_port(&item).map(|n| num(usize::from(n))),
        );
        let result =
            status::summary_with(Some(&item), status::TIMEOUT, Some(NOW), |port, timeout| {
                assert_eq!((port, timeout), (44000, 2.0));
                Ok(snapshot.clone())
            });
        compare(&mut oracle, vec![s("read"), name, snapshot.clone()], result);
    }
}

#[test]
// agiw_status.py: def _snapshot(port, timeout)
fn invalid_deadlines() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, count) = corpus(32);
    let mut timeouts = vec![
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        f64::MAX,
        9_223_372_037.0,
        1e10,
        1e19,
        0.0,
        -1.0,
    ];
    for _ in 0..count {
        let magnitude = 10_f64.powi(11 + rng.below(296) as i32);
        timeouts.push(if rng.below(2) == 0 {
            magnitude
        } else {
            -magnitude
        });
    }
    let path = oracle.home.join("endpoint.json");
    fs::write(&path, r#"{"port":44000}"#).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    for timeout in timeouts {
        let fetch = |port, timeout| {
            status::snapshot_with::<Socket<'_>>(port, timeout, |_, _| {
                Err(io::ErrorKind::Other.into())
            })
        };
        compare(
            &mut oracle,
            vec![s("deadline"), s(timeout.to_string())],
            fetch(44000, timeout),
        );
        compare(
            &mut oracle,
            vec![s("summary_deadline"), s(timeout.to_string())],
            status::summary_with(Some(&path), timeout, Some(NOW), fetch),
        );
    }
}

struct Socket<'a> {
    bytes: &'a [u8],
    sent: &'a mut Vec<u8>,
}

impl Read for Socket<'_> {
    // agiw_status.py: def readinto(self, buffer)
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(3);
        self.bytes.read(&mut buf[..len])
    }
}
impl Write for Socket<'_> {
    // agiw_status.py: def _snapshot(port, timeout)
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.sent.write(buf)
    }
    // agiw_status.py: def _snapshot(port, timeout)
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl status::Socket for Socket<'_> {
    // agiw_status.py: def readinto(self, buffer)
    fn timeout(&self, duration: Duration) -> io::Result<()> {
        assert!(!duration.is_zero() && duration <= Duration::from_secs(2));
        Ok(())
    }
}

#[test]
// agiw_status.py: def _snapshot(port, timeout)
fn transport() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, count) = corpus(64);
    let mut cases: Vec<_> = [
        "timeout",
        "refused",
        "",
        "Bad status\r\n",
        "HTTP/1.1 302 Found\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Length: bad\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n\r\n42",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for _ in 0..count {
        let status = rng.choice(&[200, 200, 200, 401, 500]);
        let length = rng.below(9);
        let body = rng.choice(&["null", "true", "[]", "{}", "123", "NaN", "42"]);
        cases.push(format!(
            "HTTP/1.1 {status} Test\r\nContent-Length: {length}\r\n\r\n{body}"
        ));
    }
    for raw in cases {
        let mut sent = Vec::new();
        let result = status::snapshot_with(44000, 2.0, |port, _| {
            assert_eq!(port, 44000);
            match raw.as_str() {
                "refused" => Err(io::ErrorKind::ConnectionRefused.into()),
                "timeout" => Err(io::ErrorKind::TimedOut.into()),
                _ => Ok(Socket {
                    bytes: raw.as_bytes(),
                    sent: &mut sent,
                }),
            }
        });
        let expected = oracle.ask(&Array(vec![s("http"), s(&raw)]));
        assert_eq!(
            Array(vec![
                answer(result),
                s(""),
                s(""),
                Value::string(String::from_utf8(sent).unwrap())
            ]),
            expected,
            "{raw:?}"
        );
    }
}

#[test]
// agiw_status.py: def main(argv=None)
fn command() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, count) = corpus(64);
    let mut args = vec![
        vec![],
        vec!["--json"],
        vec!["-h"],
        vec!["--bad"],
        vec!["--endpoint"],
        vec!["--endpoint", "./relative/path"],
        vec!["--json=x"],
        vec!["--j"],
        vec!["--e=path", "--json"],
    ];
    for _ in 0..count {
        args.push(
            rng.choice(&[
                vec![],
                vec!["--json"],
                vec!["--endpoint=fixture"],
                vec!["--end", "test"],
            ])
            .clone(),
        );
    }
    let directed = args.len();
    args.push(vec![]);
    for (i, args) in args.into_iter().enumerate() {
        let mut mac = row("mac");
        mac.set(
            "generationTokensPerSecond",
            Float(*rng.choice(&[
                0.0, 1.0e-8, 0.0012, 1.234565, 99999.99, 1.0e8, 100000.0, 1.0e300, 1.2e-15,
            ])),
        );
        mac.set(
            "promptTokensPerSecond",
            Float(rng.below(1_000_000) as f64 / 32.0),
        );
        let mut data = document(vec![mac, row("windows")]);
        if i % 2 == 0 {
            data.set(
                "fleetState",
                Value::object(vec![("summary", s("Snapshot"))]),
            )
        }
        if i == directed {
            data.set(
                "fleetState",
                Value::object(vec![(
                    "summary",
                    s(agiw_orchestrator_mcp::json::PyStr::from_iter([0xd800])),
                )]),
            );
        }
        let argv = args.iter().map(|t| t.to_string()).collect::<Vec<_>>();
        let path = RefCell::new(None);
        let (code, out, err) = status::main_with(&argv, Some("80"), |endpoint| {
            path.replace(Some(endpoint.map_or(Null, |p| s(p.to_str().unwrap()))));
            Ok(data.clone())
        });
        let result = if let Some(name) = path.into_inner() {
            answer(Ok(Array(vec![num(usize::from(code)), name])))
        } else {
            Array(vec![s("SYSTEMEXIT"), s(code.to_string())])
        };
        let expected = oracle.ask(&Array(vec![
            s("main"),
            Array(args.iter().map(s).collect()),
            data,
        ]));
        assert_eq!(
            Array(vec![result, Value::string(out), Value::string(err), s("")]),
            expected,
            "{argv:?}"
        );
    }
}
