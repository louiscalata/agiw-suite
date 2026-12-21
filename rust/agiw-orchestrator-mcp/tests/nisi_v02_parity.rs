mod fuzz_support;
mod l15;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, count, get, num, number, s, text};
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::nisi_v02::{self as nisi, Outcome};
use fuzz_support::{soup, XorShift64Star};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use Value::{Array, Bool, Float, Null};

const ORACLE: &str = concat!(
    include_str!("unreaped_session.pyfragment"),
    include_str!("nisi_v02.pyfragment")
);
const NOW: f64 = 1_790_337_600.0;
const MODES: &[&str] = &[
    "ok",
    "ok",
    "missing",
    "empty",
    "wrong-root",
    "wrong-id",
    "wrong-kind",
    "folder",
    "archive",
    "manifest",
    "package",
    "runtime-drift",
    "runtime-link",
    "unsafe",
    "bridge-drift",
    "host-drift",
    "invalid-pins",
    "invalid-path",
    "old",
    "future",
    "unverified",
    "unhashable",
    "many",
    "duplicate",
    "late",
    "tied",
    "absent",
    "schema",
    "bad-json",
    "timeout",
    "nonzero",
    "no-node",
    "ok",
    "ok",
    "ok",
    "ok",
    "ok",
    "ok",
    "ok",
    "ok",
    "link-slash",
    "link-dot",
    "home-dot",
    "home-slash",
    "timeout-null",
    "timeout-text",
    "timeout-bool",
];

// nisi_v02.py: def _json_bytes(raw)
fn parse(raw: &str) -> Value {
    let Parsed::Value(v) = json::loads(raw, json::LOADS) else {
        panic!("invalid fixture")
    };
    v
}

const DISTINCT_INSTANCES: usize = usize::MAX - 1;

// nisi_v02.py: def _inventory_counts(inventory)
fn inventory(index: usize, rng: &mut XorShift64Star) -> Value {
    let mut model = parse(
        r#"{
        "runtimeId":"a.b", "modelId":"test/1", "displayName":"Test", "type":"llm",
        "sizeBytes":12,"reportedDigest":null,"presence":"PROVIDER_LISTED",
        "loadedState":"REPORTED_NOT_LOADED","instanceIds":["one"],"locality":"NOT_VERIFIED",
        "inference":"NOT_TESTED","license":"NOT_REVIEWED","providerFee":"UNKNOWN",
        "useAuthorization":"NONE"
    }"#,
    );
    let mut row = Value::object(vec![
        ("runtimeId", s("a.b")),
        ("provider", s("lmstudio-v1")),
        ("endpoint", s("http://127.0.0.1/api/v1/models")),
        ("status", s("LISTED")),
        ("code", Null),
        ("responseSha256", s("a".repeat(64))),
    ]);
    let unavailable = parse(
        r#"{"runtimeId":"b","provider":"ollama-tags","endpoint":"http://[::1]:99999/api/tags","status":"NOT_RUN","models":[]}"#,
    );
    let mut status = "LISTED";
    match index {
        2 => model = Null,
        3 => model.set("extra", Null),
        4 => model.set("runtimeId", s("b")),
        5 => model.set("modelId", s("-bad")),
        6 => model.set("type", Array(vec![])),
        7 => model.set("instanceIds", Array(vec![s("a"), s("a")])),
        8 => model.set("instanceIds", Array(vec![s("a"); 65])),
        9 => model.set("sizeBytes", Bool(true)),
        10 => model.set("reportedDigest", s(format!("sha256:{}", "b".repeat(64)))),
        11 => model.set("reportedDigest", s("E".repeat(64))),
        12 => model.set("displayName", s("x\u{7f}")),
        13 => model.set("displayName", s("é".repeat(256))),
        14 => row.set("provider", s("ollama-tags")),
        15 => row.set("endpoint", s("http://[::1]:01/api/v1/models")),
        16 => row.set("runtimeId", s("A")),
        17 => row.set("responseSha256", Null),
        18 => row.set("status", s("TIMED_OUT")),
        19 => row.set("code", num(0)),
        20 => status = "UNAVAILABLE",
        21 => status = "PARTIAL",
        22 => status = "NOT_CONFIGURED",
        23 => status = "UNAVAILABLE",
        DISTINCT_INSTANCES => model.set("instanceIds", parse(r#"["\ud800","\ud801","\\ud800"]"#)),
        usize::MAX => {
            model.set(
                "displayName",
                parse(&format!(r#""{}""#, r"\ud800".repeat(129))),
            );
            model.set(
                "instanceIds",
                parse(&format!(r#"["{}\udfff"]"#, "x".repeat(255))),
            );
        }
        32.. => {
            let bogus = Value::string(soup(rng, 5));
            if rng.below(2) == 0 {
                model.set(
                    rng.choice(&[
                        "displayName",
                        "type",
                        "runtimeId",
                        "modelId",
                        "instanceIds",
                        "sizeBytes",
                        "reportedDigest",
                        "locality",
                    ]),
                    bogus,
                );
            } else {
                row.set(
                    rng.choice(&[
                        "provider",
                        "status",
                        "endpoint",
                        "runtimeId",
                        "responseSha256",
                    ]),
                    bogus,
                );
            }
        }
        _ => {}
    }
    let models = match index {
        24 => vec![model; 2],
        25 => vec![model; 257],
        26 => vec![],
        _ => vec![model],
    };
    row.set("models", Array(models));
    let rows = match index {
        21 => Array(vec![row, unavailable]),
        22 => Array(vec![]),
        23 => Array(vec![unavailable]),
        27 => Array(vec![row; 2]),
        28 => Array(vec![Null]),
        29 => Null,
        30 => Array(vec![row; 9]),
        31 => return Value::object(vec![]),
        _ => Array(vec![row]),
    };
    Value::object(vec![
        ("schemaVersion", num(1)),
        ("scope", s("REGISTERED_RUNTIME_INVENTORY_ONLY")),
        ("status", s(status)),
        ("runtimes", rows),
    ])
}

// nisi_v02.py: def _probe(receipt, now)
fn pure_cases(rng: &mut XorShift64Star, n: usize) -> Vec<Value> {
    let stamps = [
        "2026-09-25T12:00:00Z",
        "2026-09-25T12:01:00Z",
        "2026-09-25T12:01:00.001Z",
        "2026-09-25T11:59:59.999499Z",
        "2026-09-24T11:30:00-05:00",
        "2026-09-25 11:20+00",
        "invalid",
        "2026-09-25T12:00:00",
        "0001-01-01T00:00:00Z",
        "2010-01-01T00:00:00.000001Z",
        "2025-W30-5T12:04:00+04:30",
        "20260820T1210+0000",
        "2025-02-29T12:00:00Z",
    ];
    let names = [
        "abc",
        "foo/bar",
        "../name",
        "one/../two",
        "./dot",
        "/abs",
        "two//parts",
        ".",
        "",
        "x_9.a-b",
        "é",
        "x/y/",
    ];
    let raw = [
        r#"{"a":1}"#,
        r#"{"a":1,"\u0061":3}"#,
        r#"{"x":[{"a":1,"a":2}]}"#,
        r#"{"v":NaN}"#,
        "Infinity",
        "-Infinity",
        "[1]",
        "{}",
        "null",
        "broken",
    ];
    let bad = [
        Null,
        num(7),
        Float(2.5),
        Bool(false),
        Array(vec![]),
        s("invalid"),
    ];
    (0..32+n).map(|i| {
        let stamp = if i<32 {s(stamps[i%stamps.len()])} else {
            s(format!("2026-09-{:02}T{:02}:{:02}:{:02}.{:06}Z",rng.below(32),rng.below(26),rng.below(62),rng.below(62),rng.below(1_000_000)))
        };
        let status = [s("RESPONSE_VALIDATED"),s("UNAVAILABLE"),s("NOT_RUN"),s("FAIL"),Array(vec![])];
        let mut validation = parse(r#"{"contract":"PASS","syntax":"FAIL","tests":"NOT_RUN","certification":"UNAVAILABLE","accepted":false}"#);
        if i%7==2 {validation.set("accepted",num(1));}
        if i%7==3 {validation.set("tests",s("bad"));}
        let receipt = Value::object(vec![
            ("verification",Value::object(vec![
                ("work",Value::object(vec![("status",status[i%5].clone())])),
                ("validation",validation)])),
            ("routedAt",stamp.clone()),
        ]);
        let raw = if i<32 {s(raw[i%raw.len()])} else {Value::string(soup(rng,12))};
        let name = if i<32 {s(names[i%names.len()])} else {s(format!("file-{}",soup(rng,6)))};
        Array(vec![raw,stamp,receipt,inventory(i,rng),name])
    }).chain(bad.into_iter().map(|value| Array(vec![
        s("{}"), value.clone(), value.clone(), value.clone(), value,
    ]))).collect()
}

// nisi_v02.py: def _bytes(path, limit)
fn disk_cases(rng: &mut XorShift64Star, n: usize) -> Vec<Value> {
    let modes = [
        "regular",
        "dir",
        "missing",
        "bad",
        "duplicate",
        "empty",
        "link",
        "public",
        "executable",
    ];
    (0..18 + n)
        .map(|i| {
            let (mode, limit, directory) = if i < 18 {
                (modes[i % 9], if i < 9 { 128 } else { 3 }, i > 9)
            } else {
                (*rng.choice(&modes), rng.below(16), rng.below(4) == 0)
            };
            Array(vec![s(mode), num(limit), Bool(directory), s("")])
        })
        .chain(
            ["dir-link", "regular", "executable"]
                .into_iter()
                .flat_map(|mode| {
                    ["/", "/."].map(|suffix| {
                        Array(vec![s(mode), num(128), Bool(mode == "dir-link"), s(suffix)])
                    })
                }),
        )
        .chain([Array(vec![s("regular"), num(128), Bool(false), s("\0")])])
        .chain([Array(vec![s("raw-missing"), num(128), Bool(false), s("")])])
        .collect()
}

// nisi_v02.py: def _bounded_process(argv, home, timeout, output_limit)
fn process_cases(rng: &mut XorShift64Star, n: usize) -> Vec<Value> {
    let scripts = [
        "printf ok",
        "printf abcd",
        "printf abcde",
        "printf '\\377'; exit 2",
        "printf '\\n'; printf ignored >&2",
        "exec /bin/sleep 2",
        "printf '%s' \"$LANG/$LC_ALL\"",
        "printf '%s' \"$HOME\"",
    ];
    let mut cases = Vec::new();
    cases.push(Array(vec![Array(vec![]), Float(3.0), num(128)]));
    for (i, script) in scripts.iter().enumerate() {
        let timeout = if i == 5 { 0.05 } else { 3.0 };
        let limit = if i < 3 { 4 } else { 4096 };
        cases.push(Array(vec![
            Array(vec![s("/bin/sh"), s("-c"), s(script)]),
            Float(timeout),
            num(limit),
        ]));
    }
    for _ in 0..n {
        let script = format!(
            "printf '{}'; exit {}",
            "x".repeat(rng.below(64)),
            rng.below(5)
        );
        cases.push(Array(vec![
            Array(vec![s("/bin/sh"), s("-c"), s(&script)]),
            Float(3.0),
            num(rng.below(64)),
        ]));
    }
    cases
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn activation_cases(rng: &mut XorShift64Star, n: usize) -> Vec<Value> {
    (0..MODES.len() + n)
        .map(|i| {
            let mode = MODES.get(i).copied().unwrap_or_else(|| *rng.choice(MODES));
            let generation = match mode {
                "archive" => false,
                "manifest" | "wrong-kind" => true,
                _ if i < MODES.len() => i % 2 == 0,
                _ => rng.below(2) == 0,
            };
            let index = match i {
                0 | 1 | 15 | 18 | 27 | 28 | 29 | 30 | 31 => 0,
                32 => 21,
                33 => 22,
                34 => 23,
                35 => 7,
                40..=46 => 0,
                _ => i,
            };
            let at = match i {
                36 => Null,
                37 => Float(f64::INFINITY),
                38 => Float(253_402_300_800.0),
                _ => Float(NOW + 0.123456),
            };
            let timeout = match (mode, i) {
                ("timeout", _) => Float(0.05),
                ("timeout-null", _) => Null,
                ("timeout-text", _) => s("2"),
                ("timeout-bool", _) => Bool(false),
                (_, 39) => Float(0.0),
                _ => Float(3.0),
            };
            Array(vec![
                s(mode),
                Bool(generation),
                inventory(index, rng),
                at,
                timeout,
            ])
        })
        .collect()
}

// nisi_v02.py: def _json_bytes(raw)
fn outcome(result: Outcome<Value>) -> Value {
    match result {
        Ok(value) => Array(vec![s("ok"), value]),
        Err(error) => Array(vec![s(error.code), Value::string(error.message)]),
    }
}

// nisi_v02.py: def _latest_receipt(base)
fn path_value(path: &Path) -> Value {
    s(path.to_str().expect("fixture path"))
}

// nisi_v02.py: def _bytes(path, limit)
fn octets(data: Vec<u8>) -> Value {
    Array(data.into_iter().map(|b| num(usize::from(b))).collect())
}

// nisi_v02.py: def _owned(path, *, directory=False)
fn metadata(info: std::fs::Metadata) -> Value {
    Array(vec![
        Value::integer(info.mode().into()),
        Value::integer(info.ino().into()),
        Value::integer(info.dev().into()),
        Value::integer(info.nlink().into()),
        Value::integer(info.uid().into()),
        Value::integer(info.gid().into()),
        Value::integer(info.len().into()),
        Value::integer(i128::from(info.mtime()) * 1_000_000_000 + i128::from(info.mtime_nsec())),
        Value::integer(i128::from(info.ctime()) * 1_000_000_000 + i128::from(info.ctime_nsec())),
    ])
}

// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
fn compare(group: &str, root: &Path, i: usize, args: &[Value]) -> Value {
    let pair = |(a, b)| Array(vec![a, b]);
    let path = |p: std::path::PathBuf| path_value(&p);
    let results = match group {
        "pure" => vec![
            outcome(nisi::json_bytes(text(&args[0]).as_bytes())),
            outcome(Ok(pair(nisi::when(&args[1], NOW)))),
            outcome(nisi::probe(&args[2], NOW)),
            outcome(nisi::inventory_counts(&args[3]).map(|(n, m)| pair((num(n), num(m))))),
            outcome(nisi::relative_file(root, &args[4]).map(path)),
        ],
        "disk" => {
            let folder = root.join(format!("disk-{i}"));
            let file = if text(&args[0]) == "raw-missing" {
                folder.join(OsString::from_vec(vec![0xff]))
            } else {
                folder.join(format!("sample{}", text(&args[3])))
            };
            let limit = count(&args[1]);
            vec![
                outcome(nisi::owned(&file, args[2].truthy()).map(metadata)),
                outcome(nisi::bytes(&file, limit).map(octets)),
                outcome(nisi::json(&file, limit)),
                outcome(nisi::sha(&file, limit).map(Value::string)),
                outcome(nisi::node_binary(Some(&file)).map(path)),
            ]
        }
        "process" => {
            let argv: Vec<_> = array(&args[0])
                .iter()
                .map(|item| text(item).to_owned())
                .collect();
            vec![outcome(
                nisi::bounded_process(&argv, root, number(&args[1]).unwrap(), count(&args[2]))
                    .map(|(code, raw)| pair((Value::integer(code.into()), octets(raw)))),
            )]
        }
        "activation" => {
            let mode = text(&args[0]);
            let home = match mode {
                "link-slash" => root.join(format!("alias-{i}/")),
                "link-dot" => root.join(format!("alias-{i}/.")),
                "home-dot" => root.join(format!("./home-{i}/.")),
                "home-slash" => root.join(format!("home-{i}//")),
                _ => root.join(format!("home-{i}")),
            };
            let base = home.join(".local/share/nisi-runtime");
            let node = home.join("node");
            vec![
                outcome(nisi::latest_receipt(&base).map(|v| v.map_or(Null, path))),
                outcome(nisi::collect_nisi_v02(&args[3], &home).map(pair)),
                outcome(nisi::probe_nisi_v02_bridge(
                    &args[3],
                    &home,
                    Some(&node),
                    &args[4],
                )),
            ]
        }
        _ => unreachable!(),
    };
    Array(results)
}

#[test]
// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn python_activation_and_bridge() {
    let root = l15::Temp::new();
    let (seed, n) = l15::fuzz();
    let mut rng = XorShift64Star::new(seed);
    let mut pure = pure_cases(&mut rng, n);
    pure.push(Array(vec![
        s("{}"),
        Null,
        Null,
        inventory(DISTINCT_INSTANCES, &mut rng),
        s("file"),
    ]));
    pure.push(Array(vec![
        s("{}"),
        parse(r#""2026-09-25\ud80012:00:00.00000000000000+00:00""#),
        Null,
        inventory(usize::MAX, &mut rng),
        s("file"),
    ]));
    let data = Value::object(vec![
        ("root", path_value(&root.0)),
        ("pure", Array(pure)),
        ("disk", Array(disk_cases(&mut rng, n))),
        ("process", Array(process_cases(&mut rng, n))),
        ("activation", Array(activation_cases(&mut rng, n))),
    ]);
    check_evidence(&root.0, &data, seed);
}

// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn check_evidence(root: &Path, data: &Value, seed: u64) {
    let output = l15::oracle(ORACLE, &json::dumps(data, json::DUMPS_COMPACT));
    let mut expected = output.lines();
    for group in ["pure", "disk", "process", "activation"] {
        for (i, input) in array(get(data, group)).iter().enumerate() {
            let result = compare(group, root, i, array(input));
            assert_eq!(
                json::dumps(&result, json::DUMPS_COMPACT),
                expected.next().expect("Python result"),
                "{group} case {i}, seed {seed}"
            );
        }
    }
    assert!(expected.next().is_none());
}

#[test]
// nisi_v02.py: def _json_bytes(raw)
fn json_bytes_depth() {
    if std::env::var_os("AGIW_NISI_JSON_DEPTH_CHILD").is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "json_bytes_depth"])
            .env("AGIW_NISI_JSON_DEPTH_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    let root = l15::Temp::new();
    let mut cases = vec![
        format!(r#"{{"a":{}"#, "[".repeat(20000)),
        r#"{"a":"#.repeat(20000),
        format!(r#"{{"a":{}0{}}}"#, "[".repeat(8999), "]".repeat(8999)),
        format!("{}0{}", r#"{"a":"#.repeat(9000), "}".repeat(9000)),
    ];
    for depth in [
        json::DEPTH_LIMIT - 2,
        json::DEPTH_LIMIT - 4,
        json::DEPTH_LIMIT - 4,
    ] {
        cases.push("[".repeat(depth) + "NaN");
    }
    for depth in json::DEPTH_LIMIT - 5..=json::DEPTH_LIMIT {
        for suffix in ["?", "NaN", "0,", "{}", r#"{"x":0,"x":0}"#] {
            cases.push("[".repeat(depth) + suffix);
        }
    }
    let pure = cases
        .into_iter()
        .map(|raw| Array(vec![s(raw), Null, Null, Null, s("file")]))
        .collect();
    let activation = [
        "deep-receipt",
        "deep-manifest",
        "deep-package",
        "deep-bridge",
        "deep-bridge-constant",
        "deep-bridge-constant",
    ]
    .into_iter()
    .map(|mode| {
        Array(vec![
            s(mode),
            Bool(mode != "deep-manifest"),
            Null,
            Float(NOW),
            Float(3.0),
        ])
    })
    .collect();
    let data = Value::object(vec![
        ("root", path_value(&root.0)),
        ("pure", Array(pure)),
        ("disk", Array(vec![])),
        ("process", Array(vec![])),
        ("activation", Array(activation)),
    ]);
    check_evidence(&root.0, &data, 0);
}
