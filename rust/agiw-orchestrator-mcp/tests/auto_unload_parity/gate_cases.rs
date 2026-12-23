use super::*;

// auto_unload.py: def route_problem(snapshot: dict) -> Optional[str]
fn replace(base: &Value, path: &str, value: Value) -> Value {
    let mut copy = base.clone();
    if let Some((key, tail)) = path.split_once('.') {
        copy.set(
            key,
            replace(base.get(key).expect("fixture field"), tail, value),
        );
    } else {
        copy.set(path, value);
    }
    copy
}

// auto_unload.py: def router_problem(pipeline: Any, mode: Any) -> Optional[str]
fn variant(rng: &mut XorShift64Star) -> Value {
    match rng.below(9) {
        0 => Value::Null,
        1 => Value::Bool(rng.below(2) == 0),
        2 => Value::Float(rng.below(4) as f64),
        3 => Value::integer(rng.below(6) as i128 - 2),
        4 => json("{}"),
        5 => json("[null]"),
        6 => Value::string(rng.choice(&[
            "queued",
            "live",
            "watch",
            "critical",
            "idle",
            "failed",
            "processing",
        ])),
        _ => Value::string(soup(rng, 12)),
    }
}

// auto_unload.py: def feed_problem(snapshot: Any, wall: float) -> Optional[str]
fn sample(out: &mut Vec<Value>, snapshot: Value, wall: f64, source: &str) {
    for name in ["feed_problem", "_memory_level"] {
        out.push(Value::Array(vec![
            Value::string(name),
            snapshot.clone(),
            Value::Float(wall),
        ]));
    }
    out.push(Value::Array(vec![
        Value::string("_source_live"),
        snapshot,
        Value::string(source),
    ]));
}

// auto_unload.py: def route_problem(snapshot: dict) -> Optional[str]
fn route(out: &mut Vec<Value>, snapshot: Value) {
    out.push(Value::Array(vec![
        Value::string("router_problem"),
        snapshot.get("pipeline").unwrap_or(&snapshot).clone(),
        snapshot
            .get("onlineCodeMode")
            .cloned()
            .unwrap_or(Value::Null),
    ]));
    out.push(Value::Array(vec![Value::string("route_problem"), snapshot]));
}

// auto_unload.py: def resident_route_pair(rows: Any) -> Optional[tuple[str, str]]
fn llm(id: &str) -> Value {
    let mut row =
        json(r#"{"source":"lms-ps","host":"mac","loaded":true,"metadata":{"type":"llm"}}"#);
    row.set("id", Value::string(id));
    row.set("modelKey", Value::string(id));
    row
}

// auto_unload.py: def route_problem(snapshot: dict) -> Optional[str]
pub(super) fn cases(rng: &mut XorShift64Star, count: usize) -> Vec<Value> {
    let mut out = Vec::new();
    let feed = json(
        r#"{"sampledAt":100,"models":[],"memory":{"level":"tight"},"sources":[null,
        {"id":"mem-guard","state":"down"},{"id":"mem-guard","state":"live"},
        {"id":"lms-ps","state":"live"},{"id":"lmstudio-api","state":"live"}]}"#,
    );
    let quiet = json(
        r#"{"pipeline":{"pendingMarkerObserved":false,"pendingMarkerUnreadable":false,
        "recoveryRequired":false,"status":"idle","pipelines":[{"live":false}]},
        "onlineCodeMode":{"active":false,"runCounts":{"running":0,"queued":0,"unresolved":0}},
        "activity":{"runs":[{}]},"components":[null,{"id":"other","state":"in-use"}]}"#,
    );
    let row = json(
        r#"{"ts":2.0,"attemptTs":1,"model":"A._:/+-","instanceId":"A:2","idleSeconds":0,
        "reason":"idle-tight-memory","memoryLevel":"critical","result":"unconfirmed","message":null,"operationId":"op"}"#,
    );
    let name = |v| Value::Array(vec![Value::string("_names_embedding"), v]);
    let journal = |v| Value::Array(vec![Value::string("_valid_journal_row"), v]);
    let pair = |v| Value::Array(vec![Value::string("resident_route_pair"), v]);

    for value in [
        Value::Null,
        json("{}"),
        json("[]"),
        Value::Bool(true),
        Value::integer(0),
        Value::string("x"),
    ] {
        sample(&mut out, value.clone(), 100.0, "lms-ps");
        route(&mut out, value.clone());
        out.extend([name(value.clone()), journal(value.clone()), pair(value)]);
    }
    out.push(name(json(r#""eMBeddIng\ud800""#)));
    route(
        &mut out,
        replace(&quiet, "pipeline.status", json(r#""x\ud800""#)),
    );
    for text in ["EMBEd", "not-embedding", "emb ed", "éEmBeD🙂", "EMBＥD"] {
        out.push(name(Value::string(text)));
    }
    for (wall, source) in [
        (99.499, "lms-ps"),
        (99.5, "mem-guard"),
        (100.0, "missing"),
        (103.0, "lmstudio-api"),
        (103.001, "LMS-PS"),
        (f64::NAN, ""),
        (f64::INFINITY, "live"),
    ] {
        sample(&mut out, feed.clone(), wall, source);
    }
    for (path, v) in [
        ("sampledAt", Value::Integer("9".repeat(400))),
        ("sampledAt", Value::Float(f64::NAN)),
        ("sampledAt", Value::Float(f64::NEG_INFINITY)),
        ("sampledAt", Value::Bool(true)),
        ("sources", json(r#"[{"id":"lms-ps","state":"live"}]"#)),
        ("sources", json("[]")),
        ("models", Value::Null),
        ("memory.level", json("{}")),
        ("memory.level", json("[]")),
    ] {
        sample(&mut out, replace(&feed, path, v), 100.0, "lmstudio-api");
    }
    let route_fields = [
        ("pipeline", "null"),
        ("pipeline.pendingMarkerObserved", "0"),
        ("pipeline.pendingMarkerUnreadable", "true"),
        ("pipeline.recoveryRequired", "null"),
        ("pipeline.status", r#""stale""#),
        ("pipeline.status", "[]"),
        (
            "pipeline.status",
            r#""  unusually   long routed status of more than 32 characters  ""#,
        ),
        ("pipeline.pipelines", "null"),
        ("pipeline.pipelines", "[{}]"),
        (
            "pipeline.pipelines",
            r#"[{"live":false,"status":"queued"}]"#,
        ),
        ("onlineCodeMode", "null"),
        ("onlineCodeMode.active", "true"),
        ("onlineCodeMode.active", "0"),
        ("onlineCodeMode.state", r#""processing""#),
        ("onlineCodeMode.runCounts", "{}"),
        ("onlineCodeMode.runCounts.running", "0.0"),
        ("onlineCodeMode.runCounts.running", "2"),
        ("onlineCodeMode.runCounts.queued", "false"),
        ("onlineCodeMode.runCounts.queued", "1"),
        ("onlineCodeMode.runCounts.unresolved", "1"),
        ("onlineCodeMode.runCounts.unresolved", "-1"),
        ("activity", "{}"),
        ("activity.runs", "[null]"),
        ("activity.runs", r#"[{"activity":"running"}]"#),
        ("components", "null"),
        ("components", r#"[{"id":"nisi","state":"in-use"}]"#),
    ];
    route(&mut out, quiet.clone());
    for (path, raw) in route_fields {
        route(&mut out, replace(&quiet, path, json(raw)));
    }
    let fields = [
        ("ts", "0"),
        ("attemptTs", "true"),
        ("model", r#""_""#),
        ("instanceId", r#""a ""#),
        ("idleSeconds", "false"),
        ("idleSeconds", "-1"),
        ("reason", "[]"),
        ("memoryLevel", "{}"),
        ("result", "[]"),
        ("result", r#""requested""#),
        ("message", "true"),
        ("operationId", "1"),
        ("extra", "null"),
    ];
    out.push(journal(row.clone()));
    out.push(journal(replace(&row, "ts", Value::Float(f64::INFINITY))));
    out.push(journal(replace(&row, "attemptTs", Value::Float(f64::NAN))));
    for (path, raw) in fields {
        out.push(journal(replace(&row, path, json(raw))));
    }
    let large = replace(&row, "ts", Value::Float(9_007_199_254_740_992.0));
    for offset in -1..=1 {
        out.push(journal(replace(
            &large,
            "attemptTs",
            Value::integer(9_007_199_254_740_992 + offset),
        )));
    }
    let base = || vec![llm("B"), llm("A")];
    let extra = |row| {
        let mut rows = base();
        rows.push(row);
        pair(Value::Array(rows))
    };
    out.extend([
        pair(Value::Array(base())),
        pair(Value::Array(vec![llm("A")])),
    ]);
    let third = llm("C");
    for item in [
        Value::Null,
        json("{}"),
        llm("A"),
        llm("google/gemma-4-26b-a4b-qat"),
        llm(&"X".repeat(160)),
        llm(&"X".repeat(161)),
        replace(&third, "modelKey", Value::string("A")),
        replace(&third, "loaded", Value::integer(1)),
        replace(&third, "host", Value::string("pc")),
        replace(&third, "metadata.type", Value::string("embedding")),
        replace(&third, "metadata.type", json("[]")),
    ] {
        out.push(extra(item));
    }
    for _ in 0..count {
        let text = soup(rng, 8);
        out.push(name(if rng.below(3) == 0 {
            variant(rng)
        } else {
            Value::string(format!("{text}{}", rng.choice(&["EmBed", "emb", ""])))
        }));
        let source = *rng.choice(&["mem-guard", "lmstudio-api", "lms-ps", "other"]);
        let key = *rng.choice(&["sampledAt", "memory.level", "memory", "sources", "models"]);
        let wall = 99.0 + rng.below(5001) as f64 / 1000.0;
        sample(&mut out, replace(&feed, key, variant(rng)), wall, source);
        let key = rng.choice(&route_fields).0;
        route(&mut out, replace(&quiet, key, variant(rng)));
        let key = rng.choice(&fields).0;
        out.push(journal(replace(&row, key, variant(rng))));
        let key = *rng.choice(&[
            "source",
            "host",
            "loaded",
            "id",
            "metadata.type",
            "modelKey",
        ]);
        out.push(extra(if rng.below(2) == 0 {
            llm(&text)
        } else {
            replace(&third, key, variant(rng))
        }));
    }
    out
}
