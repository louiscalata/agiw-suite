mod fuzz_support;
mod oracle_batch;
mod python_version;
#[path = "parity/surrogates.rs"]
mod surrogates;

use agiw_orchestrator_mcp::free_pool_lane::{json_object, script_fields, PoolRefused};
use agiw_orchestrator_mcp::json::{self, Parsed, PyStr, Value};
use agiw_orchestrator_mcp::orchestrator::{ci_status, is_task_id, parse_plan_brief, slug};
use agiw_orchestrator_mcp::python_str::{int_from_str, splitlines, strip};
use agiw_orchestrator_mcp::secret_scan::{check_text, contains_secret, is_log_line, TextRefusal};
use agiw_orchestrator_mcp::sha256::hexdigest;
use fuzz_support::{soup, sweep_seed, XorShift64Star};
use std::path::PathBuf;
use std::process::Command;

const ORACLE: &str = r#"
import hashlib, json, struct, sys
sys.path.insert(0, sys.argv[1])
from agiw import free_pool_lane as fpl
from agiw import orchestrator_mcp as om

def code(function, *args):
    try:
        return {"ok": function(*args)}
    except fpl.PoolRefused as exc:
        return {"refused": exc.code}
    except RecursionError:
        return {"raised": "RECURSIONERROR"}
    except Exception as exc:
        return {"raised": type(exc).__name__.upper()}

def run(kind, text):
    if kind == "loads":
        try:
            value = json.loads(text)
        except RecursionError:
            return {"deep": True}
        except ValueError:
            return {"invalid": True}
        return {"compact": json.dumps(value, separators=(",", ":")), "indent": json.dumps(value, indent=1), "truthy": bool(value)}
    if kind == "secret":
        return fpl._contains_secret(text)
    if kind == "check_text":
        return code(fpl._check_text, text)
    if kind == "log_line":
        return fpl._is_log_line(text)
    if kind == "json_object":
        return code(lambda t: json.dumps(fpl._json_object(t), separators=(",", ":")), text)
    if kind == "slug":
        return om.Orchestrator._slug(text)
    if kind == "task_id":
        return bool(om.ID_RE.fullmatch(text))
    if kind == "int":
        try:
            number = int(text)
        except ValueError:
            return None
        return str(number) if abs(number) < 10 ** 30 else "big"
    if kind == "splitlines":
        return text.splitlines()
    if kind == "strip":
        return text.strip()
    if kind == "plan_brief":
        return code(lambda t: json.dumps(om._parse_plan_brief(t), separators=(",", ":")), text)
    if kind == "script_fields":
        data = json.loads(text)
        return code(lambda d: json.dumps(fpl._script_fields(d), separators=(",", ":")), data)
    if kind == "ci_status":
        return code(om.Orchestrator._ci_status, json.loads(text))
    if kind == "float_bits":
        return json.dumps(struct.unpack("<d", bytes.fromhex(text))[0])
    if kind == "sha256":
        return hashlib.sha256(text.encode("utf-8")).hexdigest()
    raise SystemExit("unknown kind " + kind)

for line in sys.stdin:
    case = json.loads(line)
    print(json.dumps(run(case["kind"], case["text"]), sort_keys=True, separators=(",", ":")), flush=False)
"#;

// CPython 3.13, Lib/pathlib/_local.py: def resolve(self, strict=False)
fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

// CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
fn oracle(cases: &[(&'static str, PyStr)]) -> Vec<String> {
    let mut input = String::new();
    for (kind, text) in cases {
        let case = Value::object(vec![
            ("kind", Value::string(kind)),
            ("text", Value::String(text.clone())),
        ]);
        input.push_str(&json::dumps(&case, json::DUMPS_COMPACT));
        input.push('\n');
    }
    oracle_batch::run(
        Command::new(oracle_batch::python())
            .args([
                "-I",
                "-B",
                "-c",
                ORACLE,
                repository_root().to_str().expect("UTF-8"),
            ])
            .env("PYTHONIOENCODING", "utf-8"),
        &input,
    )
    .lines()
    .map(str::to_string)
    .collect()
}

// CPython 3.13, Lib/json/__init__.py: def dumps(obj, **kw) with sort_keys=True
fn sorted(value: &Value) -> String {
    json::dumps(value, json::DUMPS_COMPACT_SORTED)
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
fn parse(text: &str) -> Value {
    match json::loads(text, json::LOADS) {
        Parsed::Value(value) => value,
        other => panic!("{text:?}: {other:?}"),
    }
}

// tests/parity.rs, Python oracle: def code(function, *args)
fn outcome(result: Result<Value, PoolRefused>) -> Value {
    match result {
        Ok(value) => Value::object(vec![("ok", value)]),
        Err(PoolRefused(code)) if code == "RECURSIONERROR" || code == "TYPEERROR" => {
            Value::object(vec![("raised", Value::string(code))])
        }
        Err(PoolRefused(code)) => Value::object(vec![("refused", Value::string(code))]),
    }
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
fn rust_answer(kind: &str, raw: &PyStr) -> Value {
    let text = || raw.as_str().expect("UTF-8 fixture");
    match kind {
        "loads" => match json::loads(text(), json::LOADS) {
            Parsed::Value(value) => Value::object(vec![
                (
                    "compact",
                    Value::string(json::dumps(&value, json::DUMPS_COMPACT)),
                ),
                (
                    "indent",
                    Value::string(json::dumps(&value, json::DUMPS_INDENT_1)),
                ),
                ("truthy", Value::Bool(value.truthy())),
            ]),
            Parsed::Invalid => Value::object(vec![("invalid", Value::Bool(true))]),
            Parsed::TooDeep => Value::object(vec![("deep", Value::Bool(true))]),
        },
        "secret" => Value::Bool(contains_secret(raw)),
        "check_text" => match check_text(raw) {
            None => Value::object(vec![("ok", Value::Null)]),
            Some(TextRefusal::SecretValue) => {
                Value::object(vec![("refused", Value::string("SECRET_VALUE_REFUSED"))])
            }
            Some(TextRefusal::RawLog) => {
                Value::object(vec![("refused", Value::string("RAW_LOG_REFUSED"))])
            }
        },
        "log_line" => Value::Bool(is_log_line(raw)),
        "json_object" => outcome(json_object(text()).map(|found| {
            Value::string(
                found.map_or("null".to_string(), |v| json::dumps(&v, json::DUMPS_COMPACT)),
            )
        })),
        "slug" => Value::string(slug(raw)),
        "task_id" => Value::Bool(is_task_id(raw)),
        "int" => match int_from_str(text()) {
            None => Value::Null,
            Some(n) if n.unsigned_abs() < 10u128.pow(30) => Value::string(n.to_string()),
            Some(_) => Value::string("big"),
        },
        "splitlines" => {
            let lines = raw.splitlines();
            if let Some(s) = raw.as_str() {
                assert_eq!(lines, splitlines(s));
            }
            Value::Array(lines.into_iter().map(Value::string).collect())
        }
        "strip" => {
            let trimmed = raw.strip();
            if let Some(s) = raw.as_str() {
                assert_eq!(trimmed, strip(s));
            }
            Value::String(trimmed)
        }
        "plan_brief" => outcome(
            parse_plan_brief(text()).map(|v| Value::string(json::dumps(&v, json::DUMPS_COMPACT))),
        ),
        "script_fields" => outcome(
            script_fields(&parse(text()))
                .map(|v| Value::string(json::dumps(&v, json::DUMPS_COMPACT))),
        ),
        "ci_status" => outcome(ci_status(Some(&parse(text()))).map(Value::string)),
        "float_bits" => {
            let bytes: Vec<u8> = (0..8)
                .map(|i| u8::from_str_radix(&text()[2 * i..2 * i + 2], 16).expect("hex"))
                .collect();
            let number = f64::from_le_bytes(bytes.try_into().expect("8 bytes"));
            Value::string(json::dumps(&Value::Float(number), json::DUMPS_COMPACT))
        }
        "sha256" => Value::string(hexdigest(text().as_bytes())),
        other => panic!("unknown kind {other}"),
    }
}

// RFC 8259, Section 2: JSON grammar generator with Python-accepted whitespace
fn random_json(rng: &mut XorShift64Star, depth: usize) -> String {
    let ws = |rng: &mut XorShift64Star| [" ", "", "\n", "\t", "\r", ""][rng.below(6)].to_string();
    let choice = if depth > 4 {
        rng.below(6)
    } else {
        rng.below(8)
    };
    let body = match choice {
        0 => ["null", "true", "false", "NaN", "-Infinity"][rng.below(5)].to_string(),
        1 => format!("{}", (rng.next_u64() as i64) >> rng.below(64)),
        2 => format!(
            "{}.{}e{}",
            rng.below(1000),
            rng.below(100_000),
            rng.below(700) as i64 - 350
        ),
        3 => format!("{}", f64::from_bits(rng.next_u64()))
            .replace("inf", "1e999")
            .replace("NaN", "0"),
        4 | 5 => {
            let mut text = String::new();
            encode(&soup(rng, 6), &mut text);
            text
        }
        6 => {
            let items: Vec<String> = (0..rng.below(4))
                .map(|_| random_json(rng, depth + 1))
                .collect();
            format!("[{}]", items.join(&format!("{},", ws(rng))))
        }
        _ => {
            let keys = ["a", "b", "level", "title", "a"];
            let items: Vec<String> = (0..rng.below(4))
                .map(|_| {
                    format!(
                        "\"{}\"{}:{}",
                        keys[rng.below(keys.len())],
                        ws(rng),
                        random_json(rng, depth + 1)
                    )
                })
                .collect();
            format!("{{{}}}", items.join(","))
        }
    };
    format!("{}{}{}", ws(rng), body, ws(rng))
}

// CPython 3.13, Lib/json/encoder.py: def py_encode_basestring_ascii(s)
fn encode(text: &str, out: &mut String) {
    json::encode_basestring_ascii(text, out);
}

// agiw/orchestrator_mcp.py: def _parse_plan_brief(output: str) -> dict[str, Any]
fn plan_brief_candidate(rng: &mut XorShift64Star) -> String {
    let lanes = [
        "codex",
        "opencode",
        "pc-worker",
        "monterey-worker",
        "human",
        "robot",
    ];
    let list = |rng: &mut XorShift64Star, max: usize| {
        let items: Vec<String> = (0..rng.below(max + 2))
            .map(|_| ["\"s\"", "\" \"", "1", "\"step\""][rng.below(4)].to_string())
            .collect();
        format!("[{}]", items.join(","))
    };
    let mut fields = vec![
        format!(
            "\"title\":{}",
            ["\"t\"", "\"\"", "\" \"", "1"][rng.below(4)]
        ),
        format!("\"goal\":{}", ["\"g\"", "\"\\n\"", "null"][rng.below(3)]),
        format!("\"steps\":{}", list(rng, 8)),
        format!("\"acceptance\":{}", list(rng, 5)),
        format!("\"risks\":{}", list(rng, 3)),
        format!("\"lane_hint\":\"{}\"", lanes[rng.below(lanes.len())]),
    ];
    if rng.below(8) == 0 {
        fields.push("\"title\":\"again\"".to_string());
    }
    if rng.below(8) == 0 {
        fields.remove(rng.below(fields.len()));
    }
    format!("{{{}}}", fields.join(","))
}

// agiw/free_pool_lane.py: def _script_fields(data)
fn script_fields_candidate(rng: &mut XorShift64Star) -> String {
    let token = |rng: &mut XorShift64Star| {
        [
            "\"gpt-5.6-terra\"",
            "\"\"",
            "\"bad token\"",
            "null",
            "7",
            "\"sk-abcdefghijklmnopqrstuvwxyz\"",
            "\"a:b.c_d-e\"",
        ][rng.below(7)]
        .to_string()
    };
    let count = |rng: &mut XorShift64Star| {
        ["1", "0", "-1", "true", "1.0", "null"][rng.below(6)].to_string()
    };
    let mut fields = vec![
        format!(
            "\"output_text\":{}",
            ["\"hi\"", "\" \"", "1", "\"token=abcdefghijklmnopq\""][rng.below(4)]
        ),
        format!(
            "\"{}\":{}",
            ["model", "model_served"][rng.below(2)],
            token(rng)
        ),
        format!("\"{}\":{}", ["response_id", "id"][rng.below(2)], token(rng)),
        format!(
            "\"usage\":{{\"input_tokens\":{},\"output_tokens\":{},\"total_tokens\":{}{}}}",
            count(rng),
            count(rng),
            count(rng),
            [
                ",\"output_tokens_details\":{\"reasoning_tokens\":0}",
                ",\"input_tokens_details\":[]",
                ""
            ][rng.below(3)]
        ),
    ];
    match rng.below(4) {
        0 => fields.push(format!(
            "\"payer\":{}",
            ["\"openai\"", "null", "\"x y\"", "\"developer\""][rng.below(4)]
        )),
        1 => fields.push(format!(
            "\"billing\":{{\"payer\":{}}}",
            ["\"openai\"", "1"][rng.below(2)]
        )),
        _ => {}
    }
    format!("{{{}}}", fields.join(","))
}

// agiw/orchestrator_mcp.py: def _ci_status(rollup: Any) -> str
fn ci_candidate(rng: &mut XorShift64Star) -> String {
    let words = [
        "\"SUCCESS\"",
        "\"failure\"",
        "\"COMPLETED\"",
        "\"PENDING\"",
        "\"in_progress\"",
        "\"\"",
        "null",
        "1",
        "true",
        "[1]",
        "\"neutral\"",
        "\"Expected\"",
    ];
    match rng.below(10) {
        0 => [
            "0",
            "5",
            "\"abc\"",
            "{\"a\":1}",
            "[]",
            "true",
            "1.5",
            "null",
        ][rng.below(8)]
        .to_string(),
        _ => {
            let items: Vec<String> = (0..rng.below(4))
                .map(|_| match rng.below(6) {
                    0 => "7".to_string(),
                    _ => format!(
                        "{{\"conclusion\":{},\"{}\":{}}}",
                        words[rng.below(words.len())],
                        ["status", "state"][rng.below(2)],
                        words[rng.below(words.len())]
                    ),
                })
                .collect();
            format!("[{}]", items.join(","))
        }
    }
}

// agiw/orchestrator_mcp.py: ID_RE.fullmatch(text)
fn task_id_candidate(rng: &mut XorShift64Star) -> String {
    let middle: String = (0..rng.below(44))
        .map(|_| *rng.choice(&['a', 'z', '0', '-', 'A', '_']))
        .collect();
    let hex: String = (0..rng.below(3) + 5)
        .map(|_| *rng.choice(&['0', 'f', 'g', 'a']))
        .collect();
    let stamp = [
        "20261214T115211Z",
        "2026121T115211Z",
        "20261214t115211Z",
        "\u{663}0261214T115211Z",
    ][rng.below(4)];
    format!("{stamp}-{middle}-{hex}")
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
fn corpus(seed: u64, per_kind: usize) -> Vec<(&'static str, PyStr)> {
    let mut rng = XorShift64Star::new(seed);
    let mut cases = vec![
        ("script_fields", r#"{"output_text":"\ud800","model":"demo","response_id":"r","usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}"#.to_owned()),
        ("plan_brief", r#"{"title":"\ud800","goal":"g","steps":["s"],"acceptance":["a"],"risks":[],"lane_hint":"human"}"#.to_owned()),
        ("json_object", r#"{"\ud800":1,"\ud801":2}"#.to_owned()),
    ];
    let Value::String(lone) = &mut parse(r#""\ud800""#) else {
        panic!("string fixture")
    };
    let lone = std::mem::take(lone);
    let mut mixed = vec![
        ("strip", PyStr::from(" ") + &lone + " "),
        ("splitlines", PyStr::from("\r\n") + &lone + "\u{2028}"),
        ("secret", lone.clone() + "token=aaaaaaaaaaaaaaaa"),
        ("log_line", PyStr::from("INFO") + &lone),
        ("log_line", PyStr::from(r#"{"level":""#) + &lone + r#""}"#),
        ("check_text", (PyStr::from("INFO") + &lone + "\n").repeat(5)),
        ("slug", PyStr::from("abc") + &lone + "xyz"),
        ("task_id", "20261214T115211Z-abc-xyz-abcdef".into()),
        (
            "task_id",
            PyStr::from("20261214T115211Z-abc") + &lone + "xyz-abcdef",
        ),
    ];
    for _ in 0..per_kind {
        cases.push(("loads", random_json(&mut rng, 0)));
        cases.push(("loads", soup(&mut rng, 8)));
        for kind in [
            "secret",
            "check_text",
            "log_line",
            "json_object",
            "slug",
            "splitlines",
            "strip",
            "sha256",
        ] {
            cases.push((kind, soup(&mut rng, 24)));
        }
        let log_lines: Vec<String> = (0..rng.below(8)).map(|_| soup(&mut rng, 4)).collect();
        cases.push(("check_text", log_lines.join("\n")));
        cases.push((
            "json_object",
            format!(
                "{}\n{}\n{}",
                soup(&mut rng, 3),
                random_json(&mut rng, 0),
                soup(&mut rng, 3)
            ),
        ));
        cases.push(("int", soup(&mut rng, 3)));
        cases.push((
            "int",
            format!(
                "{}{}",
                ["", " ", "-", "+", "\u{2003}"][rng.below(5)],
                ["1_0", "007", "\u{663}\u{664}", "12", "1__2", "_1"][rng.below(6)]
            ),
        ));
        cases.push(("task_id", task_id_candidate(&mut rng)));
        cases.push(("plan_brief", plan_brief_candidate(&mut rng)));
        cases.push(("script_fields", script_fields_candidate(&mut rng)));
        cases.push(("ci_status", ci_candidate(&mut rng)));
        for _ in 0..10 {
            let exponent = 1023 + 40 + rng.below(16) as u64;
            let bits = if rng.below(2) == 0 {
                rng.next_u64()
            } else {
                (exponent << 52) | (rng.next_u64() >> 12)
            };
            cases.push(("float_bits", format!("{:016x}", bits.swap_bytes())));
        }
    }
    let mut random = XorShift64Star::new(seed ^ 0x5d80);
    for _ in 0..per_kind {
        let mut value = PyStr::from(soup(&mut random, 8));
        value.push_codepoint(0xd800 + random.below(0x800) as u32);
        value.push_str(&soup(&mut random, 8));
        mixed.push(("strip", value.clone()));
        mixed.push(("splitlines", value));
    }
    cases.push((
        "loads",
        "[".repeat(json::DEPTH_LIMIT) + &"]".repeat(json::DEPTH_LIMIT),
    ));
    cases.push((
        "loads",
        "[".repeat(json::DEPTH_LIMIT + 1) + &"]".repeat(json::DEPTH_LIMIT + 1),
    ));
    cases.push(("loads", "1".repeat(4300)));
    cases.push(("loads", "1".repeat(4301)));
    cases
        .into_iter()
        .map(|(kind, s)| (kind, PyStr::from(s)))
        .chain(mixed)
        .collect()
}

#[test]
fn ci_status_distinguishes_context_from_incomplete_check() {
    for (row, expected) in [
        (r#"[{"state":"SUCCESS"}]"#, "success"),
        (r#"[{"status":"COMPLETED"}]"#, "pending"),
        (r#"[{"status":"COMPLETED","conclusion":null}]"#, "pending"),
    ] {
        assert_eq!(ci_status(Some(&parse(row))), Ok(expected), "{row}");
    }
}

#[test]
// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
fn rust_matches_python_on_fuzzed_inputs() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let per_kind = std::env::var("AGIW_FUZZ_CASES").map_or(1500, |s| s.parse().expect("cases"));
    let cases = corpus(seed, per_kind);
    let expected = oracle(&cases);
    assert_eq!(expected.len(), cases.len());
    let mut mismatches = Vec::new();
    for ((kind, text), python) in cases.iter().zip(&expected) {
        let rust = sorted(&rust_answer(kind, text));
        if &rust != python {
            mismatches.push(format!(
                "{kind} {text:?}\n  python {python}\n  rust   {rust}"
            ));
        }
    }
    for kind in [
        "loads",
        "secret",
        "check_text",
        "log_line",
        "json_object",
        "task_id",
        "int",
        "plan_brief",
        "script_fields",
        "ci_status",
    ] {
        let mut answers: Vec<&String> = cases
            .iter()
            .zip(&expected)
            .filter(|((k, _), _)| *k == kind)
            .map(|(_, python)| python)
            .collect();
        answers.sort();
        answers.dedup();
        assert!(answers.len() >= 2, "{kind} corpus reaches only {answers:?}");
    }
    assert!(
        mismatches.is_empty(),
        "{} of {} cases differ (seed {seed}):\n{}",
        mismatches.len(),
        cases.len(),
        mismatches
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
// CPython 3.13, Objects/unicodeobject.c: str.isspace(), str.isalnum(), str.isdecimal(), str.isprintable()
fn unicode_tables_match_python() {
    python_version::require_python();
    let script = "import sys\nfor c in range(sys.maxunicode + 1):\n    s = chr(c)\n    sys.stdout.write('%d%d%d%d\\n' % (s.isspace(), s.isalnum(), s.isdecimal(), s.isprintable()))\n";
    let output = Command::new("python3")
        .args(["-I", "-c", script])
        .output()
        .expect("python3");
    let lines = String::from_utf8(output.stdout).expect("ASCII");
    for (code, line) in lines.lines().enumerate() {
        let Some(c) = char::from_u32(code as u32) else {
            continue;
        };
        use agiw_orchestrator_mcp::python_str::{decimal_value, isalnum, isprintable, isspace};
        let rust = format!(
            "{}{}{}{}",
            u8::from(isspace(c)),
            u8::from(isalnum(c)),
            u8::from(decimal_value(c).is_some()),
            u8::from(isprintable(c))
        );
        assert_eq!(rust, line, "U+{code:04X}");
    }
}

#[test]
// CPython 3.13, Lib/urllib/parse.py: def _checknetloc(netloc)
fn nfkc_netloc_separators_match_python() {
    python_version::require_python();
    let script = "import unicodedata\nprint(' '.join(str(c) for c in range(0x80, 0x110000) if not 0xd800 <= c < 0xe000 and any(x in unicodedata.normalize('NFKC', chr(c)) for x in '/?#@:')))";
    let output = Command::new("python3")
        .args(["-I", "-c", script])
        .output()
        .expect("python3");
    let expected: Vec<char> = String::from_utf8(output.stdout)
        .expect("ASCII")
        .split_whitespace()
        .map(|code| char::from_u32(code.parse().expect("code point")).expect("scalar"))
        .collect();
    assert_eq!(
        expected,
        agiw_orchestrator_mcp::url_split::NFKC_NETLOC_SEPARATORS
    );
}

#[test]
// CPython 3.13, Lib/ipaddress.py: def ip_address(address)
fn ip_address_matches_python_ipaddress() {
    python_version::require_python();
    const PARTS: [&str; 22] = [
        "1", "0", "00", "127", "255", "256", "ffff", "FFFF", "fffff", "a", "g", ":", "::", ".",
        "%", "%lo0", "/", "0.0.1", "7f00", "١", "", "1.2.3.4",
    ];
    let mut candidates: Vec<String> = [
        "127.0.0.1",
        "::1",
        "::ffff:127.0.0.1",
        "::1%lo0",
        "::1%",
        "0:0:0:0:0:0:0:1",
        "::ffff:7f00:1",
        "::127.0.0.1",
        "127.1",
        "1::",
        "::",
        ":1",
        "1:",
        "1:2:3:4:5:6:7::",
        "::2:3:4:5:6:7:8",
        "1:2:3:4:5:6:7:8:9",
        "1::2::3",
        "localhost",
        "LOCALHOST",
    ]
    .iter()
    .map(|text| text.to_string())
    .collect();
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        let mut rng = XorShift64Star::new(0x1BAD_DE55 ^ sweep);
        for _ in 0..20000 {
            let count = 1 + rng.below(12);
            candidates.push((0..count).map(|_| *rng.choice(&PARTS)).collect());
        }
    }
    let script = "import ipaddress, sys\nfor line in sys.stdin.read().split('\\n'):\n    try:\n        a = ipaddress.ip_address(line)\n        print(a.version, int(a.is_loopback))\n    except ValueError:\n        print('-')\n";
    let input = candidates.join("\n");
    let expected: Vec<String> = oracle_batch::run(
        Command::new(oracle_batch::python())
            .args(["-I", "-c", script])
            .env("PYTHONIOENCODING", "utf-8"),
        &input,
    )
    .lines()
    .map(str::to_string)
    .collect();
    assert_eq!(expected.len(), candidates.len());
    use agiw_orchestrator_mcp::ip_address::{ip_address, IpAddress};
    for (candidate, python) in candidates.iter().zip(&expected) {
        let rust = match ip_address(candidate) {
            Some(address @ IpAddress::V4(_)) => format!("4 {}", u8::from(address.is_loopback())),
            Some(address @ IpAddress::V6(_)) => format!("6 {}", u8::from(address.is_loopback())),
            None => "-".to_string(),
        };
        assert_eq!(&rust, python, "{candidate:?}");
    }
}

#[test]
// CPython 3.13, Lib/encodings/utf_8.py: def decode(input, errors="strict")
fn utf8_decode_matches_python_unicode_decode_error() {
    python_version::require_python();
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_utf8_decode(XorShift64Star::new(0x00C0_DEC5 ^ sweep));
    }
}

// CPython 3.13, Lib/encodings/utf_8.py: def decode(input, errors="strict")
fn check_utf8_decode(mut rng: XorShift64Star) {
    const PIECES: [&[u8]; 16] = [
        b"a", b"\x80", b"\xbf", b"\xc0", b"\xc1", b"\xc2", b"\xdf", b"\xe0", b"\xed", b"\xef",
        b"\xf0", b"\xf4", b"\xf5", b"\xff", b"\xa0", b"\x9f",
    ];
    let mut candidates: Vec<Vec<u8>> = Vec::new();
    for _ in 0..20000 {
        let count = 1 + rng.below(6);
        candidates.push(
            (0..count)
                .flat_map(|_| rng.choice(&PIECES).to_vec())
                .collect(),
        );
    }
    let script = "import sys\nfor line in sys.stdin.read().split('\\n'):\n    try:\n        print('OK', bytes.fromhex(line).decode('utf-8').encode('utf-8').hex())\n    except UnicodeDecodeError as exc:\n        print(exc)\n";
    let input = candidates
        .iter()
        .map(|bytes| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        })
        .collect::<Vec<String>>()
        .join("\n");
    let expected: Vec<String> = oracle_batch::run(
        Command::new(oracle_batch::python()).args(["-I", "-c", script]),
        &input,
    )
    .lines()
    .map(str::to_string)
    .collect();
    assert_eq!(expected.len(), candidates.len());
    let mut failures = 0;
    for (candidate, python) in candidates.iter().zip(&expected) {
        let rust = match agiw_orchestrator_mcp::python_str::utf8_decode(candidate) {
            Ok(text) => format!(
                "OK {}",
                text.bytes()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            ),
            Err(message) => {
                failures += 1;
                message
            }
        };
        assert_eq!(&rust, python, "{candidate:02x?}");
    }
    assert!(failures > 10000, "{failures}");
}

#[test]
// CPython 3.13, Lib/ipaddress.py: def _ip_int_from_string(cls, ip_str)
fn ipv6_group_skips_match_python() {
    python_version::require_python();

    let mut candidates = vec![
        "::".to_string(),
        "::1".to_string(),
        "1::".to_string(),
        "1:2:3:4:5:6:7:8".to_string(),
        "0:0:0:0:0:0:0:0".to_string(),
        "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff".to_string(),
        "::ffff:1.2.3.4".to_string(),
    ];
    for hi in 0..=8 {
        for lo in 0..=8 {
            let hi_groups: Vec<String> = (1..=hi).map(|n| format!("{n:x}")).collect();
            let lo_groups: Vec<String> = ((hi + 1)..=(hi + lo)).map(|n| format!("{n:x}")).collect();
            let text = match (hi_groups.is_empty(), lo_groups.is_empty()) {
                (true, true) => "::".to_string(),
                (true, false) => format!("::{}", lo_groups.join(":")),
                (false, true) => format!("{}::", hi_groups.join(":")),
                (false, false) => format!("{}::{}", hi_groups.join(":"), lo_groups.join(":")),
            };
            candidates.push(text);
        }
    }

    let script = "import ipaddress, sys\nfor line in sys.stdin.read().split('\\n'):\n    try:\n        print(str(int(ipaddress.IPv6Address(line))))\n    except ValueError:\n        print('-')\n";
    let input = candidates.join("\n");
    let expected: Vec<String> = oracle_batch::run(
        Command::new(oracle_batch::python())
            .args(["-I", "-c", script])
            .env("PYTHONIOENCODING", "utf-8"),
        &input,
    )
    .lines()
    .map(str::to_string)
    .collect();
    assert_eq!(expected.len(), candidates.len());

    for (text, expected) in candidates.iter().zip(expected.iter()) {
        let actual = agiw_orchestrator_mcp::ip_address::ipv6_from_string(text)
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string());
        assert_eq!(&actual, expected, "mismatch for {text:?}");
    }
}
