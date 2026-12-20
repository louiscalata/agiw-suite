use super::{json, python_version, Parsed, Value, XorShift64Star};
use agiw_orchestrator_mcp::{
    auto_unload, eci_fast_check, json_bytes, process, python_str, urandom,
};
use std::fmt::Write;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::time::Duration;

// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
fn corpus(seed: u64, count: usize) -> Vec<(bool, Vec<u8>)> {
    let mut cases: Vec<_> = [
        r#""\ud800""#,
        r#""\uDBff""#,
        r#""\uDC00""#,
        r#""\udfff""#,
        r#""\udc80\udcff\udcfe""#,
        r#""\udc80\udfff\udc80""#,
        r#""\udfff\ud800""#,
        r#""\ud800\udc00""#,
        r#""\udbff\udfff""#,
        r#""\ud800\ud801\udc02\udfff""#,
        r#"["\\ud800","\ud800","\ufffd","�","\u0000","\u007f","\n","\u00e9"]"#,
        r#"{"\ud800":1,"\ud801":2,"\udfff":3,"�":4}"#,
        r#"{"\ud800":1,"a":2,"\uD800":3}"#,
        r#"{"\uD83D\uDE00":1,"😀":2}"#,
        r#"{"\ud800":[{"\ud801":{"\uD800":"\uDfff"}}]}"#,
        r#"{"\ud801":{"b":0,"\ud801":1,"\ud801":2}}"#,
        r#"{"😀":0,"\ue000":1,"\udfff":2,"\ud801":3,"\ud7ff":4,"\ud800":5,"\ud800a":6}"#,
        r#"{"\ue000\ue000":"\ue000\ue800","\ud800":"\ue000","\udfff":"\ue000\ue7ff"}"#,
        r#"{"\ud800":"\uD800\u00zz"}"#,
        r#"["\ud800",]"#,
        r#""\ud800"#,
        r#""\ud800\udfff"#,
        r#""\udfff\u"#,
        r#"{"\ud7ff\udbff\udfff":"\ud7ff\udbff\ud800","\udfff":true,"\ud7ff\udbfd\udfff":null}"#,
        "\"\u{d7ff}\u{10ffff}\\ud7ff\u{10f800}\u{d7ff}\\udbff\\udfff\"",
        r#"["\ud7ff\ud7ff\ud800","\ud7ff\ud7ff\udbff\udfff","\ud7ff\udbfe\udc00"]"#,
    ]
    .into_iter()
    .map(|s| (true, s.as_bytes().to_vec()))
    .collect();
    let mut all = String::from(r#"""#);
    for code in 0xd800..=0xdfff {
        write!(all, "\\u{code:04x},").unwrap();
    }
    all.push('"');
    cases.push((true, all.into_bytes()));
    let mut rng = XorShift64Star::new(seed);
    for _ in 0..count {
        let high = 0xd800 + rng.below(1024);
        let low = 0xdc00 + rng.below(1024);
        let other = *rng.choice(&[high, high ^ 1, low, 0xfffd, 0xe000]);
        let mut word = String::new();
        for _ in 0..1 + rng.below(10) {
            let code = rng
                .choice(&[high, low, 0x22, 0x5c, 0xd7ff, 0xe000, 0xfffd, other])
                .to_owned();
            write!(word, "\\u{code:04x}").unwrap();
        }
        let doc = format!(
            r#"{{"\u{high:04x}":"{word}","\u{other:04X}":[{{"{word}":"\u{low:04x}\u{high:04x}"}}],"\u{high:04x}\u{low:04x}":1}}"#
        );
        cases.push((true, doc.into_bytes()));
    }
    let points = [
        0x7bu32, 34, 0xd800, 34, 58, 34, 0xdfff, 34, 44, 34, 0xd801, 34, 58, 34, 0xd800, 0xdc00,
        0xe000, 0xe800, 34, 125,
    ];
    let utf8 = b"{\"\xed\xa0\x80\":\"\xed\xbf\xbf\",\"\xed\xa0\x81\":\"\xed\xa0\x80\xed\xb0\x80\"}";
    cases.push((false, b"\"\\ud800\\uDC01\\ud800\xed\xb0\x80\"".to_vec()));
    cases.push((false, b"\"\xed\xa0\x80\\udc00\"".to_vec()));
    cases.push((false, b"{\"\\ud800\":1,\"\xed\xa0\x81\":2}".to_vec()));
    cases.push((false, utf8.to_vec()));
    for invalid in [
        b"\xff".as_slice(),
        b"\xc2",
        b"\"\x80\"",
        b"\"\xe2\x82x\"",
        b"\xff\xfe1",
    ] {
        cases.push((false, invalid.to_vec()));
    }
    for _ in 0..count {
        let mut invalid = vec![b' '; rng.below(12)];
        invalid.push(*rng.choice(&[0x80, 0x9f, 0xc0, 0xc1, 0xfe, 0xff]));
        cases.push((false, invalid));
    }
    cases.push((false, [b"\xef\xbb\xbf".as_slice(), utf8].concat()));
    for big in [false, true] {
        for wide in [false, true] {
            for bom in [false, true] {
                let mut bytes = Vec::new();
                for code in bom.then_some(0xfeff).into_iter().chain(points) {
                    let word = if big {
                        code.to_be_bytes()
                    } else {
                        code.to_le_bytes()
                    };
                    bytes.extend_from_slice(if wide {
                        &word[..]
                    } else if big {
                        &word[2..]
                    } else {
                        &word[..2]
                    });
                }
                cases.push((false, bytes));
            }
        }
    }
    cases
}

// CPython 3.13, Lib/json/decoder.py: def __init__(self, msg, doc, pos)
fn error(code: &str, message: &str) -> Value {
    Value::Array(vec![Value::string(code), Value::string(message)])
}

// CPython 3.13, Lib/json/__init__.py: def dumps(obj, **kw)
fn answer(string: bool, bytes: &[u8]) -> Value {
    let load = |grammar| {
        let parsed = json_bytes::loads(bytes, grammar);
        if string {
            assert_eq!(
                parsed,
                json::loads(std::str::from_utf8(bytes).unwrap(), grammar)
            );
        }
        parsed
    };
    let Parsed::Value(value) = load(json::LOADS) else {
        let (code, message) = json_bytes::decode_with_message(bytes, json::LOADS).unwrap_err();
        if string {
            let text = std::str::from_utf8(bytes).expect("string case");
            assert_eq!(json::loads_with_message(text).unwrap_err(), message);
            let refusal = auto_unload::strict_json(bytes).unwrap_err();
            assert_eq!((refusal.code, &refusal.message), (code, &message));
        }
        return error(code, &message);
    };
    let unique = load(json::LOADS_UNIQUE);
    assert_eq!(unique, load(json::LOADS_UNIQUE_FINITE));
    let mut result = vec![if unique == Parsed::Invalid {
        let refusal = auto_unload::strict_json(bytes).unwrap_err();
        error(refusal.code, &refusal.message)
    } else {
        assert_eq!(unique, Parsed::Value(value.clone()));
        Value::Bool(true)
    }];
    result.push(Value::string(eci_fast_check::digest(&value)));
    if let Value::String(s) = &value {
        let mut quoted = String::new();
        json::encode_basestring_ascii(s, &mut quoted);
        assert_eq!(quoted, json::dumps(&value, json::DUMPS_COMPACT));
        result.push(Value::string(python_str::repr(s)));
        result.push(match python_str::fsencode_with_message(s) {
            Ok(os) => {
                let mut hex = String::new();
                for byte in os.as_bytes() {
                    write!(hex, "{byte:02x}").unwrap();
                }
                Value::Array(vec![
                    Value::string(hex),
                    Value::String(python_str::fsdecode(&os)),
                ])
            }
            Err((code, message)) => error(code, &message),
        });
    }
    for style in [
        json::DUMPS_COMPACT,
        json::DUMPS_DEFAULT_SORTED,
        json::DUMPS_INDENT_1,
        json::Dumps {
            indent: Some(2),
            ..json::DUMPS_INDENT_1
        },
    ] {
        for sort_keys in [false, true] {
            let options = json::Dumps { sort_keys, ..style };
            for ascii in [true, false] {
                let text = if ascii {
                    json::PyStr::from(json::dumps(&value, options))
                } else {
                    json::dumps_unicode(&value, options)
                };
                let Parsed::Value(again) = json::loads_unicode(&text, json::LOADS) else {
                    panic!("invalid dump");
                };
                let encoded = match json::text::utf8_with_message(&text) {
                    Ok(bytes) => {
                        Value::string(agiw_orchestrator_mcp::sha256::hexdigest(bytes.as_bytes()))
                    }
                    Err((code, message)) => error(code, &message),
                };
                let len = json::text::codepoints(&text).count();
                result.push(Value::Array(vec![
                    Value::String(text),
                    Value::string(json::dumps(&again, json::DUMPS_COMPACT)),
                    Value::integer(len as i128),
                    encoded,
                ]));
            }
        }
    }
    Value::Array(result)
}

#[test]
// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw) and def dumps(obj, **kw)
fn surrogate_round_trips_match_python() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(1500, |s| s.parse().expect("cases"));
    let cases = corpus(seed, count);
    let home = urandom::mkdtemp("json-parity-").expect("mkdtemp");
    let mut input = String::new();
    for (string, bytes) in &cases {
        input.push(if *string { 's' } else { 'b' });
        for byte in bytes {
            write!(input, "{byte:02x}").unwrap();
        }
        input.push('\n');
    }
    fs::write(home.join("cases"), input).unwrap();
    let outcome = process::run(
        &[
            python_version::python()
                .to_str()
                .expect("python3 path")
                .into(),
            "-I".into(),
            "-B".into(),
            "-c".into(),
            include_str!("../json_surrogates.pyfragment").into(),
        ],
        Some(&home),
        &[
            ("HOME".into(), home.to_str().unwrap().into()),
            ("PATH".into(), std::env::var("PATH").unwrap()),
        ],
        Duration::from_secs(60),
    );
    fs::remove_dir_all(home).unwrap();
    let process::Outcome::Exited {
        code,
        stdout,
        stderr,
    } = outcome
    else {
        panic!("oracle: {outcome:?}")
    };
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(stdout.lines().count(), cases.len());
    assert!(stdout.ends_with('\n'));
    assert!(!stdout.contains('\r'));
    for ((string, bytes), python) in cases.iter().zip(stdout.lines()) {
        let rust = json::dumps(&answer(*string, bytes), json::DUMPS_COMPACT);
        assert_eq!(rust, python, "seed {seed}, input {bytes:?}");
    }
}

#[test]
// CPython 3.13, Lib/json/__init__.py: def dumps(obj, **kw)
fn rust_strings_match_python() {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(1500, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let mut literals: Vec<String> = (0x10f7ff..=0x10ffff)
        .map(|n| format!("\u{d7ff}{}", char::from_u32(n).unwrap()))
        .collect();
    for _ in 0..count {
        let mut literal = String::new();
        for _ in 0..1 + rng.below(12) {
            literal.push(*rng.choice(&[
                '\u{d7ff}',
                '\u{d7ff}',
                '\u{10f7fe}',
                '\u{10f7ff}',
                '\u{10f800}',
                '\u{10ffff}',
                '\0',
                '"',
                'x',
            ]));
        }
        literals.push(literal);
    }
    let mut input = String::new();
    for literal in &literals {
        for byte in literal.as_bytes() {
            write!(input, "{byte:02x}").unwrap();
        }
        input.push('\n');
    }
    let stdout = super::oracle_batch::run(
        std::process::Command::new(super::oracle_batch::python())
            .env_clear()
            .args(["-I", "-B", "-c", include_str!("../json_string.pyfragment")]),
        &input,
    );
    assert_eq!(stdout.lines().count(), literals.len());
    assert!(stdout.ends_with('\n') && !stdout.contains('\r'));
    for (literal, python) in literals.iter().zip(stdout.lines()) {
        let value = Value::string(literal);
        let direct = Value::String(literal.into());
        assert_eq!(value, direct);
        assert_eq!(direct.as_str(), Some(literal.as_str()));
        assert_eq!(direct.as_pystr().unwrap().len(), literal.chars().count());
        let object = Value::object(vec![(literal, value.clone())]);
        assert_eq!(object.get(literal), Some(&direct));
        assert_eq!(object.get(&json::PyStr::from(literal)), Some(&value));
        let row = Value::Array(vec![value, object]);
        assert_eq!(
            json::dumps(&row, json::DUMPS_COMPACT),
            python,
            "seed {seed}"
        );
        assert_eq!(json::loads_with_message(python).unwrap(), row);
    }
}

#[test]
// CPython 3.13, Lib/json/decoder.py: def py_scanstring(s, end, strict=True, ...), Lib/os.py: def fsdecode(filename), PEP 383
fn mixed_codepoints_match_python() {
    use std::ffi::OsStr;
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(1500, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let literal = "\u{d7ff}\u{10f7ff}\u{d7ff}\u{10f800}\u{d7ff}\u{10ffff}";
    let pieces = [
        literal,
        r"\ud800",
        r"\udfff",
        r"\uD83D\uDE00",
        "a",
        r"\udc80",
        "😀",
        r"\u0000",
    ];
    let mut cases = vec![
        literal.to_owned(),
        format!(r"\ud800{literal}"),
        format!(r"{literal}\udcff{literal}"),
        format!(r"{literal}\udfff"),
        format!(r"{literal}\uD83D\uDE00"),
        format!(r"\ud800\ud800\udc00{literal}\udfff"),
    ];
    for _ in 0..count {
        let length = 1 + rng.below(12);
        cases.push((0..length).map(|_| *rng.choice(&pieces)).collect());
    }
    let mut input = String::new();
    let mut expected = String::new();
    let ords =
        |s: &json::PyStr| Value::Array(s.codepoints().map(|c| Value::integer(c.into())).collect());
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    for body in cases {
        let doc = format!(r#""{body}""#);
        let mut raw = literal.as_bytes().to_vec();
        raw.extend([0xff, 0xe2, 0x82, 0x61, 0xed, 0xa0, 0x80]);
        raw.extend((0..rng.below(16)).map(|_| rng.next_u64() as u8));
        input.push_str(&json::dumps(
            &Value::Array(vec![Value::string(&doc), Value::string(hex(&raw))]),
            json::DUMPS_COMPACT,
        ));
        input.push('\n');
        let value = json::loads_with_message(&doc).unwrap();
        let py = value.as_pystr().unwrap();
        assert_eq!(
            py.as_str().is_some(),
            py.codepoints().all(|c| char::from_u32(c).is_some())
        );
        let (first, rest) = json::text::split_first(py).unwrap();
        assert_eq!(first, py.codepoints().next().unwrap());
        assert_eq!(
            py,
            &std::iter::once(first)
                .chain(rest.codepoints())
                .collect::<json::PyStr>()
        );
        let unicode = json::dumps_unicode(&value, json::DUMPS_COMPACT);
        assert_eq!(
            json::loads_unicode(&unicode, json::LOADS),
            Parsed::Value(value.clone())
        );
        let encoded = match json::text::utf8_with_message(&unicode) {
            Ok(s) => Value::string(hex(s.as_bytes())),
            Err((code, message)) => error(code, &message),
        };
        let name = python_str::fsdecode(OsStr::from_bytes(&raw));
        assert_eq!(name.as_str(), None);
        assert_ne!(name, literal);
        let bytes = python_str::fsencode(&name).unwrap();
        let row = Value::Array(vec![
            ords(py),
            ords(&rest),
            Value::String(json::text::take(py, 3)),
            Value::integer(py.len() as i128),
            Value::string(json::dumps(&value, json::DUMPS_COMPACT)),
            Value::String(unicode),
            encoded,
            ords(&name),
            Value::string(hex(bytes.as_bytes())),
        ]);
        expected.push_str(&json::dumps(&row, json::DUMPS_COMPACT));
        expected.push('\n');
    }
    let actual = super::oracle_batch::run(
        std::process::Command::new(super::oracle_batch::python())
            .env_clear()
            .args([
                "-I",
                "-B",
                "-c",
                include_str!("../json_codepoints.pyfragment"),
            ]),
        &input,
    );
    assert_eq!(actual.lines().count(), count + 6);
    assert!(actual.ends_with('\n') && !actual.contains('\r'));
    for (i, (python, rust)) in actual.lines().zip(expected.lines()).enumerate() {
        assert_eq!(python, rust, "case {i}, seed {seed}");
    }
}

#[test]
// CPython 3.13, Lib/collections/__init__.py: def __setitem__(self, key, value)
fn key_identity_by_codepoint() {
    use std::collections::{BTreeSet, HashMap, HashSet};
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5eed, |v| v.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(100, |v| v.parse().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let mut input = String::new();
    let mut expected = String::new();
    let codes = |key: &json::PyStr| {
        Value::Array(key.codepoints().map(|c| Value::integer(c.into())).collect())
    };
    for i in 0..=count {
        let h = if i == 0 {
            0xd800
        } else {
            0xd800 + rng.below(1024) as u32
        };
        let l = if i == 0 {
            0xdc00
        } else {
            0xdc00 + rng.below(1024) as u32
        };
        let scalar = 0x10000 + ((h - 0xd800) << 10) + l - 0xdc00;
        let keys = [
            vec![h],
            format!("\\u{h:04x}").chars().map(u32::from).collect(),
            vec![h, l],
            vec![scalar],
            vec![0xfffd],
            vec![0xd7ff],
            vec![0xe000],
        ]
        .map(|v| v.into_iter().collect::<json::PyStr>());
        writeln!(
            input,
            "{}",
            json::dumps(
                &Value::Array(keys.iter().map(codes).collect()),
                json::DUMPS_COMPACT
            )
        )
        .unwrap();
        let unique = keys.iter().collect::<HashSet<_>>();
        let sorted = keys.iter().collect::<BTreeSet<_>>();
        let mut table = keys.iter().cloned().zip(0..).collect::<HashMap<_, i128>>();
        assert_eq!(table.insert(keys[0].clone(), 99), Some(0));
        let row = Value::Array(vec![
            Value::integer(unique.len() as i128),
            Value::integer(table.len() as i128),
            Value::Array(sorted.into_iter().map(codes).collect()),
            Value::Array(
                keys.iter()
                    .map(|k| Value::integer(table[&(k.slice(0, 1) + &k.slice(1, k.len()))]))
                    .collect(),
            ),
            Value::Array(
                keys.iter()
                    .flat_map(|a| {
                        keys.iter().map(move |b| {
                            Value::Array(vec![Value::Bool(a == b), Value::Bool(a < b)])
                        })
                    })
                    .collect(),
            ),
        ]);
        writeln!(expected, "{}", json::dumps(&row, json::DUMPS_COMPACT)).unwrap();
    }
    let actual = super::oracle_batch::run(
        std::process::Command::new(super::oracle_batch::python())
            .env_clear()
            .args(["-IB", "-c", include_str!("../json_keys.pyfragment")]),
        &input,
    );
    assert_eq!(actual, expected, "seed {seed}");
}
