mod fuzz_support;
mod oracle_batch;
#[path = "inference_collect/transport.rs"]
mod transport;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, get, s, text};
use agiw_orchestrator_mcp::inference_collect::{self as ic, Outcome, ProbeError};
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::urandom::mkdtemp;
use fuzz_support::{soup, XorShift64Star};
use std::process::Command;
use std::sync::Mutex;
use Value::{Array, Bool, Float, Null, String as Text};

struct Home(std::path::PathBuf);

impl Drop for Home {
    // inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove temporary HOME");
    }
}

// inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
fn oracle(program: &str, input: &str) -> String {
    let home = Home(mkdtemp("inference-collect-").expect("mkdtemp"));
    let script = format!("import sys\nassert sys.implementation.name == 'cpython' and sys.version_info[:3] == (3, 13, 18)\n{program}");
    oracle_batch::run(
        Command::new(oracle_batch::python())
            .args([
                "-I",
                "-B",
                "-c",
                &script,
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            ])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", &home.0)
            .env("TMPDIR", &home.0)
            .current_dir(&home.0),
        input,
    )
}

// inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xCA71_11EC, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(128, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

const ORACLE: &str = r#"
import builtins, json, pathlib, types, urllib.parse
root=pathlib.Path(sys.argv[1]).resolve()
sys.path.insert(0,str(root))
import inference_collect as c
assert pathlib.Path(c.__file__).resolve() == root / "inference_collect.py"
c.time=types.SimpleNamespace(time=lambda:1000.0,monotonic=c.time.monotonic)

def fetch(url):
    calls.append(url)
    reply=table.get(urllib.parse.urlsplit(url).path,"refused")
    if isinstance(reply,str):
        if reply=="PermissionError":
            raise PermissionError("hidden")
        raise c.ProbeError(reply)
    return reply

def timed(url, timeout):
    assert 0 < timeout <= 0.4
    return fetch(url)

c.loopback_get=timed

def execute(kind,a):
    if kind=="ProbeError":
        error=c.ProbeError(a[0])
        return type(error).__name__.upper(),str(error),error.reason
    if kind=="collector_diagnostic":
        stage,exc,when,last=a
        return c.collector_diagnostic(stage,getattr(builtins,exc)("hidden"),now=when,last_success=last)
    if kind=="update":
        rates=c.RateMemory()
        return [rates.update(*step) for step in a]
    if kind=="_request":
        return c._request(fetch,a[0])
    if kind=="_blank":
        spec,observed,endpoint,health,reason=a
        return c._blank(spec["id"],spec.get("machine","pc"),spec["role"],spec["label"],observed,
                        health=health,reason=reason,endpoint=endpoint)
    if kind=="_read_llama":
        spec,base,now,observed=a
        return c._read_llama(spec,base,fetch,c.RateMemory(),now,observed,base)
    if kind=="_read_router":
        spec,base,observed=a
        return c._read_router(spec,base,fetch,observed,base)
    if kind=="_read_pc":
        target,now,observed,flag=a
        return c._read_pc(target,fetch,c.RateMemory(),now,observed,unconfigured=flag)
    if kind in ("_read_veritas","_read_lmstudio"):
        return getattr(c,kind)(fetch,*a)
    if kind in ("collect_map","attach"):
        host,options,timed,snapshot,previous,remote=a
        def read(config,*,now):
            return remote
        ctx=types.SimpleNamespace(snapshot=read)
        c.remote_machines.unavailable_nodes=read
        rates=c.RateMemory()
        rates.update("pc:test",{"prompt_tokens_total":4.0},998.0)
        options.update(fetch=None if timed else fetch,remote_probes=ctx,rates=rates)
        if kind=="attach":
            return c.attach(snapshot,host,previous=previous,**options),snapshot
        return c.collect_map(host,**options)
    return getattr(c,kind)(*a)

for line in sys.stdin:
    kind,args,lanes,table=json.loads(line,parse_constant=float)
    c.PC_LANES=lanes
    c._BY_ID={lane["id"]:lane for lane in lanes}
    calls=[]
    try:
        result={"ok":execute(kind,args)}
    except Exception as error:
        result={"error":type(error).__name__.upper(),"message":str(error)}
    print(json.dumps([result,sorted(calls)],sort_keys=True,separators=(",",":")))
"#;

#[derive(Default)]
struct Cases {
    input: String,
    answers: Vec<String>,
}

// inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
fn parse(input: &str) -> Value {
    let json::Parsed::Value(value) = json::loads(input, json::LOADS) else {
        panic!("fixture: {input}")
    };
    value
}

// inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
fn encoded(value: &Value) -> String {
    json::dumps(value, json::DUMPS_COMPACT_SORTED)
}

impl Cases {
    // inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
    fn record(
        &mut self,
        kind: &str,
        args: Vec<Value>,
        lanes: &[Value],
        table: &Value,
        result: Outcome<Value>,
        mut calls: Vec<json::PyStr>,
    ) {
        let case = Array(vec![
            s(kind),
            Array(args),
            Array(lanes.to_vec()),
            table.clone(),
        ]);
        self.input.push_str(&encoded(&case));
        self.input.push('\n');
        let result = match result {
            Ok(answer) => Value::object(vec![("ok", answer)]),
            Err(error) => Value::object(vec![
                ("error", s(error.code)),
                ("message", Value::string(error.message)),
            ]),
        };
        calls.sort();
        self.answers.push(encoded(&Array(vec![
            result,
            Array(calls.into_iter().map(Value::string).collect()),
        ])));
    }

    // inference_collect.py: def parse_metrics(text)
    fn add(&mut self, kind: &str, args: Vec<Value>, answer: Outcome<Value>) {
        self.record(kind, args, &[], &Null, answer, vec![]);
    }

    // inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
    fn check(self, count: usize) {
        assert_eq!(self.answers.len(), count);
        let output = oracle(ORACLE, &self.input);
        assert_eq!(output.lines().count(), count);
        assert!(output.ends_with('\n'));
        for ((case, expected), actual) in self.input.lines().zip(output.lines()).zip(self.answers) {
            assert_eq!(actual, expected, "{case:.2000}");
        }
    }
}

// inference_collect.py: def _whole(value)
fn reading(rng: &mut XorShift64Star) -> Value {
    match rng.below(15) {
        0 => Null,
        1 => Bool(true),
        2 => Value::integer(-1),
        3 => Float(f64::NEG_INFINITY),
        4 => Float(f64::NAN),
        5 => Float(rng.below(1000) as f64 + 0.25),
        6 => Float(f64::from_bits(rng.next_u64())),
        7 => Value::Integer("9".repeat(400)),
        8 => s("100"),
        9 => Float(-0.0),
        10 => Float(rng.below(1 << 20) as f64),
        _ => Value::integer(rng.below(1 << 31) as i128),
    }
}

#[test]
// inference_collect.py: def collector_diagnostic(stage, error, *, now=None, last_success=None)
fn values_and_diagnostics() {
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let readings = [
        Float(1.05),
        Float(1.15),
        Float(-0.0),
        Float(f64::NAN),
        Float(f64::MAX),
        Value::integer(253402300800),
        Null,
        Bool(true),
        Value::Integer("9".repeat(400)),
    ];
    let exceptions = [
        ("TimeoutError", "TIMEOUTERROR"),
        ("PermissionError", "PERMISSIONERROR"),
        ("ConnectionRefusedError", "CONNECTIONREFUSEDERROR"),
        ("ValueError", "VALUEERROR"),
        ("TypeError", "TYPEERROR"),
        ("KeyError", "KEYERROR"),
        ("RuntimeError", "RUNTIMEERROR"),
        ("OSError", "OSERROR"),
        ("OverflowError", "OVERFLOWERROR"),
    ];
    for i in 0..count + readings.len() {
        let v = readings
            .get(i)
            .cloned()
            .unwrap_or_else(|| reading(&mut rng));
        let total = if i % 3 == 0 {
            v.clone()
        } else {
            reading(&mut rng)
        };
        cases.add("_whole", vec![v.clone()], Ok(ic::whole(&v)));
        cases.add("_ms", vec![v.clone()], Ok(ic::ms(&v)));
        cases.add("_iso", vec![v.clone()], ic::iso(&v));
        cases.add(
            "vram_from_reading",
            vec![v.clone(), total.clone()],
            Ok(ic::vram_from_reading(&v, &total)),
        );
        let gpu = Value::object(vec![
            ("memoryUsedMiB", v.clone()),
            ("memoryTotalMiB", total.clone()),
        ]);
        let gpus = match i % 8 {
            0 => Null,
            1 => Array(vec![gpu.clone(), gpu]),
            2 => Array(vec![]),
            _ => Array(vec![gpu]),
        };
        cases.add(
            "vram_from_gpus",
            vec![gpus.clone()],
            Ok(ic::vram_from_gpus(&gpus)),
        );
        let (class, code) = exceptions[i % exceptions.len()];
        let error = ProbeError {
            code,
            message: "hidden".into(),
        };
        let stage = match i % 5 {
            0 => s("inference"),
            1 => s("x".repeat(48)),
            2 => s("x".repeat(49)),
            3 => v.clone(),
            _ => Value::string(soup(&mut rng, 6)),
        };
        let diagnostic = ic::collector_diagnostic(&stage, &error, &v, &total, || 1000.0);
        cases.add(
            "collector_diagnostic",
            vec![stage, s(class), v, total],
            Ok(diagnostic),
        );
    }
    cases.check(6 * (count + readings.len()));
}

#[test]
// inference_collect.py: def parse_metrics(text)
fn parsing() {
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    for i in 0..count + 8 {
        let token = rng.choice(&[
            "1.2", "١٢.٥", "1_000", "-1", "Infinity", "-0", "NaN", "1e+32", "1.2f",
        ]);
        let prefix = rng.choice(&["llamacpp_", "llamacpp:", "", "not:"]);
        let metric = rng.choice(&[
            "prompt_tokens_total",
            "prompt_seconds_total",
            "tokens_predicted_total",
            "tokens_predicted_seconds_total",
            "requests_deferred",
            "n_busy_slots",
            "requests_processing",
        ]);
        let label = rng.choice(&["{}", r#"{key="x"}"#, "{", "", "\t"]);
        let metrics=format!("# test\nllamacpp:requests_deferred 8\r\n{prefix}{metric}{label}\u{a0}{token} extra\u{2028}{}\nn_busy_slots 3",soup(&mut rng,12));
        cases.add(
            "parse_metrics",
            vec![s(&metrics)],
            Ok(ic::parse_metrics(&metrics)),
        );
        let model = match i % 10 {
            0 => s(""),
            1 => Null,
            2 => s("é".repeat(1024)),
            3 => s("é".repeat(1025)),
            4 => s("  tiny  "),
            5 => Bool(true),
            6 => Array(vec![s("tiny")]),
            7 => parse(r#"{"tiny":true}"#),
            _ => Value::string(soup(&mut rng, 8)),
        };
        let expected = if i % 9 == 4 {
            Value::integer(1)
        } else if i % 2 == 0 {
            s("tiny")
        } else {
            Null
        };
        let result = ic::model_fields(&model, &expected);
        cases.add(
            "_model_fields",
            vec![model.clone(), expected],
            result.map(|(id, health, reason)| Array(vec![id, s(health), reason])),
        );
        let upstream = match i % 3 {
            0 => s("http://127.0.0.1:9999/test"),
            1 => s("https://127.0.0.1:9999/test"),
            _ => s(format!("http://127.0.0.1:{}", "a".repeat(200))),
        };
        let row = Value::object(vec![
            ("id", model.clone()),
            (
                "state",
                s(rng.choice(&["loaded", "not-loaded", "unknown", "loaded"])),
            ),
            ("upstream_url", upstream),
            ("meta", parse(r#"{"url":"http://127.0.0.1:9998"}"#)),
            ("max_context_length", reading(&mut rng)),
            ("n_ctx", reading(&mut rng)),
            ("n_past", reading(&mut rng)),
            (
                "is_processing",
                if i % 2 == 0 {
                    Bool(true)
                } else {
                    Value::integer(1)
                },
            ),
            ("prompt", s("discarded")),
        ]);
        cases.add(
            "_loopback_upstream",
            vec![row.clone()],
            Ok(ic::loopback_upstream(&row)),
        );
        let rows = match i % 6 {
            0 => Array(vec![]),
            1 => Array(vec![Null, row.clone()]),
            2 => Array(vec![row.clone(); 17]),
            _ => Array(vec![row.clone()]),
        };
        let data = Value::object(vec![
            ("data", rows.clone()),
            ("model_alias", model),
            ("model", s("fallback")),
            ("default_generation_settings", row),
        ]);
        let malformed = match i {
            0 => Some("{".to_string()),
            1 => Some("9".repeat(4301)),
            2 => Some("null".to_string()),
            3 => Some("[]".to_string()),
            _ => None,
        };
        let slots = malformed.clone().unwrap_or_else(|| encoded(&rows));
        let data = malformed.unwrap_or_else(|| encoded(&data));
        cases.add("parse_slots", vec![s(&slots)], ic::parse_slots(&slots));
        cases.add("parse_props", vec![s(&data)], ic::parse_props(&data));
        cases.add(
            "parse_router_models",
            vec![s(&data)],
            ic::parse_router_models(&data),
        );
        cases.add(
            "_lmstudio_loaded",
            vec![s(&data)],
            ic::lmstudio_loaded(&data),
        );
    }
    cases.check(7 * (count + 8));
}

#[test]
// inference_collect.py: def update(self, key, counters, now)
fn rates() {
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    for i in 0..count + 6 {
        let rates = ic::RateMemory::new();
        let mut steps = vec![];
        let mut results = vec![];
        let mut previous = parse("{}");
        for j in 0..4 {
            let n = if i < 6 { 10 * j } else { rng.below(100) };
            let mut counters = Value::object(vec![
                ("prompt_tokens_total", Float(n as f64)),
                ("tokens_predicted_total", Float(n as f64)),
                (
                    "prompt_seconds_total",
                    Float(j as f64 * [0.0, 0.001, 0.01, 2.0][i % 4]),
                ),
                (
                    "tokens_predicted_seconds_total",
                    Float(rng.below(10) as f64),
                ),
            ]);
            if i > 6 && rng.below(4) == 0 {
                counters.set("prompt_tokens_total", Null);
            }
            let gap = [0.0, 0.499, 0.5, 1.0, 2.0, -1.0][i % 6];
            let now = 100.0 + gap * j as f64;
            let key = if i % 7 == 0 && j == 1 { "b" } else { "a" };
            let (prompt, generation) = rates.update(key, &counters, now);
            steps.push(Array(vec![s(key), counters.clone(), Float(now)]));
            results.push(Array(vec![prompt, generation]));
            if j == 3 {
                let speed = ic::speed(
                    &previous,
                    &counters,
                    0.5,
                    "prompt_tokens_total",
                    "prompt_seconds_total",
                );
                cases.add(
                    "_speed",
                    vec![
                        previous,
                        counters.clone(),
                        Float(0.5),
                        s("prompt_tokens_total"),
                        s("prompt_seconds_total"),
                    ],
                    Ok(speed),
                );
            }
            previous = counters;
        }
        cases.add("update", steps, Ok(Array(results)));
    }
    cases.check(2 * (count + 6));
}

struct Registry<'a>(&'a Value);

impl ic::RemoteMachines for Registry<'_> {
    // remote_machines.py: def replaces_legacy_pc(config)
    fn replaces_legacy_pc(&self, config: &Value) -> Outcome<bool> {
        Ok(get(&array(get(config, "machines"))[0], "replaces") == &s("legacy-pc"))
    }

    // remote_machines.py: def snapshot(self, config, *, now=None)
    fn snapshot(&self, _config: &Value, _now: &Value) -> Outcome<Vec<Value>> {
        Ok(array(self.0).to_vec())
    }

    // remote_machines.py: def unavailable_nodes(config, *, now=None)
    fn unavailable_nodes(&self, config: &Value, now: &Value) -> Outcome<Vec<Value>> {
        self.snapshot(config, now)
    }
}

impl Cases {
    // inference_collect.py: def _request(fetch, url)
    fn probe(&mut self, kind: &str, args: Vec<Value>, lanes: &[Value], table: &Value) {
        let calls = Mutex::new(vec![]);
        let fetch = |url: &json::PyStr| {
            calls.lock().expect("calls").push(url.clone());
            let path = url
                .split_once("://")
                .expect("URL")
                .1
                .split_once("/")
                .map_or_else(json::PyStr::new, |(_, p)| json::PyStr::from("/") + &p);
            match get(table, &path) {
                Text(reason) if reason == "PermissionError" => Err(ProbeError {
                    code: "PERMISSIONERROR",
                    message: "hidden".into(),
                }),
                Text(reason) => Err(ProbeError::new(reason)),
                Array(reply) => Ok((reply[0].clone(), reply[1].clone(), reply[2].clone())),
                _ => Err(ProbeError::new("refused")),
            }
        };
        let timed = |url: &json::PyStr, seconds: f64| {
            assert!(seconds > 0.0 && seconds <= 0.4);
            fetch(url)
        };
        let rates = ic::RateMemory::new();
        let a = &args;
        let result = match kind {
            "_request" => {
                ic::request(&fetch, a[0].as_pystr().unwrap()).map(|response| match response {
                    Ok((status, body, elapsed)) => {
                        Array(vec![Null, Array(vec![status, body, elapsed])])
                    }
                    Err(reason) => Array(vec![Value::string(reason), Null]),
                })
            }
            "_read_llama" => ic::read_llama(
                &a[0],
                a[1].as_pystr().unwrap(),
                &fetch,
                &rates,
                1000.0,
                &a[3],
                &a[1],
            ),
            "_read_router" => {
                ic::read_router(&a[0], a[1].as_pystr().unwrap(), &fetch, &a[2], &a[1])
            }
            "_read_pc" => ic::read_pc(&a[0], lanes, &fetch, &rates, 1000.0, &a[2], a[3].truthy()),
            "_read_lmstudio" => ic::read_lmstudio(&fetch, &a[0]),
            "_read_veritas" => ic::read_veritas(&fetch, &a[0], a[1].as_pystr().unwrap()),
            "collect_map" | "attach" => {
                let remote = Registry(&a[5]);
                let mut collector = ic::Collector::new(&fetch);
                rates.update("pc:test", &parse(r#"{"prompt_tokens_total":4.0}"#), 998.0);
                collector.rates = Some(&rates);
                collector.clock = || 1000.0;
                collector.remote = Some(&remote);
                collector.lanes = lanes;
                if a[2].truthy() {
                    collector.requests = ic::Requests::Timed(&timed);
                }
                if kind == "collect_map" {
                    ic::collect_map(text(&a[0]), &a[1], &collector)
                } else {
                    let mut snapshot = a[3].clone();
                    ic::attach(&mut snapshot, text(&a[0]), &a[4], &a[1], &collector)
                        .map(|document| Array(vec![document, snapshot]))
                }
            }
            _ => panic!("unknown fixture"),
        };
        self.record(
            kind,
            args,
            lanes,
            table,
            result,
            calls.into_inner().expect("requests"),
        );
    }
}

// inference_collect.py: def direct_targets()
fn fixtures() -> Vec<Value> {
    vec![
        parse(r#"{"id":"pc:router","role":"router","label":"Router","port":19192}"#),
        parse(
            r#"{"id":"pc:test","role":"llama","label":"Test","port":19193,"expectedModel":"foo"}"#,
        ),
    ]
}

// inference_collect.py: def _read_llama(spec, base, fetch, rates, now, observed, endpoint)
fn reply_table(rng: &mut XorShift64Star, i: usize) -> Value {
    let mut table = Value::object(vec![]);
    for (path, body) in [
        (
            "/metrics",
            "llamacpp:prompt_tokens_total 12\nrequests_processing 2\nrequests_deferred 3",
        ),
        (
            "/slots",
            r#"[{"n_ctx":16,"n_past":2,"is_processing":true}]"#,
        ),
        (
            "/props",
            r#"{"model_alias":"foo-bar","default_generation_settings":{"n_ctx":4096}}"#,
        ),
        ("/health", r#"{"model":"veritas"}"#),
        (
            "/v1/models",
            r#"{"data":[{"id":"foo","meta":{"upstream":"http://127.0.0.1:19193"}}]}"#,
        ),
        (
            "/api/v0/models",
            r#"{"data":[{"id":"xyz","state":"loaded","max_context_length":64}]}"#,
        ),
    ] {
        let k = match i {
            0..=6 => i,
            7 if path != "/health" => 4,
            7 => 0,
            8 if path == "/api/v0/models" => 5,
            8 => 0,
            9 => 9,
            10 if path == "/api/v0/models" => 10,
            10 => 0,
            _ => rng.below(13),
        };
        let ok = |body: &str| Array(vec![Value::integer(200), s(body), Float(5.75)]);
        let response = match k {
            0 => ok(body),
            1 => s("refused"),
            2 => s("timeout"),
            3 => s("unavailable"),
            4 => parse(r#"[404,"no",3.5]"#),
            5 => ok("{"),
            6 => parse(r#"[true,"",5]"#),
            7 => Array(vec![Value::integer(200), s(body), reading(rng)]),
            8 => parse(r#"[200,{},5]"#),
            9 => ok(r#"{"data":[]}"#),
            10 => ok(r#"{"data":[{"id":"a","state":"loaded"},{"id":"b","state":"loaded"}]}"#),
            11 => ok(&soup(rng, 8)),
            _ => s("PermissionError"),
        };
        table.set(path, response);
    }
    table
}

// inference_collect.py: def _snapshot_lmstudio(snapshot)
fn sample(i: usize) -> Value {
    let mut sample = parse(
        r#"{"sampledAt":1000.0,"sources":[{"id":"lmstudio-api","route":"direct","state":"live","modelsComplete":true,"endpoint":"127.0.0.1:19195","verifiedListener":{"kind":"lmstudio","pid":7,"executable":"fixture"}}],"models":[{"host":"mac","id":"id","modelKey":"foo","loaded":true,"ageSeconds":1,"context":32000.0}],"machines":[{"platform":"mac","state":"up"},{"platform":"windows","id":"pc","state":"up"}]}"#,
    );
    let mut source = array(get(&sample, "sources"))[0].clone();
    let mut row = array(get(&sample, "models"))[0].clone();
    match i % 24 {
        1 => sample.set("fullSampledAt", Float(996.9)),
        2 => sample.set("sources", Array(vec![source.clone(), source])),
        3 => sample.set("models", Array(vec![Null])),
        4 => sample.set("sources", Null),
        5 => sample.set("models", Array(vec![])),
        6 => sample.set("sampledAt", Float(1002.01)),
        7 => sample.set("sampledAt", Float(997.0)),
        8 => sample.set("sources", Array(vec![Bool(false)])),
        9 => sample.set(
            "models",
            parse(r#"[{"host":"mac","loaded":true,"ageSeconds":3}]"#),
        ),
        10..=14 => {
            match i % 24 {
                10 => source.set("endpoint", s("127.0.0.1:65536")),
                11 => source.set("endpoint", s("127.0.0.1:012")),
                12 => source.set("modelsComplete", Value::integer(1)),
                13 => source.set(
                    "verifiedListener",
                    parse(r#"{"kind":"lmstudio","pid":true,"executable":"x"}"#),
                ),
                _ => source.set("route", s("proxy")),
            }
            sample.set("sources", Array(vec![source]));
        }
        15..=21 => {
            let mut rows = vec![];
            match i % 24 {
                15 => row.set("loaded", Null),
                16 => row.set("ageSeconds", Float(3.01)),
                17 => row.set("modelKey", Array(vec![Null])),
                18 => {
                    rows.push(row.clone());
                    row.set("modelKey", s("bar"));
                }
                19 => {
                    rows.push(row.clone());
                    row.set("context", Value::integer(999));
                }
                20 => row.set("loaded", Bool(false)),
                _ => row.set("host", s("windows")),
            }
            rows.push(row);
            sample.set("models", Array(rows));
        }
        22 => sample.set("sampledAt", Float(f64::INFINITY)),
        23 => return Null,
        _ => {}
    }
    sample
}

#[test]
// inference_collect.py: def _read_pc(target, fetch, rates, now, observed, *, unconfigured=False)
fn readers() {
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let specs = fixtures();
    let observed = s("2026-01-01T00:00:00Z");
    let base = s("http://127.0.0.1:19194");
    for i in 0..count + 11 {
        let lanes = if i % 7 == 0 { ic::PC_LANES } else { &specs };
        cases.record(
            "direct_targets",
            vec![],
            lanes,
            &Null,
            ic::direct_targets(lanes).map(Array),
            vec![],
        );
        cases.record(
            "closed_targets",
            vec![],
            lanes,
            &Null,
            ic::closed_targets(lanes).map(Array),
            vec![],
        );
        let table = reply_table(&mut rng, i);
        let target = match i % 6 {
            0 => parse(
                r#"{"id":"pc:test","base":"http://127.0.0.1:19194","service":"127.0.0.1:19193"}"#,
            ),
            1 => parse(r#"{"id":"pc:router","base":"http://127.0.0.1:19192"}"#),
            2 => parse(r#"{"id":"pc:test"}"#),
            3 => parse("{}"),
            4 => parse(r#"{"id":[]}"#),
            _ => Value::object(vec![("id", Value::string(soup(&mut rng, 8)))]),
        };
        let url = [
            "http://127.0.0.1:19196/health",
            "",
            "https://127.0.0.1:19196/health",
            "http://127.0.0.1:99999",
            "http://127.0.0.1:19196/health?x=y",
            "http://localhost:19196",
            "http://127.0.0.1:bad",
            "http://@127.0.0.1:19196/health",
            "http://:x@127.0.0.1:19196/health",
            "http://:@127.0.0.1:19196/health",
        ][i % 10];
        let reason = if i % 2 == 0 { "refused" } else { "timeout" };
        let message = soup(&mut rng, 8);
        let error = ProbeError::new(&message);
        cases.add(
            "ProbeError",
            vec![s(&message)],
            Ok(Array(vec![
                s(error.code),
                Value::string(error.message),
                Value::string(message),
            ])),
        );
        let spec = &specs[i % 2];
        let health = if i % 5 == 0 { "invalid" } else { "down" };
        cases.add(
            "_blank",
            vec![
                spec.clone(),
                observed.clone(),
                base.clone(),
                s(health),
                s(reason),
            ],
            ic::blank(spec, &observed, &base, health, s(reason), vec![]),
        );
        cases.add(
            "_transport_failure",
            vec![spec.clone(), base.clone(), observed.clone(), s(reason)],
            ic::transport_failure(spec, &base, &observed, reason),
        );
        cases.add(
            "_mac_absent",
            vec![observed.clone()],
            ic::mac_absent(&observed).map(Array),
        );
        cases.probe(
            "_request",
            vec![s("http://127.0.0.1:19196/health")],
            lanes,
            &table,
        );
        cases.probe("_read_lmstudio", vec![observed.clone()], lanes, &table);
        cases.probe(
            "_read_veritas",
            vec![observed.clone(), s(url)],
            lanes,
            &table,
        );
        cases.probe(
            "_read_router",
            vec![specs[0].clone(), base.clone(), observed.clone()],
            lanes,
            &table,
        );
        cases.probe(
            "_read_llama",
            vec![
                specs[1].clone(),
                base.clone(),
                Float(1000.0),
                observed.clone(),
            ],
            lanes,
            &table,
        );
        cases.probe(
            "_read_pc",
            vec![target, Float(1000.0), observed.clone(), Bool(i % 2 == 0)],
            lanes,
            &table,
        );
    }
    for target in [
        Value::object(vec![("id", s(json::PyStr::from_iter([0xd800; 14])))]),
        parse(r#"{"id":"pc:test","base":"http://127.0.0.1:19194","service":"x\ud800"}"#),
        parse(r#"{"id":"pc:test","base":"http://127.0.0.1:19194/\udcff"}"#),
        parse(r#"{"id":"pc:router","base":"http://127.0.0.1:19194/\ud800"}"#),
    ] {
        cases.probe(
            "_read_pc",
            vec![target, Float(1000.0), observed.clone(), Bool(false)],
            &specs,
            &parse("{}"),
        );
    }
    for url in [
        r#""\ud800""#,
        r#""http://127.0.0.1:1\ud800""#,
        r#""http://127.0.0.1:19196/\udcff""#,
        r#""http://[\ud800]""#,
        r#""http://a\ud800／""#,
    ] {
        cases.probe(
            "_read_veritas",
            vec![observed.clone(), parse(url)],
            &specs,
            &parse("{}"),
        );
    }
    cases.check(12 * (count + 11) + 9);
}

#[test]
// inference_collect.py: def attach(snapshot, host, *, previous=None, **kwargs)
fn collection_and_attachment() {
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let specs = fixtures();
    for i in 0..count + 24 {
        let lanes = if i > 0 && i % 4 == 0 {
            ic::PC_LANES
        } else {
            &specs
        };
        let mut table = reply_table(&mut rng, i);
        let host = match i % 9 {
            0 => "pc",
            1 => "linux",
            _ => "mac",
        };
        let snapshot = sample(i);
        cases.add(
            "_snapshot_lmstudio",
            vec![snapshot.clone()],
            ic::snapshot_lmstudio(&snapshot, || 1000.0),
        );
        let mut options = parse(
            r#"{"now":1000.0,"veritas_url":"http://127.0.0.1:19196/health","tunnel":{"reason":"host_unconfigured"},"vram":{"usedMiB":7,"totalMiB":99}}"#,
        );
        if i == 2 || i == 5 {
            options.set("veritas_url", s("http://127.0.0.1:bad/health"));
        }
        if i % 4 == 2 {
            options.set("targets",parse(r#"[{"id":"pc:test","base":"http://127.0.0.1:19194","service":"127.0.0.1:19193"}]"#));
        }
        if i % 7 == 0 {
            options.set("lmstudio",parse(r#"{"id":"mac:lmstudio","machine":"mac","role":"lmstudio","health":"ok","promptTokensPerSecond":5.0,"generationTokensPerSecond":2,"callers":[{"id":"fixture"}]}"#));
        }
        let mut remote = Array(vec![]);
        if i % 4 == 1 || i % 4 == 3 {
            options.set("remote_config",parse(r#"{"schemaVersion":1,"machines":[{"id":"fixture","label":"Remote","replaces":"legacy-pc","lanes":[{"id":"foo","label":"Foo","localPort":19197}]}]}"#));
            remote = parse(
                r#"[{"id":"registry:fixture","machine":"registry:fixture","label":"Remote","role":"machine","observationSource":"registry","replaces":"legacy-pc"},{"id":"registry:fixture:foo","machine":"registry:fixture","role":"llama","health":"ok","modelId":"abc"}]"#,
            );
        } else if i % 8 == 0 {
            options.set("remote_config", parse(r#"{"error":"invalid"}"#));
        }
        if i % 6 == 3 {
            table.set("/health", s("PermissionError"));
        }
        let previous = if i % 3 == 0 {
            parse(
                r#"{"schema":"agiw.inference-map.v1","observedAt":"1970-01-01T00:15:01.25Z","nodes":[{"id":"pc","role":"machine"}],"edges":[]}"#,
            )
        } else {
            Null
        };
        let args = vec![
            s(host),
            options,
            Bool(i % 2 == 0),
            snapshot,
            previous,
            remote,
        ];
        cases.probe("collect_map", args.clone(), lanes, &table);
        cases.probe("attach", args, lanes, &table);
    }
    cases.probe(
        "collect_map",
        vec![
            s("mac"),
            parse(r#"{"now":1000,"veritas_url":"\ud800"}"#),
            Bool(false),
            Null,
            Null,
            Array(vec![]),
        ],
        &specs,
        &parse("{}"),
    );
    cases.probe(
        "collect_map",
        vec![
            s("mac"),
            parse(r#"{"now":1000,"veritas_url":"http://127.0.0.1:19196/\udcff"}"#),
            Bool(false),
            Null,
            Null,
            Array(vec![]),
        ],
        &specs,
        &parse("{}"),
    );
    cases.probe("attach",vec![s("linux"),parse(r#"{"now":1000}"#),Bool(false),parse("{}"),parse(r#"{"schema":"agiw.inference-map.v1","observedAt":"1970-01-01\ud80000:15:01.25Z","nodes":[],"edges":[]}"#),Array(vec![])],&specs,&parse("{}"));
    cases.check(3 * (count + 24) + 3);
}

#[test]
// inference_collect.py: def _request(fetch, url)
fn surrogate_probe_bodies() {
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let mut lanes = fixtures();
    let observed = s("2026-01-01T00:00:00Z");
    let base = s("http://127.0.0.1:19194");
    for i in 0..count + 2 {
        let point = match i {
            0 => 0xd800,
            1 => 0xdcff,
            _ => 0xd800 + rng.below(2048) as u32,
        };
        let mut name = json::PyStr::from("foo");
        name.push_codepoint(point);
        lanes[1].set("expectedModel", Value::string(&name));
        let body = |prefix: &str, tail: &str| {
            Array(vec![
                Value::integer(200),
                Value::string(json::PyStr::from(prefix) + &name + tail),
                Float(2.5),
            ])
        };
        let table = Value::object(vec![
            (
                "/api/v0/models",
                body(r#"{"data":[{"state":"loaded","id":""#, r#""}]}"#),
            ),
            ("/v1/models", body(r#"{"data":[{"id":""#, r#""}]}"#)),
            ("/health", body(r#"{"model":""#, r#""}"#)),
            (
                "/metrics",
                body("requests_deferred{label=\"", "\"} 4\nn_busy_slots 2"),
            ),
            ("/slots", body(r#"[{"unused":""#, r#"","n_ctx":64}]"#)),
            ("/props", body(r#"{"model_alias":" "#, r#" "}"#)),
        ]);
        cases.probe("_read_lmstudio", vec![observed.clone()], &lanes, &table);
        cases.probe(
            "_read_veritas",
            vec![observed.clone(), s("http://127.0.0.1:19196/health")],
            &lanes,
            &table,
        );
        cases.probe(
            "_read_router",
            vec![lanes[0].clone(), base.clone(), observed.clone()],
            &lanes,
            &table,
        );
        cases.probe(
            "_read_llama",
            vec![
                lanes[1].clone(),
                base.clone(),
                Float(1000.0),
                observed.clone(),
            ],
            &lanes,
            &table,
        );
    }
    cases.check((count + 2) * 4);
}

#[test]
// inference_collect.py: def _snapshot_lmstudio(snapshot)
fn isolated_loaded_instance_is_not_unloaded() {
    let snapshot = parse(
        r#"{"sampledAt":1000.0,"sources":[{"id":"lmstudio-api","route":"direct","state":"live","modelsComplete":true,"endpoint":"127.0.0.1:5000","verifiedListener":{"kind":"lmstudio","pid":77,"executable":"fixture"}},{"id":"lms-ps","state":"live","modelsComplete":true}],"models":[{"host":"mac","id":"A","loaded":false,"ageSeconds":0},{"host":"mac","id":"B","loaded":false,"ageSeconds":0}],"localInstanceObservations":[{"host":"mac","id":"A","modelKey":"B","loaded":true,"ageSeconds":0}]}"#,
    );
    let node = ic::snapshot_lmstudio(&snapshot, || 1000.0).expect("lmstudio node");
    assert_eq!(text(get(&node, "modelId")), "B");
    assert_ne!(get(&node, "reason"), &s("model_not_loaded"));
}
