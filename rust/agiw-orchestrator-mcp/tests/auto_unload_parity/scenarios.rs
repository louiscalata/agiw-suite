use super::*;

// test_auto_unload.py: def snapshot(clock, rows, *, memory="ok", status="idle", age=0.2, lms="live", api="live", guard="live", **extra)
fn patch(mut value: Value, fields: &str) -> Value {
    let Value::Object(pairs) = &mut json(fields) else {
        panic!("expected object");
    };
    for (key, item) in pairs.drain(..) {
        value.set(&key, item);
    }
    value
}

// test_auto_unload.py: def row(key, *, state="idle", queued=0, instance=None, age=0.0, confirm=True, **extra)
pub(super) fn row(id: &str) -> Value {
    let mut model = json(
        r#"{"host":"mac","source":"lms-ps","loaded":true,"ageSeconds":0,"state":"idle","queued":0,"metadata":{"type":"llm"}}"#,
    );
    for name in ["id", "modelKey", "instanceId"] {
        model.set(name, Value::string(id));
    }
    model.set("loadedInstanceIds", Value::Array(vec![Value::string(id)]));
    model
}

// test_auto_unload.py: def snapshot(clock, rows, *, memory="ok", status="idle", age=0.2, lms="live", api="live", guard="live", **extra)
pub(super) fn snapshot(extra: Vec<Value>) -> Value {
    let mut sample = json(
        r#"{
        "sources":[{"id":"lms-ps","state":"live"},{"id":"lmstudio-api","state":"live"},{"id":"mem-guard","state":"live"}],
        "memory":{"level":"tight"},
        "pipeline":{"status":"idle","pendingMarkerObserved":false,"pendingMarkerUnreadable":false,"recoveryRequired":false,"pipelines":[]},
        "onlineCodeMode":{"active":false,"runCounts":{"running":0,"queued":0,"unresolved":0}},
        "activity":{"runs":[]},"components":[{"id":"nisi","state":"ready"}]
    }"#,
    );
    let mut rows = vec![row("google/gemma-4-26b-a4b-qat"), row("a")];
    rows.extend(extra);
    sample.set("models", Value::Array(rows));
    sample
}

// auto_unload.py: def tick(self, snapshot: Any)
fn tick(sample: &Value, dt: f64) -> Value {
    Value::object(vec![("snapshot", sample.clone()), ("dt", Value::Float(dt))])
}

// test_auto_unload.py: def drive(self, unloader, seconds, make_snapshot, step=5.0)
pub(super) fn drive(sample: &Value, count: i128) -> Value {
    let mut step = tick(sample, 10.0);
    step.set("repeat", Value::integer(count));
    step
}

// test_auto_unload.py: def make(self, *, default_enabled=True, **options)
fn scenario(steps: Vec<Value>) -> Value {
    Value::object(vec![("steps", Value::Array(steps))])
}

// auto_unload.py: def _tight_held(self, memory: str, mono: float)
fn thresholds() -> Value {
    let tight = snapshot(vec![
        row("x"),
        row("y-EMBED"),
        patch(row("vectors"), r#"{"metadata":{"type":"embedding"}}"#),
        row("z"),
        json(
            r#"{"host":"mac","source":"lmstudio-api","modelKey":"z","metadata":{"type":"eMBeddIng"}}"#,
        ),
    ]);
    let normal = patch(tight.clone(), r#"{"memory":{"level":"watch"}}"#);
    let critical = patch(tight.clone(), r#"{"memory":{"level":"critical"}}"#);
    scenario(vec![
        tick(&normal, -100.0),
        tick(&normal, 1.0_f64.next_down()),
        drive(&tight, 6),
        patch(tick(&tight, 5.0), r#"{"age":3.01}"#),
        patch(tick(&tight, 5.0), r#"{"age":3}"#),
        tick(&tight, 10.001),
        drive(&critical, 5),
        patch(tick(&tight, 9.875), r#"{"age":-0.5}"#),
        tick(&tight, 0.125),
        drive(&normal, 23),
        tick(&normal, 9.99),
        tick(&normal, 0.01),
        drive(&normal, 4),
        patch(tick(&normal, 1.0), r#"{"age":-0.51}"#),
        drive(&tight, 3),
        tick(
            &patch(
                tight.clone(),
                r#"{"sources":[{"id":"lms-ps","state":"live"},{"id":"lmstudio-api","state":"live"}]}"#,
            ),
            1.0,
        ),
        patch(
            drive(&tight, 7),
            r#"{"config":{"enabled":true,"idleMinutes":5,"tightIdleMinutes":30}}"#,
        ),
    ])
}

#[test]
fn generating_during_inventory_outage_restarts_idle() {
    let live = snapshot(vec![row("target")]);
    let busy = patch(row("target"), r#"{"state":"generating"}"#);
    let outage = patch(
        snapshot(vec![busy]),
        r#"{"sources":[{"id":"lms-ps","state":"live"},{"id":"lmstudio-api","state":"unavailable"}]}"#,
    );
    compare_ticks(&[scenario(vec![
        drive(&live, 6),
        tick(&outage, 1.0),
        tick(&live, 1.0),
    ])]);
}

// auto_unload.py: def _observe(self, snapshot: dict, mono: float, threshold: int, normal: int)
fn observations() -> Value {
    let live = snapshot(vec![row("target")]);
    let mut steps = vec![drive(&live, 3)];
    for ttl in [
        "25",
        "20",
        "20",
        "21",
        "true",
        "0",
        "-1",
        "922337203685477580799",
        "1000000000000000000000",
    ] {
        let mut api = patch(row("target"), r#"{"source":"lmstudio-api"}"#);
        let mut entry = json(r#"{"id":"target"}"#);
        entry.set("remainingTtlSeconds", json(ttl));
        api.set(
            "metadata",
            Value::object(vec![(
                "loadedInstances",
                Value::Array(vec![
                    Value::Null,
                    entry,
                    json(r#"{"id":"target","remainingTtlSeconds":999}"#),
                ]),
            )]),
        );
        let sample = snapshot(vec![
            patch(row("target"), r#"{"loadedInstanceIds":null}"#),
            api,
        ]);
        steps.push(tick(&sample, 5.0));
    }
    for update in [
        r#"{"state":"generating"}"#,
        r#"{"state":"processing"}"#,
        r#"{"state":"unavailable"}"#,
        r#"{"state":[]}"#,
        r#"{"queued":true}"#,
        r#"{"queued":2}"#,
        r#"{"queued":-1}"#,
        r#"{"ageSeconds":3.00001}"#,
        r#"{"ageSeconds":-1}"#,
        r#"{"ageSeconds":false}"#,
        r#"{"instanceId":"other"}"#,
        r#"{"loadedInstanceIds":"target"}"#,
        r#"{"loadedInstanceIds":[]}"#,
        r#"{"loaded":false}"#,
        r#"{"modelKey":"other"}"#,
        r#"{"host":"windows"}"#,
    ] {
        let sample = snapshot(vec![patch(row("target"), update)]);
        steps.extend([tick(&sample, 1.0), tick(&live, 1.0)]);
    }
    steps.extend([
        tick(&snapshot(vec![row("target"), patch(row("target"), r#"{"source":"lmstudio-api"}"#)]), 1.0),
        tick(&snapshot(vec![row("target"), row("target")]), 1.0),
        tick(&snapshot(vec![]), 1.0),
        tick(&live, 1.0),
        tick(&patch(live.clone(), r#"{"memory":{"level":[]}}"#), 1.0),
        tick(&patch(live, r#"{"pipeline":{"pendingMarkerObserved":false,"pendingMarkerUnreadable":false,"recoveryRequired":false,"status":{}}}"#), 1.0),
    ]);
    scenario(steps)
}

// auto_unload.py: def set_enabled(self, enabled: bool)
fn toggles() -> Value {
    let sample = snapshot(vec![
        row("K:3"),
        row("k:0001"),
        row("K:12345"),
        row("keep"),
        row("A:1"),
    ]);
    let mut protected = row("spare");
    protected.set("instanceId", Value::string("K:42"));
    let start = snapshot(vec![protected, row("k")]);
    patch(
        scenario(vec![
            json(r#"{"action":"state"}"#),
            tick(&start, 1.0),
            drive(&sample, 7),
            json(r#"{"action":"enable","value":true}"#),
            tick(&sample, 0.0),
            patch(
                tick(&sample, 1.0),
                r#"{"config":{"enabled":true,"tightIdleMinutes":1}}"#,
            ),
            json(r#"{"action":"enable","value":1}"#),
            patch(
                tick(&sample, 1.0),
                r#"{"config":"{\"enabled\":true,\"enabled\":false}"}"#,
            ),
            json(r#"{"action":"enable","value":false}"#),
            patch(tick(&sample, 1.0), r#"{"config":null}"#),
            json(r#"{"action":"enable","value":true}"#),
            tick(&sample, 1.0),
        ]),
        r#"{"config":{"enabled":false,"tightIdleMinutes":1,"idleMinutes":5,"protect":["a","K","keep","K"]}}"#,
    )
}

// auto_unload.py: def _fresh_route_problem(self)
fn callbacks() -> Value {
    let sample = snapshot(vec![row("b"), row("c"), row("d"), row("e")]);
    let mut steps = vec![drive(&sample, 6)];
    for blocked in [
        r#"{"activity":{"runs":[{"activity":"running"}]}}"#,
        r#"{"components":[{"id":"nisi","state":"in-use"}]}"#,
        r#"{"pipeline":{"pendingMarkerObserved":true}}"#,
        r#"{"onlineCodeMode":{"active":false,"runCounts":{"running":0,"queued":0,"unresolved":1}}}"#,
    ] {
        steps.push(tick(&patch(sample.clone(), blocked), 10.0));
    }
    for callbacks in [
        r#"{"busy":true}"#,
        r#"{"busy":"  another\n operation  "}"#,
        r#"{"busy":{"throw":"RuntimeError"}}"#,
        r#"{"route":{"throw":"ValueError"}}"#,
        r#"{"route":null}"#,
        r#"{"route":{"pipeline":{"pendingMarkerObserved":true}}}"#,
        r#"{"route":{"pipeline":{"pendingMarkerObserved":false,"pendingMarkerUnreadable":false,"recoveryRequired":false,"status":[]}}}"#,
        r#"{"busy":"   ","unload":{"throw":"ValueError","status":409,"message":"  still\t busy "}}"#,
        r#"{"unload":{"throw":"RuntimeError"}}"#,
        r#"{"unload":{"status":"failed","message":"   failed\u001cagain ","operationId":"op"}}"#,
        r#"{"unload":{"status":"succeeded","message":42}}"#,
    ] {
        steps.push(patch(tick(&sample, 1.0), callbacks));
    }
    scenario(steps)
}

// auto_unload.py: def _follow_pending(self, mono: float, wall: float)
fn outcomes() -> Value {
    let sample = snapshot(vec![row("b"), row("c"), row("d"), row("e")]);
    scenario(vec![
        drive(&sample, 6),
        patch(
            tick(&sample, 10.0),
            r#"{"unload":{"operationId":"1","status":"running"}}"#,
        ),
        patch(tick(&sample, 1.0), r#"{"status":{"throw":"RuntimeError"}}"#),
        patch(
            tick(&sample, 1.0),
            r#"{"status":{"operationId":"1","status":"running"}}"#,
        ),
        patch(
            tick(&sample, 1.0),
            r#"{"wallDelta":-30,"status":{"operationId":"1","status":"succeeded","message":" complete  "},"unload":{"operationId":"2"}}"#,
        ),
        patch(
            tick(&sample, 1.0),
            r#"{"status":{"operationId":"different"},"unload":{"operationId":"3"}}"#,
        ),
        patch(
            tick(&sample, 1.0),
            r#"{"status":{"operationId":"3","status":"failed","message":"bad"},"unload":{"operationId":"4"}}"#,
        ),
        drive(&sample, 6),
        tick(&sample, 0.001),
        json(r#"{"action":"restart"}"#),
        tick(&sample, 1.0),
    ])
}

// auto_unload.py: def _ensure_owner(self, reseed: bool = True)
fn takeover() -> Value {
    let sample = snapshot(vec![row("b"), row("c")]);
    patch(
        scenario(vec![
            json(r#"{"action":"second"}"#),
            tick(&sample, 0.0),
            json(r#"{"action":"switch"}"#),
            drive(&sample, 7),
            json(r#"{"action":"switch"}"#),
            tick(&sample, 0.0),
            json(r#"{"action":"switch"}"#),
            json(r#"{"action":"close"}"#),
            tick(&sample, 1.0),
            json(r#"{"action":"switch"}"#),
            tick(&sample, 3.99),
            tick(&sample, 0.01),
            tick(&sample, 3594.99),
            tick(&sample, 0.01),
            drive(&sample, 6),
            json(r#"{"action":"restart"}"#),
            tick(&sample, 1.0),
        ]),
        r#"{"config":{"enabled":true,"maxPerHour":1,"tightIdleMinutes":1}}"#,
    )
}

// auto_unload.py: def _seed_from_journal(self)
fn journal() -> Value {
    let mut seed = "x".repeat(65536);
    seed.push_str("\nnot json\n{\"ts\": 0, \"ts\": 2}\n{}\n");
    for ts in (1_699_990_000..1_699_990_012).chain([
        1_700_000_001,
        1_699_996_400,
        1_699_996_401,
        1_699_999_920,
    ]) {
        seed.push_str(&format!(r#"{{"ts":{ts},"attemptTs":{ts},"model":"b","instanceId":"b","idleSeconds":1200,"reason":"idle","memoryLevel":"ok","result":"refused","message":null,"operationId":null}}"#));
        seed.push('\n');
    }
    let sample = snapshot(vec![row("b")]);
    let mut case = scenario(vec![
        json(r#"{"action":"state"}"#),
        tick(&sample, 0.0),
        tick(&sample, 1.0),
        drive(&sample, 11),
        tick(&sample, 8.999),
        tick(&sample, 0.001),
        json(r#"{"action":"restart"}"#),
        drive(&sample, 13),
    ]);
    case.set("cap", Value::integer(512));
    case.set("seed", Value::string(seed));
    case
}

// auto_unload.py: def _observe(self, snapshot: dict, mono: float, threshold: int, normal: int)
fn sibling_cooldown() -> Value {
    let first = patch(
        row("v:1"),
        r#"{"metadata":{"type":"embedding"},"modelKey":"v","loadedInstanceIds":["v:1","v:2"]}"#,
    );
    let second = patch(
        row("v:2"),
        r#"{"metadata":{"type":"embedding"},"modelKey":"v","loadedInstanceIds":null}"#,
    );
    let both = snapshot(vec![first.clone(), second]);
    let remaining = snapshot(vec![first]);
    scenario(vec![
        drive(&both, 31),
        drive(&remaining, 11),
        tick(&remaining, 9.875),
        tick(&remaining, 0.125),
    ])
}

// auto_unload.py: def _attempt(self, target: dict, mono: float, wall: float, memory: str)
fn generated(rng: &mut fuzz_support::XorShift64Star) -> Value {
    let sample = snapshot(vec![row("z"), row("b")]);
    let mut steps = vec![tick(&snapshot(vec![row("b")]), 0.0), drive(&sample, 5)];
    for _ in 0..6 {
        let mut step = tick(&sample, *rng.choice(&[10.0, 10.0, 10.0, 1.25, 0.5, 9.9]));
        let operation = rng.choice(&["op", "op", "next", ""]);
        let mut response = json(rng.choice(&[
            r#"{"status":"succeeded"}"#,
            r#"{"status":"failed"}"#,
            r#"{"status":"running"}"#,
            r#"{}"#,
            r#"{"throw":"RuntimeError"}"#,
            r#"{"throw":"ValueError","status":409}"#,
        ]));
        response.set("operationId", Value::string(operation));
        response.set("message", Value::string(fuzz_support::soup(rng, 100)));
        step.set("unload", response.clone());
        step.set("status", response);
        match rng.below(12) {
            0 => step.set("busy", Value::string(fuzz_support::soup(rng, 60))),
            1 => step.set("route", json(r#"{"throw":"RuntimeError"}"#)),
            2 => step.set("age", Value::Float(*rng.choice(&[-0.5, 3.0, 3.01]))),
            3 => step.set(
                "snapshot",
                snapshot(vec![
                    row("z"),
                    patch(
                        row("b"),
                        rng.choice(&[
                            r#"{"queued":false}"#,
                            r#"{"ageSeconds":3.01}"#,
                            r#"{"state":"busy"}"#,
                        ]),
                    ),
                ]),
            ),
            4 => step.set(
                "config",
                json(r#"{"enabled":true,"maxPerHour":1,"tightIdleMinutes":1}"#),
            ),
            _ => (),
        }
        steps.push(step);
    }
    steps.push(tick(&sample, 61.0));
    scenario(steps)
}

// auto_unload.py: def tick(self, snapshot: Any)
pub(super) fn scenarios() -> Vec<Value> {
    let sample = snapshot(vec![row("b"), row("c")]);
    let mut cases = vec![
        thresholds(),
        scenario(vec![drive(
            &snapshot(vec![
                row("z"),
                json(
                    r#"{"host":"mac","source":"lmstudio-api","modelKey":"z","metadata":{"type":"eMBeddIng\ud800"}}"#,
                ),
            ]),
            7,
        )]),
        scenario(vec![patch(tick(&sample, 1.0), r#"{"busy":"x\ud800"}"#)]),
        scenario(vec![
            drive(&sample, 6),
            patch(
                tick(&sample, 10.0),
                r#"{"unload":{"throw":"ValueError","status":409,"message":"x\ud800"}}"#,
            ),
        ]),
        observations(),
        toggles(),
        callbacks(),
        outcomes(),
        takeover(),
        journal(),
        sibling_cooldown(),
        patch(
            scenario(vec![
                drive(&sample, 6),
                patch(tick(&sample, 10.0), r#"{"unload":{"operationId":"op"}}"#),
                tick(&sample, 0.0),
            ]),
            r#"{"noRoute":true,"noBusy":true,"noStatus":true}"#,
        ),
    ];
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(100usize, |s| s.parse().expect("cases"));
    let mut rng = fuzz_support::XorShift64Star::new(seed);
    cases.extend((0..count).map(|_| generated(&mut rng)));
    cases
}
