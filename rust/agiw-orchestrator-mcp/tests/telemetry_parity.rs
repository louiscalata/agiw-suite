mod fuzz_support;
mod oracle_batch;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::telemetry::{
    afm_source, parse_lsof, router_work_argv, valid_active_route, windows_live_feed,
};
use agiw_orchestrator_mcp::telemetry_inventory::{
    api_model_metadata, flag_oversized_inventory, inventory_complete, lmstudio_route,
    merge_cli_rows, model_row, native_api_endpoint, parse_api, parse_lms, parse_lms_server_status,
};
use agiw_orchestrator_mcp::telemetry_records::{
    age, finite, finite_number, integer, json_object, metadata_label, text, TelemetryError,
};
use fuzz_support::{soup, sweep_seed, XorShift64Star};
use std::path::PathBuf;
use std::process::Command;

const ORACLE: &str = r#"
import json, os, pathlib, sys
sys.path.insert(0, sys.argv[1])
import telemetry as telemetry
import telemetry_inventory as inventory
import telemetry_records as records

for line in sys.stdin:
    case = json.loads(line)
    kind = case["kind"]
    try:
        if kind == "finite":
            answer = records._finite(case["value"])
        elif kind == "age":
            answer = records._age(case["value"], case["now"])
        elif kind == "json_object":
            answer = records._json_object(bytes.fromhex(case["hex"]), case["limit"])
        elif kind == "text":
            answer = records._text(case["value"], case["limit"])
        elif kind == "integer":
            answer = records._integer(case["value"], case["minimum"], case["maximum"])
        elif kind == "metadata_label":
            answer = records._metadata_label(case["value"], case["limit"])
        elif kind == "finite_number":
            answer = records._finite_number(case["value"], case["minimum"], case["maximum"])
        elif kind == "parse_status":
            answer = inventory._parse_lms_server_status(case["value"])
        elif kind == "endpoint":
            if case["env"] is None:
                os.environ.pop(inventory._API_PORT_ENV, None)
            else:
                os.environ[inventory._API_PORT_ENV] = case["env"]
            answer = inventory._native_api_endpoint(case["status"])
        elif kind == "route":
            answer = inventory._lmstudio_route(case["port"], case["status"], case["listener"])
        elif kind == "metadata":
            answer = inventory._api_model_metadata(case["item"])
        elif kind == "model_row":
            answer = inventory._model_row(
                case["id"],
                case["name"],
                state=case["state"],
                loaded=case["loaded"],
                source=case["source"],
                age=case["age"],
                raw=case["raw"],
            )
        elif kind == "parse_api":
            answer = inventory._parse_api(case["payload"], case["now"])
        elif kind == "parse_lms":
            answer = inventory._parse_lms(case["payload"], case["now"])
        elif kind == "duplicate_key":
            models = case["models"]
            cli = inventory._parse_lms(case["cli"], 0.0)
            inventory._merge_cli_rows(models, cli)
            answer = models["inst"]
        elif kind == "merge":
            api_rows = inventory._parse_api(case["api"], 0.0)
            models = {row["id"]: row for row in api_rows}
            cli = inventory._parse_lms(case["cli"], 0.0)
            collisions = inventory._merge_cli_rows(models, cli, isolate_collisions=case["isolate"])
            answer = {"models": models, "cli": cli, "collisions": collisions}
        elif kind == "flag":
            sources = case["sources"]
            models = {str(index): {} for index in range(case["count"])}
            inventory._flag_oversized_inventory(sources, models)
            answer = {"sources": sources}
        elif kind == "complete":
            sources = case["sources"]
            if case.get("count") is None:
                models = case["models"]
            else:
                models = {str(index): {"loaded": True} for index in range(case["count"])}
            complete = inventory._inventory_complete(sources, models)
            answer = {"sources": sources, "complete": complete}
        elif kind == "valid_active":
            found = telemetry._valid_active_route(case["active"], per_run=case["per_run"])
            answer = list(found) if found is not None else None
        elif kind == "parse_lsof":
            answer = telemetry._parse_lsof(case["text"])
        elif kind == "router_argv":
            telemetry._ROUTER_SCRIPT = pathlib.Path(case["script"])
            answer = telemetry._router_work_argv(case["args"])
        elif kind == "afm_source":
            answer = telemetry._afm_source(case["afm"])
        elif kind == "windows_feed":
            answer = telemetry._windows_live_feed(case["peers"])
        else:
            raise RuntimeError("unknown kind")
    except Exception as exc:
        result = {"error": type(exc).__name__.upper()}
    else:
        result = {"ok": answer}
    print(json.dumps(result, sort_keys=True, separators=(",", ":")), flush=False)
"#;

macro_rules! value {
    ($text:expr) => {{
        match json::loads($text, json::LOADS) {
            Parsed::Value(value) => value,
            other => panic!("case JSON parsed as {other:?}"),
        }
    }};
}

macro_rules! run_oracle {
    ($cases:expr) => {{
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("repository root");
        let mut input = String::new();
        for case in $cases {
            input.push_str(&json::dumps(case, json::DUMPS_COMPACT));
            input.push('\n');
        }
        oracle_batch::run(
            Command::new(oracle_batch::python())
                .args(["-I", "-B", "-c", ORACLE])
                .arg(root.to_str().expect("UTF-8 repository root"))
                .env("PYTHONIOENCODING", "utf-8"),
            &input,
        )
        .lines()
        .map(|line| match json::loads(line, json::LOADS) {
            Parsed::Value(value) => value,
            other => panic!("oracle line parsed as {other:?}: {line}"),
        })
        .collect::<Vec<Value>>()
    }};
}

macro_rules! assert_parity {
    ($cases:expr, $answer:expr) => {{
        let cases = $cases;
        let expected = run_oracle!(&cases);
        assert_eq!(expected.len(), cases.len());
        let answer = $answer;
        for (case, python) in cases.iter().zip(expected.iter()) {
            let rust = answer(case);
            assert_eq!(
                json::dumps(&rust, json::DUMPS_COMPACT_SORTED),
                json::dumps(python, json::DUMPS_COMPACT_SORTED),
                "case {}",
                json::dumps(case, json::DUMPS_COMPACT_SORTED)
            );
        }
    }};
}

#[test]
// telemetry_records.py: def _finite(value: Any) -> bool
fn records_match_python() {
    python_version::require_python();
    let mut cases = Vec::new();
    for candidate in [
        Value::Null,
        Value::Bool(false),
        Value::Bool(true),
        Value::integer(0),
        Value::integer((1i128 << 53) - 1),
        Value::integer(1i128 << 53),
        Value::integer(-((1i128 << 53) - 1)),
        Value::integer(-(1i128 << 53)),
        Value::Float(-0.0),
        Value::Float(1.25),
        Value::Float(f64::NAN),
        Value::Float(f64::INFINITY),
        Value::string("1"),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("finite")),
            ("value", candidate),
        ]));
    }
    for (candidate, now) in [
        (Value::integer(7), 10.0),
        (Value::Float(9.9995), 10.0),
        (Value::Float(10.001), 10.0),
        (Value::Bool(true), 10.0),
        (Value::Float(-0.0), -0.0),
        (Value::Float(0.0), 663_048_979_583.624_5),
        (Value::Float(-f64::MAX), 0.0),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("age")),
            ("value", candidate),
            ("now", Value::Float(now)),
        ]));
    }
    let age_cases = |sweep: u64| {
        let mut rng = XorShift64Star::new(0x4147_4552_4f55_4e44 ^ sweep);
        (0..256).map(move |_| {
            let exponent = 970 + rng.below(101) as u64;
            let fraction = rng.next_u64() & ((1u64 << 52) - 1);
            let now = f64::from_bits((exponent << 52) | fraction);
            Value::object(vec![
                ("kind", Value::string("age")),
                ("value", Value::Float(0.0)),
                ("now", Value::Float(now)),
            ])
        })
    };
    cases.extend(age_cases(0));
    let mut raw_cases: Vec<(Vec<u8>, usize)> = vec![
        (b"{}".to_vec(), 2),
        (b"{}".to_vec(), 1),
        (b"[]".to_vec(), 2),
        (b"{".to_vec(), 1),
        (b"{\"a\":1,\"a\":2}".to_vec(), 32),
        (b"{\"a\":NaN}".to_vec(), 32),
        (b"{\"a\":NaN,?}".to_vec(), 32),
        (b"{\"a\":1e400}".to_vec(), 32),
        (b"{\"a\":1,\"a\":2}x".to_vec(), 32),
        (vec![0xff], 1),
        (
            format!("{{\"n\":{}}}", "1".repeat(json::INT_MAX_STR_DIGITS + 1)).into_bytes(),
            json::INT_MAX_STR_DIGITS + 16,
        ),
        (
            format!("x{}", "1".repeat(json::INT_MAX_STR_DIGITS + 1)).into_bytes(),
            json::INT_MAX_STR_DIGITS + 16,
        ),
        (
            format!("{{\"n\":{}}}x", "1".repeat(json::INT_MAX_STR_DIGITS + 1)).into_bytes(),
            json::INT_MAX_STR_DIGITS + 17,
        ),
    ];
    let deep = format!(
        "{}0{}",
        "[".repeat(json::DEPTH_LIMIT + 1),
        "]".repeat(json::DEPTH_LIMIT + 1)
    );
    for suffix in ["?", "NaN"] {
        let raw = format!("{}{suffix}", "[".repeat(json::DEPTH_LIMIT)).into_bytes();
        raw_cases.push((raw, json::DEPTH_LIMIT + 3));
    }
    let constant_then_deep = format!("{{\"a\":NaN,\"b\":{deep}}}").into_bytes();
    let duplicate_then_deep = format!("{{\"a\":{{\"x\":1,\"x\":2}},\"b\":{deep}}}").into_bytes();
    let constant_then_deep_len = constant_then_deep.len();
    let duplicate_then_deep_len = duplicate_then_deep.len();
    raw_cases.push((constant_then_deep, constant_then_deep_len));
    raw_cases.push((duplicate_then_deep, duplicate_then_deep_len));
    for (raw, limit) in raw_cases {
        let hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
        cases.push(Value::object(vec![
            ("kind", Value::string("json_object")),
            ("hex", Value::string(hex)),
            ("limit", Value::integer(limit as i128)),
        ]));
    }
    for (candidate, limit) in [
        (Value::string("A"), 1),
        (Value::string(" "), 1),
        (Value::string(""), 160),
        (Value::string("a\u{7f}"), 160),
        (Value::string("é"), 160),
        (Value::string("abc"), 2),
        (Value::integer(1), 160),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("text")),
            ("value", candidate),
            ("limit", Value::integer(limit)),
        ]));
    }
    for (candidate, minimum, maximum) in [
        (Value::integer(0), 0, 10),
        (Value::integer(10), 0, 10),
        (Value::integer(11), 0, 10),
        (Value::integer(-1), -1, 1),
        (Value::Bool(true), 0, 10),
        (Value::Float(1.0), 0, 10),
        (Value::integer(1), 2, 0),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("integer")),
            ("value", candidate),
            ("minimum", Value::integer(minimum)),
            ("maximum", Value::integer(maximum)),
        ]));
    }
    let label_cases = |sweep: u64| {
        let mut rng = XorShift64Star::new(0x5445_4c45_4d45_5452 ^ sweep);
        (0..96).map(move |_| {
            Value::object(vec![
                ("kind", Value::string("metadata_label")),
                ("value", Value::string(soup(&mut rng, 5))),
                ("limit", Value::integer((rng.below(12) + 1) as i128)),
            ])
        })
    };
    cases.extend(label_cases(0));
    for candidate in [
        Value::integer(0),
        Value::integer(100),
        Value::Float(-0.0),
        Value::Float(1.5),
        Value::Float(f64::NAN),
        Value::Float(f64::INFINITY),
        Value::Bool(false),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("finite_number")),
            ("value", candidate),
            ("minimum", Value::Float(0.0)),
            ("maximum", Value::Float(100.0)),
        ]));
    }
    if let Some(sweep) = sweep_seed() {
        cases.extend(age_cases(sweep));
        cases.extend(label_cases(sweep));
    }
    assert_parity!(cases, |case: &Value| {
        let kind = case.get("kind").and_then(Value::as_str).expect("case kind");
        let ok = |value| Value::object(vec![("ok", value)]);
        let error = |TelemetryError(code)| Value::object(vec![("error", Value::string(code))]);
        let number = |value: &Value| match value {
            Value::Float(number) => *number,
            Value::Integer(lexeme) => lexeme.parse::<f64>().expect("number"),
            _ => panic!("numeric case field"),
        };
        match kind {
            "finite" => ok(Value::Bool(finite(case.get("value").expect("value")))),
            "age" => ok(age(
                case.get("value").expect("value"),
                number(case.get("now").expect("now")),
            )
            .map_or(Value::Null, Value::Float)),
            "json_object" => {
                let Some(hex) = case.get("hex").expect("hex").as_str() else {
                    panic!("hex text")
                };
                let raw: Vec<u8> = (0..hex.len())
                    .step_by(2)
                    .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("hex byte"))
                    .collect();
                let limit = match case.get("limit") {
                    Some(Value::Integer(lexeme)) => lexeme.parse::<usize>().expect("limit"),
                    _ => panic!("limit integer"),
                };
                match json_object(&raw, limit) {
                    Ok(value) => ok(value),
                    Err(found) => error(found),
                }
            }
            "text" => {
                let limit = match case.get("limit") {
                    Some(Value::Integer(lexeme)) => lexeme.parse::<usize>().expect("limit"),
                    _ => panic!("limit integer"),
                };
                ok(text(case.get("value"), limit).map_or(Value::Null, Value::string))
            }
            "integer" => {
                let bound = |key| match case.get(key) {
                    Some(Value::Integer(lexeme)) => lexeme.parse::<i128>().expect("bound"),
                    _ => panic!("integer bound"),
                };
                ok(
                    integer(case.get("value"), bound("minimum"), bound("maximum"))
                        .map_or(Value::Null, Value::integer),
                )
            }
            "metadata_label" => {
                let limit = match case.get("limit") {
                    Some(Value::Integer(lexeme)) => lexeme.parse::<usize>().expect("limit"),
                    _ => panic!("limit integer"),
                };
                ok(metadata_label(case.get("value"), limit).map_or(Value::Null, Value::string))
            }
            "finite_number" => ok(finite_number(
                case.get("value").expect("value"),
                number(case.get("minimum").expect("minimum")),
                number(case.get("maximum").expect("maximum")),
            )
            .map_or(Value::Null, Value::Float)),
            _ => panic!("unexpected records kind"),
        }
    });
}

#[test]
// telemetry_inventory.py: def _parse_lms_server_status(value: Any) -> dict[str, Any]
fn inventory_matches_python() {
    python_version::require_python();
    let mut cases = vec![
        value!(r#"{"kind":"parse_status","value":[]}"#),
        value!(r#"{"kind":"parse_status","value":null}"#),
        value!(r#"{"kind":"parse_status","value":{"port":1}}"#),
        value!(r#"{"kind":"parse_status","value":{"port":65535,"running":true}}"#),
        value!(r#"{"kind":"parse_status","value":{"port":0}}"#),
        value!(r#"{"kind":"parse_status","value":{"port":true}}"#),
        value!(r#"{"kind":"parse_status","value":{"port":1234,"running":1}}"#),
        value!(r#"{"kind":"endpoint","env":null,"status":null}"#),
        value!(r#"{"kind":"endpoint","env":"4321","status":{"port":9999}}"#),
        value!(r#"{"kind":"endpoint","env":"","status":{"port":9999}}"#),
        value!(r#"{"kind":"endpoint","env":"0655","status":null}"#),
        value!(r#"{"kind":"endpoint","env":null,"status":{"port":7654,"running":false}}"#),
        value!(
            r#"{"kind":"route","port":1234,"status":{"port":1234,"running":true},"listener":[12,"lmstudio","/app"]}"#
        ),
        value!(
            r#"{"kind":"route","port":1234,"status":{"port":1234,"running":false},"listener":[12,"lmstudio","/app"]}"#
        ),
        value!(
            r#"{"kind":"route","port":1234,"status":{"port":1234,"running":true},"listener":[12,"other","/app"]}"#
        ),
        value!(r#"{"kind":"route","port":1234,"status":null,"listener":null}"#),
        value!(
            r#"{"kind":"metadata","item":{"type":"LLM","publisher":"Acme","architecture":"A/B","quantization":{"name":"Q4_K_M","bits_per_weight":4},"params_string":"7 B","format":"GGUF","capabilities":{"vision":true,"trained_for_tool_use":false,"reasoning":{"allowed_options":["low","bad:option",1,"high"]}},"loaded_instances":[{"id":"instance-1","config":{"context_length":8192,"parallel":2},"remaining_ttl_seconds":30},{"identifier":"instance-2","config":{}}]}}"#
        ),
        value!(r#"{"kind":"metadata","item":{"loaded_instances":[{"id":"dup"},{"id":"dup"}]}}"#),
        value!(r#"{"kind":"metadata","item":{"loaded_instances":[]}}"#),
        value!(
            r#"{"kind":"model_row","id":"m","name":"Model","state":"loaded","loaded":true,"source":"lms-ps","age":0.0,"raw":{"status":"generating","queued":2,"parallel":4,"contextLength":8192,"sizeBytes":10}}"#
        ),
        value!(
            r#"{"kind":"model_row","id":"m","name":"m","state":"loaded","loaded":true,"source":"lms-ps","age":0.0,"raw":{"status":"processingPrompt"}}"#
        ),
        value!(
            r#"{"kind":"model_row","id":"m","name":"m","state":"unloaded","loaded":false,"source":"lmstudio-api","age":null,"raw":{"status":"new-status"}}"#
        ),
        value!(
            r#"{"kind":"parse_api","now":10.0,"payload":{"models":[{"key":"model/a","display_name":"Model A","max_context_length":8192,"size_bytes":100,"loaded_instances":[{"id":"instance-a","config":{"context_length":4096}}]}]}}"#
        ),
        value!(
            r#"{"kind":"parse_api","now":10.0,"payload":{"models":[{"key":"model/a","loaded_instances":[]}]}}"#
        ),
        value!(
            r#"{"kind":"parse_api","now":10.0,"payload":{"models":[{"key":"model/a"},{"key":"model/a"}]}}"#
        ),
        value!(r#"{"kind":"parse_api","now":10.0,"payload":{}}"#),
        value!(
            r#"{"kind":"parse_lms","now":10.0,"payload":{"models":[{"identifier":"instance-a","modelKey":"model/a","displayName":"Model A","status":"idle","queued":0,"parallel":2,"contextLength":4096,"sizeBytes":100}]}}"#
        ),
        value!(
            r#"{"kind":"parse_lms","now":10.0,"payload":{"models":[{"identifier":"bad key","modelKey":"model/a"}]}}"#
        ),
        value!(
            r#"{"kind":"merge","isolate":true,"api":{"models":[{"id":"catalog","loaded_instances":[]}]},"cli":{"models":[{"identifier":"other"}]}}"#
        ),
        value!(
            r#"{"kind":"merge","isolate":false,"api":{"models":[{"key":"model/a","display_name":"Model A","max_context_length":8192,"size_bytes":100,"loaded_instances":[{"id":"instance-a","config":{"context_length":4096}}]}]},"cli":{"models":[{"identifier":"instance-a","modelKey":"model/a","status":"generating"}]}}"#
        ),
        value!(
            r#"{"kind":"merge","isolate":true,"api":{"models":[{"key":"same","loaded_instances":[{"id":"api-instance"}]}]},"cli":{"models":[{"identifier":"same","modelKey":"other","status":"idle"}]}}"#
        ),
        value!(
            r#"{"kind":"merge","isolate":true,"api":{"models":[{"key":"m","loaded_instances":[{"id":"i1"}]}]},"cli":{"models":[{"identifier":"i2","modelKey":"m"}]}}"#
        ),
        value!(
            r#"{"kind":"merge","isolate":true,"api":{"models":[{"key":"m","loaded_instances":[{"id":"i1"},{"id":"i2"}]}]},"cli":{"models":[{"identifier":"i1","modelKey":"m"}]}}"#
        ),
        value!(
            r#"{"kind":"merge","isolate":true,"api":{"models":[{"key":"m","loaded_instances":[{"id":"other"}]}]},"cli":{"models":[{"identifier":"m","modelKey":"m"}]}}"#
        ),
        value!(
            r#"{"kind":"merge","isolate":true,"api":{"models":[{"key":"m","loaded_instances":[{"id":"i1"}]},{"key":"other","loaded_instances":[{"id":"z"}]}]},"cli":{"models":[{"identifier":"other","modelKey":"m"},{"identifier":"i2","modelKey":"m"}]}}"#
        ),
        value!(
            r#"{"kind":"merge","isolate":false,"api":{"models":[{"key":"m","loaded_instances":[{"id":"i1"}]}]},"cli":{"models":[{"identifier":"i2","modelKey":"m"}]}}"#
        ),
        value!(
            r#"{"kind":"flag","count":256,"sources":[{"id":"lmstudio-api","state":"live"},{"id":"other","state":"live"}]}"#
        ),
        value!(
            r#"{"kind":"flag","count":257,"sources":[{"id":"lmstudio-api","state":"live"},{"id":"lms-ps","state":"recorded"}]}"#
        ),
        value!(
            r#"{"kind":"complete","sources":[{"id":"lmstudio-api","state":"live","route":"direct"}],"models":{},"count":null}"#
        ),
        value!(
            r#"{"kind":"complete","sources":[{"id":"lmstudio-api","state":"live","route":"unknown"}],"models":{},"count":null}"#
        ),
        value!(
            r#"{"kind":"complete","sources":[{"id":"lms-ps","state":"live"}],"models":{"m":{"loaded":true}},"count":null}"#
        ),
        value!(
            r#"{"kind":"complete","sources":[{"id":"lms-ps","state":"live"}],"models":{"m":{"loaded":null}},"count":null}"#
        ),
        value!(
            r#"{"kind":"complete","sources":[{"id":"lms-ps","state":"live"}],"models":{},"count":257}"#
        ),
    ];
    let entries = (0..257)
        .map(|index| Value::object(vec![("key", Value::string(format!("model-{index}")))]))
        .collect();
    cases.push(Value::object(vec![
        ("kind", Value::string("parse_api")),
        ("now", Value::Float(0.0)),
        (
            "payload",
            Value::object(vec![("models", Value::Array(entries))]),
        ),
    ]));
    let case1 = value!(
        r#"{"kind":"merge","isolate":true,"api":{"models":[{"key":"m","loaded_instances":[{"id":"i1"}]}]},"cli":{"models":[{"identifier":"i2","modelKey":"m"}]}}"#
    );
    let python_case1 = run_oracle!(std::slice::from_ref(&case1));
    let complete = python_case1
        .first()
        .and_then(|row| row.get("ok"))
        .and_then(|ok| ok.get("models"))
        .and_then(|models| models.get("i2"))
        .and_then(|row| row.get("inventoryComplete"));
    assert!(
        complete == Some(&Value::Bool(false)),
        "case 1 python models[i2][inventoryComplete] must be exactly false, got {complete:?}"
    );
    assert_parity!(cases, |case: &Value| {
        let kind = case.get("kind").and_then(Value::as_str).expect("case kind");
        let ok = |value| Value::object(vec![("ok", value)]);
        let error = |TelemetryError(code)| Value::object(vec![("error", Value::string(code))]);
        let number = |value: &Value| match value {
            Value::Float(number) => *number,
            Value::Integer(lexeme) => lexeme.parse::<f64>().expect("number"),
            _ => panic!("numeric case field"),
        };
        match kind {
            "parse_status" => match parse_lms_server_status(case.get("value").expect("value")) {
                Ok(value) => ok(value),
                Err(found) => error(found),
            },
            "endpoint" => {
                let raw = match case.get("env") {
                    Some(Value::Null) => None,
                    Some(Value::String(raw)) => Some(raw.as_str().expect("UTF-8 environment")),
                    _ => panic!("environment value"),
                };
                let status = match case.get("status") {
                    Some(Value::Null) => None,
                    Some(status) => Some(status),
                    None => panic!("status"),
                };
                match native_api_endpoint(raw, status) {
                    Ok(value) => ok(value),
                    Err(found) => error(found),
                }
            }
            "route" => {
                let port = match case.get("port") {
                    Some(Value::Integer(lexeme)) => lexeme.parse::<i128>().expect("port"),
                    _ => panic!("port integer"),
                };
                let status = match case.get("status") {
                    Some(Value::Null) => None,
                    Some(status) => Some(status),
                    None => panic!("status"),
                };
                let listener = match case.get("listener") {
                    Some(Value::Null) => None,
                    Some(listener) => Some(listener),
                    None => panic!("listener"),
                };
                let (route, detail) = lmstudio_route(port, status, listener);
                ok(Value::Array(vec![
                    Value::string(route),
                    Value::string(detail),
                ]))
            }
            "metadata" => ok(api_model_metadata(case.get("item").expect("item"))),
            "model_row" => {
                let string = |key| match case.get(key) {
                    Some(Value::String(value)) => value.as_str().expect("fixture value"),
                    _ => panic!("string field"),
                };
                let loaded = match case.get("loaded") {
                    Some(Value::Bool(value)) => Some(*value),
                    Some(Value::Null) => None,
                    _ => panic!("loaded field"),
                };
                let age = match case.get("age") {
                    Some(Value::Null) => None,
                    Some(value) => Some(number(value)),
                    None => panic!("age field"),
                };
                ok(model_row(
                    string("id"),
                    string("name"),
                    string("state"),
                    loaded,
                    string("source"),
                    age,
                    case.get("raw"),
                ))
            }
            "parse_api" | "parse_lms" => {
                let result = if kind == "parse_api" {
                    parse_api(
                        case.get("payload").expect("payload"),
                        number(case.get("now").expect("now")),
                    )
                } else {
                    parse_lms(
                        case.get("payload").expect("payload"),
                        number(case.get("now").expect("now")),
                    )
                };
                match result {
                    Ok(value) => ok(value),
                    Err(found) => error(found),
                }
            }
            "merge" => {
                let api = parse_api(case.get("api").expect("api"), 0.0).expect("valid api");
                let Value::Array(api) = &api else {
                    panic!("api rows")
                };
                let mut models = Value::Object(Vec::new());
                for row in api {
                    let Some(Value::String(identifier)) = row.get("id") else {
                        panic!("api id")
                    };
                    models.set(identifier, row.clone());
                }
                let mut cli = parse_lms(case.get("cli").expect("cli"), 0.0).expect("valid cli");
                let isolate = case.get("isolate") == Some(&Value::Bool(true));
                match merge_cli_rows(&mut models, &mut cli, isolate) {
                    Ok(collisions) => ok(Value::object(vec![
                        ("models", models),
                        ("cli", cli),
                        ("collisions", collisions),
                    ])),
                    Err(found) => error(found),
                }
            }
            "flag" => {
                let count = match case.get("count") {
                    Some(Value::Integer(lexeme)) => lexeme.parse::<usize>().expect("count"),
                    _ => panic!("count integer"),
                };
                let mut models = Value::Object(
                    (0..count)
                        .map(|index| (index.to_string().into(), Value::Object(Vec::new())))
                        .collect(),
                );
                let mut sources = case.get("sources").expect("sources").clone();
                flag_oversized_inventory(&mut sources, &models);
                models = Value::Null;
                drop(models);
                ok(Value::object(vec![("sources", sources)]))
            }
            "complete" => {
                let mut sources = case.get("sources").expect("sources").clone();
                let models = match case.get("count") {
                    Some(Value::Integer(lexeme)) => {
                        let count = lexeme.parse::<usize>().expect("count");
                        Value::Object(
                            (0..count)
                                .map(|index| {
                                    (
                                        index.to_string().into(),
                                        Value::object(vec![("loaded", Value::Bool(true))]),
                                    )
                                })
                                .collect(),
                        )
                    }
                    Some(Value::Null) => case.get("models").expect("models").clone(),
                    _ => panic!("count"),
                };
                let complete = inventory_complete(&mut sources, &models);
                ok(Value::object(vec![
                    ("sources", sources),
                    ("complete", Value::Bool(complete)),
                ]))
            }
            _ => panic!("unexpected inventory kind"),
        }
    });
}

#[test]
// telemetry.py: def _valid_active_route(active: dict[str, Any], *, per_run: bool = False) -> tuple[str, float, float] | None
fn telemetry_logic_matches_python() {
    python_version::require_python();
    let digest = "a".repeat(64);
    let started = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("runId", Value::string("run-1")),
        ("inputSha256", Value::string(digest.clone())),
        ("stage", Value::string("started")),
        ("checkpoint", Value::Null),
        ("startedUnix", Value::Float(100.0)),
    ]);
    let mut checkpointed = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("runId", Value::string("run-2")),
        ("inputSha256", Value::string(digest.clone())),
        ("stage", Value::string("backend")),
        (
            "checkpoint",
            Value::object(vec![
                ("schemaVersion", Value::integer(1)),
                ("runId", Value::string("run-2")),
                ("inputSha256", Value::string(digest.clone())),
                ("sequence", Value::integer(1)),
                ("stage", Value::string("backend")),
                ("evidence", Value::Object(Vec::new())),
                ("recordedUnix", Value::Float(101.5)),
            ]),
        ),
        ("startedUnix", Value::Float(100.0)),
        ("sequence", Value::integer(1)),
    ]);
    let mut per_run = started.clone();
    per_run.set(
        "runLock",
        Value::object(vec![("dev", Value::integer(0)), ("ino", Value::integer(9))]),
    );
    let mut invalid = started.clone();
    invalid.set("extra", Value::Bool(true));
    let mut invalid_sequence = checkpointed.clone();
    invalid_sequence.set("sequence", Value::integer(0));
    checkpointed.set("unused", Value::Null);
    let Value::Object(pairs) = &mut checkpointed else {
        unreachable!("checkpoint object")
    };
    pairs.retain(|(key, _)| key != "unused");
    let mut cases = vec![
        Value::object(vec![
            ("kind", Value::string("valid_active")),
            ("active", started),
            ("per_run", Value::Bool(false)),
        ]),
        Value::object(vec![
            ("kind", Value::string("valid_active")),
            ("active", checkpointed),
            ("per_run", Value::Bool(false)),
        ]),
        Value::object(vec![
            ("kind", Value::string("valid_active")),
            ("active", per_run),
            ("per_run", Value::Bool(true)),
        ]),
        Value::object(vec![
            ("kind", Value::string("valid_active")),
            ("active", invalid),
            ("per_run", Value::Bool(false)),
        ]),
        Value::object(vec![
            ("kind", Value::string("valid_active")),
            ("active", invalid_sequence),
            ("per_run", Value::Bool(false)),
        ]),
        value!(
            r#"{"kind":"parse_lsof","text":"p12\nf3\nau\n/one\nn/two\npbad\nn/no\np٣\nar\nn/three\n"}"#
        ),
        value!(r#"{"kind":"parse_lsof","text":"n/no-pid\np001\naname\nn\u2028nnext"}"#),
        value!(r#"{"kind":"parse_lsof","text":"p²\nn/non-decimal-digit"}"#),
        value!(
            r#"{"kind":"router_argv","script":"/x/pipeline_router.py","args":["python3","-I","-B","/x/pipeline_router.py","work"]}"#
        ),
        value!(
            r#"{"kind":"router_argv","script":"/x/pipeline_router.py","args":["python3.9","-I","-B","/x/pipeline_router.py","work"]}"#
        ),
        value!(
            r#"{"kind":"router_argv","script":"/x/pipeline_router.py","args":["/Library/Frameworks/Python.framework/Versions/3.14/Resources/Python.app/Contents/MacOS/Python","-I","-B","/x/pipeline_router.py","feedback"]}"#
        ),
        value!(
            r#"{"kind":"router_argv","script":"/x/pipeline_router.py","args":["python3","-B","-I","/x/pipeline_router.py","work"]}"#
        ),
        value!(r#"{"kind":"afm_source","afm":{"state":"executable"}}"#),
        value!(r#"{"kind":"afm_source","afm":{"state":"missing"}}"#),
        value!(
            r#"{"kind":"windows_feed","peers":[{"source":{"platform":"mac","state":"live"},"feed":{"x":1}},{"source":{"platform":"windows","state":"recorded"},"feed":{}},{"source":{"platform":"windows","state":"live"},"feed":{"model":"m"}}]}"#
        ),
        value!(
            r#"{"kind":"windows_feed","peers":[{"source":{"platform":"windows","state":"error"},"feed":{"x":1}}]}"#
        ),
        value!(
            r#"{"kind":"windows_feed","peers":[{"source":{"platform":"mac","state":"live"}},{"source":{"platform":"windows","state":"live"}},{"source":{"platform":"windows","state":"recorded"},"feed":{"model":"next"}}]}"#
        ),
    ];
    cases.push(Value::object(vec![
        ("kind", Value::string("parse_lsof")),
        (
            "text",
            Value::string(format!(
                "p{}\nn/over-limit",
                "9".repeat(json::INT_MAX_STR_DIGITS + 1)
            )),
        ),
    ]));
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        let mut rng = XorShift64Star::new(0x4c53_4f46_5041_5249 ^ sweep);
        for _ in 0..64 {
            let listing = format!(
                "{}\np{}\na{}\nn{}\n",
                soup(&mut rng, 3),
                rng.below(100_000),
                soup(&mut rng, 2),
                soup(&mut rng, 3)
            );
            cases.push(Value::object(vec![
                ("kind", Value::string("parse_lsof")),
                ("text", Value::string(listing)),
            ]));
        }
    }
    assert_parity!(cases, |case: &Value| {
        let kind = case.get("kind").and_then(Value::as_str).expect("case kind");
        let ok = |value| Value::object(vec![("ok", value)]);
        match kind {
            "valid_active" => {
                let per_run = case.get("per_run") == Some(&Value::Bool(true));
                ok(
                    valid_active_route(case.get("active").expect("active"), per_run).map_or(
                        Value::Null,
                        |(run_id, started, recorded)| {
                            Value::Array(vec![
                                Value::string(run_id),
                                Value::Float(started),
                                Value::Float(recorded),
                            ])
                        },
                    ),
                )
            }
            "parse_lsof" => {
                let Some(listing) = case.get("text").and_then(Value::as_str) else {
                    panic!("listing text")
                };
                match parse_lsof(listing) {
                    Ok(value) => ok(value),
                    Err(TelemetryError(code)) => {
                        Value::object(vec![("error", Value::string(code))])
                    }
                }
            }
            "router_argv" => {
                let Some(Value::Array(values)) = case.get("args") else {
                    panic!("argv")
                };
                let args: Vec<String> = values
                    .iter()
                    .map(|value| value.as_str().expect("argv text").to_owned())
                    .collect();
                let Some(script) = case.get("script").and_then(Value::as_str) else {
                    panic!("script")
                };
                ok(Value::Bool(router_work_argv(&args, script)))
            }
            "afm_source" => ok(afm_source(case.get("afm").expect("afm"))),
            "windows_feed" => {
                ok(windows_live_feed(case.get("peers").expect("peers")).unwrap_or(Value::Null))
            }
            _ => panic!("unexpected telemetry kind"),
        }
    });
}

#[test]
// telemetry_inventory.py: def _merge_cli_rows(models_by_id, cli_rows, *, isolate_collisions=False)
fn duplicate_model_key_uses_last_api_row() {
    let case = value!(
        r#"{"kind":"duplicate_key","models":{
            "z":{"id":"z","name":"z","source":"lmstudio-api","modelKey":"K","ageSeconds":0,"context":111,"sizeBytes":null,"metadata":null},
            "b":{"id":"b","name":"b","source":"lmstudio-api","modelKey":"K","ageSeconds":0,"context":222,"sizeBytes":null,"metadata":null}
        },"cli":{"models":[{"identifier":"inst","modelKey":"K"}]}}"#
    );
    assert_parity!(vec![case; 64], |case: &Value| {
        let mut models = case.get("models").unwrap().clone();
        let mut cli = parse_lms(case.get("cli").unwrap(), 0.0).unwrap();
        merge_cli_rows(&mut models, &mut cli, false).unwrap();
        Value::object(vec![("ok", models.get("inst").unwrap().clone())])
    });
}
