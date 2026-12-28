use super::*;

#[test]
fn csv_identifiers_stay_text() {
    let mut oracle = Oracle::new();
    let path = oracle.home.join("items.csv");
    fs::write(
        &path,
        "run_id,model,benchmark,item_id,inference_id,scorer_id,epoch,correct,machine\n\
         123,1e3,7,42,true,strict_choice,2,False,null\n",
    )
    .unwrap();
    let paths = std::slice::from_ref(&path);
    let data = e::ingest(paths, None, false).unwrap();
    let item = &array(at(&data, "items"))[0];
    assert_eq!(at(item, "item_id"), &s("42"));
    assert_eq!(at(item, "correct"), &Value::Bool(false));
    assert_eq!(at(item, "machine"), &Value::Null);
    check_ingest(&mut oracle, paths, None, false);
    oracle.finish(&[("ingest", 1)]);
}

#[test]
fn extra_score_run_conditions() {
    let mut oracle = Oracle::new();
    let path = oracle.home.join("scores.json");
    let first = parse(
        r#"{"run_id":"r","model":"m","benchmark":"A","raw_score":0.8,"host":"Mac","hardware_profile_id":"h","settings":{"temperature":0.1}}"#,
    );
    let second = parse(
        r#"{"run_id":"r","model_id":"m","benchmark":"B","raw_score":0.4,"machine":"mac","temperature":"0.10"}"#,
    );
    let unknown = parse(r#"{"run_id":"r","model":"m","benchmark":"C","raw_score":0.5}"#);
    for (key, value) in [
        ("machine", s("pc")),
        ("model_id", s("other")),
        ("temperature", s("0.7")),
        ("hardware_profile_id", s("other")),
        ("machine", s("MAC")),
    ] {
        let mut other = second.clone();
        other.set(key, value.clone());
        let mut rows = [first.clone(), other];
        for _ in 0..2 {
            let doc = Value::Array(vec![unknown.clone(), rows[0].clone(), rows[1].clone()]);
            let result = e::ingest_documents(&[(&path, &doc)], None, false);
            assert_eq!(result.is_ok(), value == s("MAC"), "{key}");
            if let Ok(dataset) = result {
                let run = &array(at(&dataset, "runs"))[0];
                assert_eq!(at(run, "machine"), &s("mac"));
                assert_eq!(at(run, "hardware_profile_id"), &s("h"));
                assert_eq!(at(at(run, "settings"), "temperature"), &Value::Float(0.1));
            }
            save(&path, &doc);
            check_ingest(&mut oracle, std::slice::from_ref(&path), None, false);
            rows.reverse();
        }
    }
    oracle.finish(&[("ingest", 10)]);
}

#[test]
fn extra_score_setting_encodings() {
    let mut oracle = Oracle::new();
    let path = oracle.home.join("scores.json");
    let first = parse(
        r#"{"model":"m","benchmark":"A","raw_score":0.8,"settings":{"stop":["END"],"reasoning_budget":8}}"#,
    );
    let second = parse(
        r#"{"model_id":"m","benchmark":"B","raw_score":0.4,"stop":"END","reasoning_budget":"8"}"#,
    );
    for (key, value, joins) in [
        ("stop", s("END"), true),
        ("stop", s("OTHER"), false),
        ("reasoning_budget", s("9"), false),
    ] {
        let mut other = second.clone();
        other.set(key, value);
        let mut rows = vec![first.clone(), other];
        for _ in 0..2 {
            let doc = Value::Array(rows.clone());
            let result = e::ingest_documents(&[(&path, &doc)], None, false);
            if joins {
                let data = result.unwrap();
                let settings = at(&array(at(&data, "runs"))[0], "settings");
                assert_eq!(at(settings, "stop"), &Value::Array(vec![s("END")]));
                assert_eq!(at(settings, "reasoning_budget"), &Value::Float(8.0));
            } else {
                assert_eq!(
                    result.unwrap_err().message,
                    format!("extra-score {key} conflict; use distinct run IDs")
                );
            }
            save(&path, &doc);
            check_ingest(&mut oracle, std::slice::from_ref(&path), None, false);
            rows.reverse();
        }
    }
    oracle.finish(&[("ingest", 6)]);
}

#[test]
// eci_tuning.py: def decode_cell(value)
fn csv_cell_recursion() {
    let mut oracle = Oracle::new();
    let path = oracle.home.join("cell.csv");
    for cell in [
        "[invalid]".to_owned(),
        "9".repeat(4301),
        "[".repeat(10000) + &"]".repeat(10000),
        r#"{"k":"#.repeat(10000) + "0" + &"}".repeat(10000),
    ] {
        let raw = s(&cell);
        oracle.check("decode_cell", vec![raw.clone()], e::decode_cell(&raw));
        let field = if cell.contains('"') {
            format!("\"{}\"", cell.replace('"', "\"\""))
        } else {
            cell
        };
        fs::write(&path, format!("v\n{field}\n")).unwrap();
        oracle.check("load", vec![path_value(&path)], e::load(&path));
        cli(&mut oracle, &["validate", path.to_str().unwrap()], 80);
    }
    oracle.finish(&[("decode_cell", 4), ("load", 4), ("main", 4)]);
}

#[test]
// eci_tuning.py: def load(path)
fn csv_header_decode_order() {
    let mut oracle = Oracle::new();
    let path = oracle.home.join("header.csv");
    let cases = [
        ("a,a\n", 0, &b"\xff"[..]),
        ("a,a\n", 2_000_000, b"\xff"),
        ("a,a\r", 8192, b"\xff"),
        ("a,a\n", 8187, b"\xc3"),
        ("a,b\n", 8192, b"\xff"),
        ("a,b\n", 8187, "é,2\r\n".as_bytes()),
        ("", 0, b""),
        ("a,b\n", 131072, b",2\n"),
        ("a,b\n", 8187, b"\xf0\x9f"),
        ("a,b\n", 8187, b"\r1,2\r"),
        ("a,b\n", 8187, b"\n1,2\n"),
        ("a,b\n", 8187, b"\r\n1,2\r\n"),
        ("a,b\n", 8188, b"\r1,2"),
        ("a,b\n", 8188, b"\n1,2"),
        ("a,b\n", 8188, b"\r\n1,2"),
        ("a,b\n\"", 8186, b"\r\nxx\",2\n"),
        ("a,a,", 8187, b"\r\xff"),
        ("a,a,", 8187, b"\n\xff"),
        ("a,a,", 8187, b"\r\n\xff"),
    ];
    for (header, size, tail) in cases {
        let mut bytes = header.as_bytes().to_vec();
        bytes.resize(bytes.len() + size, b'x');
        bytes.extend_from_slice(tail);
        fs::write(&path, bytes).unwrap();
        oracle.check("load", vec![path_value(&path)], e::load(&path));
        cli(&mut oracle, &["validate", path.to_str().unwrap()], 80);
    }
    fs::write(&path, format!("a,b\n{},2\n", "x".repeat(2_000_000))).unwrap();
    oracle.check("load", vec![path_value(&path)], e::load(&path));
    let pipe = oracle.home.join("pipe.csv");
    assert!(Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap()
        .success());
    let data = "a,b\r\n1,\"é\r\nx\"\r2,true\n";
    let rows = std::thread::scope(|scope| {
        scope.spawn(|| fs::write(&pipe, data).unwrap());
        e::load(&pipe)
    });
    oracle.check("load_fifo", vec![path_value(&pipe), s(data)], rows);
    oracle.finish(&[
        ("load", cases.len() + 1),
        ("main", cases.len()),
        ("load_fifo", 1),
    ]);
}

#[test]
// eci_tuning.py: def decode_cell(value)
fn cells_and_documents() {
    let mut oracle = Oracle::new();
    let mut rng = rng(3);
    let fixed = [
        "",
        "True",
        "nOnE",
        " null ",
        "fAlSe",
        "TRUE ",
        "0.5",
        "1e900",
        "-0",
        "[]",
        "{}",
        "{\"k\":0,\"k\":1}",
        "not JSON",
        "NaN",
        "\"hi\"",
    ];
    let csv = oracle.home.join("table.csv");
    for i in 0..fixed.len() + cases() {
        let raw = fixed
            .get(i)
            .map_or_else(|| soup(&mut rng, 12), |v| (*v).to_owned());
        let value = match i {
            j if j >= fixed.len() && j % 6 == 0 => num(i),
            j if j >= fixed.len() && j % 6 == 1 => Value::Array(vec![s(&raw)]),
            _ => s(&raw),
        };
        oracle.check("decode_cell", vec![value.clone()], e::decode_cell(&value));
        let escaped = raw.replace('"', "\"\"");
        fs::write(
            &csv,
            format!("a,b,c\r\n1,\"{escaped}\",None\r\n\r\n0,true\r\n"),
        )
        .unwrap();
        oracle.check("load", vec![path_value(&csv)], e::load(&csv));
    }
    let documents: &[(&str, &[u8])] = &[
        ("a.csv", b""),
        (
            "a.csv",
            "\u{d7ff}\u{10ffff},y\n\u{d7ff}\u{10ffff},\"\"\"\\udfff\"\"\"\n".as_bytes(),
        ),
        ("a.csv", b"a,a\r\n1,2"),
        ("a.csv", b"\nrow,2\n"),
        ("a.csv", b"a,b\r1,\"x\nlong\"\r2,3,4,5\n"),
        ("a.csv", b"a\n\"z\"w\n\"open"),
        ("a.jsonl", b"\r\n1\r2\n\t\n3"),
        ("a.jsonl", "\u{a0}\u{2028}true\u{85}null".as_bytes()),
        ("a.jsonl", br#"{"k":true,"k":false}"#),
        ("a.json", b"{\"x\":1,\"x\":2}"),
        ("a.json", b"\xef\xbb\xbf{}"),
        ("a.json", b"\xff"),
        ("a.json", b"{\r\"n\":\r}"),
        ("a.json", b"[2,]"),
        ("a.json", br#"{"x":NaN}"#),
        ("a.jsonl", b"{}\n[{}]\n{"),
        ("a", b"1 2"),
    ];
    for &(name, contents) in documents {
        let path = oracle.home.join(name);
        fs::write(&path, contents).unwrap();
        oracle.check("load", vec![path_value(&path)], e::load(&path));
    }
    for path in [oracle.home.clone(), oracle.home.join("absent.json")] {
        oracle.check("load", vec![path_value(&path)], e::load(&path));
    }
    for (file, contents) in [
        ("int.json", "1".repeat(4301)),
        ("long.csv", format!("x\n{}", "a".repeat(131073))),
    ] {
        let path = oracle.home.join(file);
        fs::write(&path, contents).unwrap();
        oracle.check("load", vec![path_value(&path)], e::load(&path));
    }
    oracle.finish(&[
        ("decode_cell", fixed.len() + cases()),
        ("load", fixed.len() + cases() + documents.len() + 4),
    ]);
}

#[test]
// eci_tuning.py: def rejected_entry(entry)
fn rejection_privacy() {
    let mut oracle = Oracle::new();
    let mut rng = rng(4);
    let n = cases() + 12;
    for i in 0..n {
        let id = match i % 6 {
            0 => Value::Null,
            1 => s("a".repeat(64)),
            2 => s("A".repeat(64)),
            3 => s("1".repeat(63)),
            4 => num(13),
            _ => s(soup(&mut rng, 5)),
        };
        let message = match i {
            0 => String::new(),
            1 => "é".repeat(200),
            2 => "a".repeat(201),
            3 => "x\u{1f}y".into(),
            4..=11 => "private input text".into(),
            _ => soup(&mut rng, 8),
        };
        let mut entry = Value::object(vec![("reason", s(&message)), ("record_id", id)]);
        if i % 11 == 9 {
            entry.set("hidden", Value::Null);
        }
        if i % 11 == 10 {
            entry = without(&entry, "record_id");
        }
        if i % 11 == 8 {
            entry = Value::Bool(true);
        }
        oracle.check(
            "fast_record_id",
            vec![entry.clone()],
            Ok(e::fast_record_id(&entry)),
        );
        let class = [
            "ValidationError",
            "ValueError",
            "TypeError",
            "KeyError",
            "AttributeError",
            "ValidationError",
        ][i % 6];
        let fast = i % 6 == 0;
        let error = if fast {
            agiw_orchestrator_mcp::eci_fast_check::ValidationError::new(&message).into()
        } else {
            e::Error::new(class, &message)
        };
        oracle.check(
            "rejection_reason",
            vec![s(class), s(&message), Value::Bool(fast)],
            Ok(s(e::rejection_reason(&error))),
        );
        oracle.check(
            "rejected_entry",
            vec![entry.clone()],
            e::rejected_entry(&entry),
        );
    }
    oracle.finish(&[
        ("fast_record_id", n),
        ("rejection_reason", n),
        ("rejected_entry", n),
    ]);
}

#[test]
// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn aggregation_and_conflicts() {
    let mut oracle = Oracle::new();
    let mut rng = rng(5);
    let file = oracle.home.join("source.json");
    let run = parse(
        r#"{"model":"M","run_id":"R","settings":{"temperature":1,"stop":["z"]},"protocol":"p","comparability":"baseline_protocol","machine":"pc"}"#,
    );
    let item = parse(
        r#"{"run_id":"R","model":"M","benchmark":"choice","scorer_id":"strict_choice","item_id":"one","correct":0,"epoch":0}"#,
    );
    let extra = parse(
        r#"{"model_id":"M","raw_score":0.25,"benchmark":"one","n_items":2,"status":"OK","scorer_id":"strict_choice"}"#,
    );
    let n = cases() + 36;
    for i in 0..n {
        let mut other = extra.clone();
        other.set("benchmark", s("two"));
        let mut evidence = item.clone();
        let mut row = run.clone();
        let mut normalized = false;
        let mut hint = None;
        let body = match i {
            0 => Value::Null,
            1 => parse(r#"{"schema_version":1}"#),
            2 => parse(r#"{"schema_version":2,"runs":[],"items":[]}"#),
            3 => parse(r#"{"schema_version":1,"runs":[],"items":[],"fast_checks":{}}"#),
            4 => parse(r#"{"schema_version":1,"runs":[null],"items":[]}"#),
            5 => parse(r#"{"schema_version":1,"runs":[],"items":[],"rejected_fast_checks":0}"#),
            6 => parse(r#"{"schema_version":true,"runs":[],"items":[]}"#),
            7 => {
                normalized = true;
                parse(r#"{"schema_version":true,"runs":[],"items":[]}"#)
            }
            8 => {
                normalized = true;
                parse(r#"{"schema_version":1,"runs":[],"items":[],"as_of":"date"}"#)
            }
            9 => parse(r#"{"results":[{"model_id":"M"}]}"#),
            10 => parse(r#"{"results":[null]}"#),
            11 => parse(r#"{"schema_version":1,"runs":[],"items":[],"fast_checks":[{},null,"x"]}"#),
            12 => Value::Array(vec![extra.clone(), extra.clone()]),
            13 => {
                other.set("protocol", s("p"));
                Value::Array(vec![extra.clone(), other])
            }
            14 => {
                let mut a = extra.clone();
                a.set("protocol", s("p"));
                other.set("protocol", s("q"));
                Value::Array(vec![a, other])
            }
            15 => {
                other.set("scorer_id", s("lenient_v1"));
                hint = Some("baseline_protocol");
                Value::Array(vec![extra.clone(), other])
            }
            16 => Value::Array(vec![run.clone(), run.clone()]),
            17 => {
                row.set("model", s("another"));
                Value::Array(vec![run.clone(), row])
            }
            18 => {
                evidence.set("epoch", Value::Float(-0.0));
                Value::Array(vec![item.clone(), evidence])
            }
            19 => {
                evidence.set("epoch", num(1));
                Value::Array(vec![run.clone(), item.clone(), evidence])
            }
            20 => parse(r#"{"raw_score":0.5,"run_id":[1],"model":"x"}"#),
            21 => parse(
                r#"{"raw_score":0.5,"model":"x","benchmark":"task","settings":{"note":"AGIW_FAST_CHECK"}}"#,
            ),
            22 => parse(
                r#"{"runs":[],"items":[],"schema_version":1,"protocol":"p","metadata":{"protocol_id":"q"}}"#,
            ),
            23 => parse(
                r#"{"runs":[],"items":[],"schema_version":1,"ingested_at":"then","as_of":"now"}"#,
            ),
            24..=32 => {
                let (field, value) = [
                    ("machine", s("mac")),
                    ("protocol_id", s("q")),
                    ("model", s("B")),
                    ("comparability_class", s("published_reference")),
                    ("stop", s("stop")),
                    ("temperature", num(2)),
                    ("scorer_id", s("lenient_v1")),
                    ("benchmark", Value::Null),
                    ("correct", num(2)),
                ][i - 24]
                    .clone();
                evidence.set(field, value);
                Value::Array(vec![row, evidence])
            }
            33 => parse(r#"{"results":null}"#),
            34 => parse(r#"{"schema_version":1,"runs":[],"items":1}"#),
            35 => parse(
                r#"{"schema_version":1,"runs":[],"items":[],"fast_checks":[],"rejected_fast_checks":[{"record_id":"x","reason":"invalid"}]}"#,
            ),
            _ => {
                let field = rng.choice(&[
                    "model",
                    "machine",
                    "status",
                    "scorer_id",
                    "temperature",
                    "epoch",
                    "protocol",
                    "reasoning_budget",
                    "benchmark",
                    "as_of",
                    "component_raw_scores",
                    "partial",
                    "quant",
                    "item_id",
                    "run_id",
                ]);
                let value = rng
                    .choice(&[
                        Value::Null,
                        s(soup(&mut XorShift64Star::new(i as u64), 4)),
                        num(i),
                        Value::Bool(true),
                        s("strict_choice"),
                        s("AGIW_FAST_CHECK"),
                        s("PC"),
                    ])
                    .clone();
                match rng.below(4) {
                    0 => {
                        row.set(field, value);
                        Value::Array(vec![run.clone(), row])
                    }
                    1 => {
                        other.set(field, value);
                        Value::Array(vec![extra.clone(), other])
                    }
                    2 => {
                        evidence.set(field, value);
                        Value::Array(vec![row, evidence])
                    }
                    _ => {
                        normalized = true;
                        evidence.set(field, value);
                        Value::object(vec![
                            ("schema_version", num(1)),
                            ("runs", Value::Array(vec![row])),
                            ("items", Value::Array(vec![evidence])),
                        ])
                    }
                }
            }
        };
        save(&file, &body);
        check_ingest(&mut oracle, std::slice::from_ref(&file), hint, normalized);
    }
    check_ingest(&mut oracle, &[], None, false);
    check_ingest(&mut oracle, &[file], Some("published_reference"), true);
    oracle.finish(&[("ingest", n + 2)]);
}

#[test]
// eci_tuning.py: def decode_cell(value)
fn lone_surrogate_replacement() {
    let mut oracle = Oracle::new();
    let cell = r#""\ud800""#;
    let path = oracle.home.join("surrogate.json");
    fs::write(&path, cell).unwrap();
    for (name, arg, result) in [
        ("decode_cell", s(cell), e::decode_cell(&s(cell)).unwrap()),
        ("load", path_value(&path), e::load(&path).unwrap()),
    ] {
        assert_ne!(result, s("\u{fffd}"));
        assert_eq!(json::dumps(&result, json::DUMPS_COMPACT), cell);
        let mut points = result.as_pystr().unwrap().codepoints();
        let point = points.next().unwrap();
        assert_eq!(point, 0xd800);
        assert_eq!(points.next(), None);
        oracle.check("codepoint", vec![s(name), arg], Ok(num(point as usize)));
    }
    oracle.finish(&[("codepoint", 2)]);
}

#[test]
// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn literal_parent_run_id() {
    let mut oracle = Oracle::new();
    let doc = parse(r#"{"ingested_at":"then","results":[{"model_id":"m","status":"OK"}]}"#);
    for name in [
        "../results.json",
        "a/../results.json",
        "a/./results.json",
        "results.json",
    ] {
        oracle.check(
            "ingest_documents",
            vec![s(name), doc.clone()],
            e::ingest_documents(&[(Path::new(name), &doc)], None, false),
        );
    }
    oracle.finish(&[("ingest_documents", 4)]);
}

#[test]
// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn trailing_dot_run_id() {
    let mut oracle = Oracle::new();
    let doc = parse(
        r#"{"ingested_at":"then","model_id":"m","raw_score":0.5,"benchmark":"task","status":"OK"}"#,
    );
    for name in [
        "score.",
        "score..",
        ".hidden.",
        "...",
        "score.json",
        "..hidden",
        "..",
    ] {
        oracle.check(
            "ingest_documents",
            vec![s(name), doc.clone()],
            e::ingest_documents(&[(Path::new(name), &doc)], None, false),
        );
    }
    oracle.finish(&[("ingest_documents", 7)]);
}

#[test]
// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn surrogate_run_identifiers_and_input_paths() {
    use agiw_orchestrator_mcp::python_str::{fsdecode, fsencode};
    let mut oracle = Oracle::new();
    let mut name = fsdecode(oracle.home.as_os_str()) + "/parent";
    name.push_codepoint(0xdcfe);
    name.push_str("/input");
    name.push_codepoint(0xdcff);
    name.push_str(".json");
    let path = PathBuf::from(fsencode(&name).unwrap());
    oracle.check("load", vec![s(&name)], e::load(&path));
    for doc in [
        parse(r#"{"ingested_at":"then","results":[{"model_id":"m\ud800","status":"OK"}]}"#),
        parse(
            r#"{"ingested_at":"then","model_id":"m\udfff","raw_score":0.5,"benchmark":"b\ud800","status":"OK"}"#,
        ),
        parse(
            r#"{"ingested_at":"then","results":[{"run_id":"r\udcff","model_id":"a"},{"run_id":"r\udcff","model_id":"b"}]}"#,
        ),
        parse(
            r#"{"ingested_at":"then","schema_version":1,"runs":[],"items":[{"run_id":"r\ud800","model":"m","benchmark":"b\ud800","item_id":"i\ud800","scorer_id":"strict_choice"}],"rejected_fast_checks":[{"record_id":null,"reason":"why\ud800"}]}"#,
        ),
    ] {
        oracle.check(
            "ingest_documents",
            vec![s(&name), doc.clone()],
            e::ingest_documents(&[(&path, &doc)], None, false),
        );
    }
    oracle.finish(&[("load", 1), ("ingest_documents", 4)]);
}

#[test]
fn extra_scores_reject_different_models() {
    let doc = parse(
        r#"[{"run_id":"r","model":"A","benchmark":"math","raw_score":0.2},
            {"run_id":"r","model_id":"B","benchmark":"code","raw_score":0.9}]"#,
    );
    let result = e::ingest_documents(&[(Path::new("scores.json"), &doc)], None, false);
    assert_eq!(result.unwrap_err().message, "extra-score model conflict");
}

#[test]
// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn extra_score_classes_are_order_independent() {
    let mut oracle = Oracle::new();
    let path = oracle.home.join("scores.json");
    let strict = parse(
        r#"{"run_id":"r","model":"m","benchmark":"mmlu","raw_score":0.5,"scorer_id":"strict_choice","status":"OK"}"#,
    );
    let lenient = parse(
        r#"{"run_id":"r","model":"m","benchmark":"gsm","raw_score":0.4,"scorer_id":"lenient_v1","status":"OK"}"#,
    );
    for conflict in [true, false] {
        let mut strict = strict.clone();
        if conflict {
            strict.set("comparability_class", s("baseline_protocol"));
        }
        let mut rows = vec![strict.clone(), lenient.clone()];
        for _ in 0..2 {
            let doc = Value::Array(rows.clone());
            fs::write(&path, json::dumps(&doc, json::DUMPS_COMPACT)).unwrap();
            check_ingest(&mut oracle, std::slice::from_ref(&path), None, false);
            let result = e::ingest_documents(&[(&path, &doc)], None, false);
            if conflict {
                assert_eq!(
                    result.unwrap_err().message,
                    "extra-score comparability conflict"
                );
            } else {
                let dataset = result.unwrap();
                let run = &array(at(&dataset, "runs"))[0];
                assert_eq!(at(run, "comparability_class"), &s("pipeline_configured"));
            }
            rows.reverse();
        }
    }
    oracle.finish(&[("ingest", 4)]);
}
