#[path = "../live_feed/sources.rs"]
mod sources;

use super::{corpus, oracle, Temp};
use agiw_orchestrator_mcp::client_models::ClientRows;
use agiw_orchestrator_mcp::eci_fast_check::values::{array, count, get, num, s, text};
use agiw_orchestrator_mcp::inference_collect::{Outcome, ProbeError};
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Float, Null, Object};
use agiw_orchestrator_mcp::live_feed::{LiveFeed, Sources};
use agiw_orchestrator_mcp::server::sample::{sample, Runtime};
use agiw_orchestrator_mcp::server::SnapshotStore;
use std::cell::Cell;
use std::path::Path;

const NOW: f64 = 1000.125;
const FAILURES: [&str; 16] = [
    "malformed",
    "snapshot",
    "timestamp",
    "capability",
    "gpu",
    "remote",
    "tunnels",
    "guard",
    "clients",
    "inference",
    "unload",
    "presence",
    "controller",
    "reconcile",
    "tick",
    "refused",
];

struct Sampler<'a> {
    home: &'a Path,
    sources: sources::Fixture,
    step: usize,
    iterations: usize,
    failure: &'a str,
    patch: &'a Value,
    sampled: Value,
    replaces: Value,
    worker: Value,
    gpu: Value,
}

// server.py: def sample(store, stop, feed=None, ...)
fn check<T>(failed: &str, stage: &str, value: T) -> Outcome<T> {
    if failed == stage {
        return Err(ProbeError {
            code: "VALUEERROR",
            message: "fixture".into(),
        });
    }
    Ok(value)
}

// server.py: def sample(store, stop, feed=None, ...)
fn row(id: &str) -> Value {
    Value::object(vec![
        ("id", s(id)),
        ("state", s("live")),
        ("ageSeconds", Float(0.0)),
    ])
}

impl Runtime for Sampler<'_> {
    // server.py: def sample(store, stop, feed=None, ...)
    fn home(&self) -> &Path {
        self.home
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn is_set(&self) -> bool {
        self.step >= self.iterations
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn wait(&mut self, seconds: f64) {
        self.sources
            .trace
            .push(Array(vec![s("wait"), Float(seconds)]));
        self.step += 1;
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn monotonic(&self) -> f64 {
        self.step as f64
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn time(&self) -> f64 {
        NOW
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn sources(&mut self) -> &mut impl Sources {
        &mut self.sources
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn collect_snapshot(&mut self) -> Outcome<Value> {
        if self.failure == "panic" && self.step == 1 {
            panic!("sample");
        }
        if self.failure == "malformed" {
            return Ok(Null);
        }
        let mut data = Object(vec![]);
        if self.failure != "timestamp" {
            data.set("sampledAt", self.sampled.clone());
        }
        data.set("sources", Array(vec![row("lms-ps")]));
        data.set("models", Array(vec![]));
        if let (1, Object(fields)) = (self.step, self.patch) {
            for (key, value) in fields {
                data.set(key, value.clone());
            }
        }
        if self.failure == "pair" {
            data.set(
                "components",
                super::decode(
                    r#"[{"id":"nisi","state":"ready","authorModel":"a","reviewerModel":"b"}]"#,
                ),
            );
            data.set("models", Array(vec![Null]));
        }
        if self.step > 0 && self.failure == "bad_count" {
            data.set("machines", super::decode(r#"[{"host":"mac","platform":"mac","state":"up","ageSeconds":0,"modelsComplete":true,"busyCount":"1"}]"#));
        }
        match self.failure {
            "bad_id" => data.set("sources", super::decode(r#"[{"id":[]}]"#)),
            "scalar_id" => data.set("sources", super::decode(r#"[{"id":true}]"#)),
            "bad_model" => data.set("models", Array(vec![Null])),
            "bad_transition" => data.set("models", super::decode(r#"[{"host":"mac","id":"m","state":[],"source":"lms-ps","loaded":false,"ageSeconds":0,"representedByInstances":true}]"#)),
            _ => {}
        }
        check(self.failure, "snapshot", data)
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn capability(&mut self) -> Outcome<Value> {
        check(
            self.failure,
            "capability",
            Value::object(vec![("supported", Bool(false))]),
        )
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn mac_gpu(&mut self) -> Outcome<(Value, Value)> {
        check(self.failure, "gpu", (self.gpu.clone(), row("mac-gpu")))
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn ensure_guard(&mut self, watchdog: bool) {
        assert!(!watchdog);
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn guard_sample(
        &mut self,
        gpu: &Value,
        models: Option<&[Value]>,
        pair: Option<&Value>,
        live: bool,
    ) -> Option<(Value, Value)> {
        assert_ne!(self.failure, "panic-guard");
        self.sources.trace.push(Array(vec![
            s("memory"),
            gpu.clone(),
            models.map_or(Null, |m| Array(m.to_vec())),
            pair.cloned().unwrap_or(Null),
            Bool(live),
        ]));
        check(
            self.failure,
            "guard",
            (Value::object(vec![("level", s("ok"))]), row("mem-guard")),
        )
        .ok()
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn remote_config(&mut self) -> Outcome<Value> {
        check(
            self.failure,
            "remote",
            Value::object(vec![("replaces", self.replaces.clone())]),
        )
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn replaces_legacy_pc(&mut self, config: &Value) -> Outcome<bool> {
        Ok(get(config, "replaces").truthy())
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn tunnel_targets(&mut self) -> Outcome<(Value, Value)> {
        check(self.failure, "tunnels", (s("closed"), Array(vec![])))
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn attach(&mut self, data: &mut Value, previous: &Value, options: &Value) -> Outcome<()> {
        assert_eq!(previous, &Null);
        data.set(
            "options",
            check(self.failure, "inference", options.clone())?,
        );
        Ok(())
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn last_router_observation(&self) -> Value {
        Value::object(vec![("observedAt", Float(1000.0))])
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn collect_clients(&mut self) -> Outcome<ClientRows> {
        check(
            self.failure,
            "clients",
            (vec![], vec![Value::object(vec![("id", s("clients"))])]),
        )
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn auto_unload_state(&mut self) -> Outcome<Option<Value>> {
        check(
            self.failure,
            "unload",
            Some(Value::object(vec![("enabled", Bool(true))])),
        )
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn presence_sources(&mut self) -> Outcome<Vec<Value>> {
        check(
            self.failure,
            "presence",
            vec![Value::object(vec![("id", s("presence"))])],
        )
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn model_state(&mut self) -> Outcome<Value> {
        check(
            self.failure,
            "controller",
            Value::object(vec![
                ("settlement", s("unconfirmed")),
                ("workerActive", self.worker.clone()),
                ("operationId", num(7)),
            ]),
        )
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn reconcile(&mut self, operation: &Value) -> Outcome<()> {
        self.sources
            .trace
            .push(Array(vec![s("reconcile"), operation.clone()]));
        if self.failure == "refused" {
            return Err(ProbeError {
                code: "CONTROLERROR",
                message: "fixture".into(),
            });
        }
        check(self.failure, "reconcile", ())
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn offer(&mut self, _store: &SnapshotStore) -> Outcome<()> {
        self.sources.trace.push(s("offer"));
        if self.failure == "offer" {
            return Err(ProbeError {
                code: match self.step {
                    0 => "RUNTIMEERROR",
                    1 => "RuntimeError",
                    _ => "ATTRIBUTEERROR",
                },
                message: "fixture".into(),
            });
        }
        Ok(())
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn tick(&mut self, data: &Value) -> Outcome<()> {
        self.sources
            .trace
            .push(Array(vec![s("tick"), get(data, "sampledAt").clone()]));
        check(self.failure, "tick", ())
    }
}

// server.py: def sample(store, stop, feed=None, ...)
fn run(home: &Path, request: &Value) -> Value {
    let [failure, iterations, Float(tick), Float(interval), sampled, replaces, worker, gpu] =
        array(request)
    else {
        panic!("sample input")
    };
    let activity = Value::object(vec![
        ("runs", Array(vec![])),
        (
            "sources",
            Array(vec![Value::object(vec![("id", s("activity"))])]),
        ),
    ]);
    let patch = failure;
    let failure = failure.as_str().unwrap_or_default();
    let mut runtime = Sampler {
        home,
        sources: sources::Fixture {
            cached: Null,
            activity,
            trace: vec![],
        },
        step: 0,
        iterations: count(iterations),
        failure,
        patch,
        sampled: sampled.clone(),
        replaces: replaces.clone(),
        worker: worker.clone(),
        gpu: gpu.clone(),
    };
    let sequence = Cell::new(0);
    let mut feed = LiveFeed::new(|| {
        sequence.set(sequence.get() + 1);
        check(
            failure,
            "fingerprints",
            vec![("jobs".into(), vec![home.join("missing"); sequence.get()])],
        )
    });
    let store = SnapshotStore::with_clock(|| NOW);
    sample(&store, &mut runtime, Some(&mut feed), *tick, *interval).unwrap();
    Array(vec![
        Null,
        store.latest().unwrap().unwrap_or(Null),
        store.diagnostics(),
        Array(runtime.sources.trace),
        s(""),
        s(""),
    ])
}

#[test]
// server.py: def sample(store, stop, feed=None, ...)
fn null_pipeline_row() {
    let root = Temp::new();
    let cases = [2, 3].map(|steps| {
        Array(vec![
            super::decode(r#"{"pipeline":{"pipelines":[null]}}"#),
            num(steps),
            Float(0.15),
            Float(1.),
            Float(NOW),
            Bool(false),
            Bool(false),
            Null,
        ])
    });
    let results = oracle(include_str!("../server_sample.pyfragment"), &root.0, &cases);
    for (input, result) in cases.iter().zip(results) {
        assert_eq!(run(&root.0, input), result, "{input:?}");
    }
}

#[test]
// server.py: def note_suppressed(where, exc)
fn suppressed_diagnostics() {
    use std::process::Command;
    const CHILD: &str = "AGIW_SUPPRESSED_CHILD";
    let cases = ["offer", "pair"].map(|stage| {
        Array(vec![
            s(stage),
            num(4),
            Float(0.15),
            Float(1.),
            Float(NOW),
            Bool(false),
            Bool(false),
            Null,
        ])
    });
    if let Some(home) = std::env::var_os(CHILD) {
        let home = Path::new(&home);
        let results = Array(cases.iter().map(|case| run(home, case)).collect());
        std::fs::write(
            home.join("results"),
            agiw_orchestrator_mcp::json::dumps(
                &results,
                agiw_orchestrator_mcp::json::DUMPS_COMPACT,
            ),
        )
        .unwrap();
        return;
    }
    let root = Temp::new();
    let mut expected = oracle(include_str!("../server_sample.pyfragment"), &root.0, &cases);
    let mut stderr = String::new();
    for result in &mut expected {
        let mut fields = array(result).to_vec();
        stderr.push_str(text(&fields[5]));
        fields[5] = s("");
        *result = Array(fields);
    }
    for broken in [false, true] {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, &root.0);
        if broken {
            let (read, write) = std::io::pipe().unwrap();
            drop(read);
            child.stderr(write);
        }
        let output = child.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let saved = std::fs::read_to_string(root.0.join("results")).unwrap();
        std::fs::remove_file(root.0.join("results")).unwrap();
        assert_eq!(super::decode(&saved), Array(expected.clone()));
        if !broken {
            assert_eq!(String::from_utf8(output.stderr).unwrap(), stderr);
        }
    }
}

#[test]
// server.py: def sample(store, stop, feed=None, ...)
fn sampler() {
    super::python_version::require_python();
    let (mut rng, n) = corpus();
    let root = Temp::new();
    let mut cases = vec![];
    let fixed = FAILURES.into_iter().chain(["fingerprints", "", "", ""]);
    let stages = fixed.map(Some).chain(std::iter::repeat_n(None, n));
    for (index, stage) in stages.enumerate() {
        let failure = stage.unwrap_or_else(|| *rng.choice(&FAILURES));
        let sampled = match index {
            17 => NOW - 3.0001,
            18 => NOW + 1.0,
            19 => NOW - 3.0,
            _ => NOW - rng.below(4500) as f64 / 1000.,
        };
        let gpu = Value::object(vec![
            (
                "inUseBytes",
                if rng.below(2) == 0 {
                    Null
                } else {
                    num(1 << 30)
                },
            ),
            ("allocatedBytes", num(2 << 30)),
            ("unifiedMemoryCeilingBytes", num(4 << 30)),
        ]);
        cases.push(Array(vec![
            s(failure),
            num(2 + rng.below(4)),
            Float(*rng.choice(&[0., 0.01, 0.15, 0.33, 2.])),
            Float(if index < 20 {
                4.0
            } else {
                *rng.choice(&[0., 1., 2.01, 4.5])
            }),
            Float(sampled),
            Bool(index > 19 && rng.below(2) == 0),
            Bool(index > 19 && rng.below(2) == 0),
            gpu,
        ]));
    }
    let results = oracle(include_str!("../server_sample.pyfragment"), &root.0, &cases);
    for (index, (input, result)) in cases.iter().zip(results).enumerate() {
        assert_eq!(run(&root.0, input), result, "sample {index}: {input:?}");
    }
}

#[test]
// server.py: def sample(store, stop, feed=None, ...)
fn sampler_snapshot_errors() {
    let root = Temp::new();
    let cases = [
        ("bad_count", Float(NOW), 1.),
        ("bad_id", Float(NOW), 1.),
        ("bad_transition", Float(NOW), 4.),
        ("bad_model", Float(NOW), 1.),
        ("scalar_id", Float(NOW), 1.),
        ("", Array(vec![]), 1.),
        ("", Array(vec![]), 4.),
        ("", Bool(true), 4.),
    ]
    .map(|(stage, sampled, interval)| {
        Array(vec![
            s(stage),
            num(2),
            Float(0.15),
            Float(interval),
            sampled,
            Bool(false),
            Bool(false),
            Null,
        ])
    });
    let results = oracle(include_str!("../server_sample.pyfragment"), &root.0, &cases);
    for (input, result) in cases.iter().zip(results) {
        assert_eq!(run(&root.0, input), result, "{input:?}");
    }
}

#[test]
fn panic_in_sample_invalidates_and_retries_after_wait() {
    let home = Temp::new();
    for steps in [1, 2, 3] {
        let result = run(
            &home.0,
            &Array(vec![
                s("panic"),
                num(steps),
                Float(0.15),
                Float(0.125),
                Float(NOW),
                Bool(false),
                Bool(false),
                Null,
            ]),
        );
        assert_eq!(array(&result)[1] == Null, steps == 2);
        let wait = Array(vec![s("wait"), Float(0.125)]);
        assert_eq!(
            array(&array(&result)[3])
                .iter()
                .filter(|v| **v == wait)
                .count(),
            steps
        );
    }
}

#[test]
fn panic_in_memory_guard_exits_process() {
    if let Some(home) = std::env::var_os("AGIW_TEST_GUARD_PANIC") {
        run(
            Path::new(&home),
            &Array(vec![
                s("panic-guard"),
                num(1),
                Float(0.15),
                Float(1.),
                Float(NOW),
                Bool(false),
                Bool(false),
                Null,
            ]),
        );
        return;
    }
    let home = Temp::new();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sample::panic_in_memory_guard_exits_process"])
        .env("AGIW_TEST_GUARD_PANIC", &home.0)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1));
}
