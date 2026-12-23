mod fixtures;
mod journal;
mod publisher;

pub use fixtures::{activity_fixture, pipeline_initial, router_fixture, worker};
pub use journal::{jobs, windows_jobs};
pub use publisher::publish;

use crate::eci_fast_check::values::{array, get, num, s};
use crate::fleet_state::text;
use crate::json::{
    self,
    Value::{self, Array, Bool, Float, Null, Object},
};
use crate::local_callers::{CallerError, CommandOutput, LocalCallers};
use crate::machine_state;
use crate::mem_guard_common::number;
use crate::telemetry;
use crate::telemetry_inventory::{self as inventory, LmsFailure};
use crate::telemetry_records::TelemetryError;
use std::path::Path;

pub const NOW: f64 = 1_800_000_000.0;
pub const MODES: [&str; 8] = [
    "missing",
    "unreadable",
    "malformed",
    "partial",
    "capped",
    "stale",
    "hidden",
    "future",
];
pub const SOURCES: [&str; 10] = [
    "api",
    "cli",
    "windows",
    "linux",
    "callers",
    "router",
    "worker",
    "jobs",
    "model-age",
    "activity",
];
const MODEL: &str = "fixture/model";
const EXE: &str = "/fixture/LM Studio";
type Input = Result<Value, &'static str>;

// invariant_pipeline.py: def worker(mode=None, root=None)
pub(crate) fn update<const N: usize>(row: &mut Value, fields: [(&str, Value); N]) {
    for (k, v) in fields {
        row.set(k, v);
    }
}

// invariant_pipeline.py: def generate()
pub(crate) fn field_mut<'a>(v: &'a mut Value, key: &str) -> &'a mut Value {
    let Object(entries) = v else {
        panic!("expected a fixture object")
    };
    &mut entries
        .iter_mut()
        .find(|(k, _)| k == key)
        .expect("fixture field")
        .1
}

// invariant_pipeline.py: def model_input(source, mode=None)
pub(crate) fn rows_mut<'a>(v: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    let Array(items) = field_mut(v, key) else {
        panic!("expected fixture rows")
    };
    items
}

// invariant_pipeline.py: def iso(at)
pub fn iso(at: f64) -> String {
    try_iso(at).expect("fixture time")
}

// invariant_pipeline.py: def iso(at)
pub fn try_iso(at: f64) -> Result<String, (&'static str, String)> {
    match machine_state::utc_iso(&Float(at)) {
        Ok(value) => Ok(value.replace('Z', "+00:00")),
        Err(code) => Err((
            code,
            match code {
                "VALUEERROR" if at.is_nan() => "Invalid value NaN (not a number)".to_owned(),
                "VALUEERROR" => {
                    let (civil, _) =
                        machine_state::utc_parts(&Float(at)).expect("representable clock");
                    format!("year {} is out of range", civil.year)
                }
                "OVERFLOWERROR" => "timestamp out of range for platform time_t".to_owned(),
                "OSERROR" => {
                    let errno = if cfg!(target_os = "macos") { 84 } else { 75 };
                    format!("[Errno {errno}] {}", agiw_posix_sys::strerror(errno))
                }
                _ => panic!("unexpected clock refusal {code}"),
            },
        )),
    }
}

// invariant_pipeline.py: def model_input(source, mode=None)
pub fn api() -> Value {
    Value::object(vec![(
        "models",
        Array(vec![Value::object(vec![
            ("key", s(MODEL)),
            (
                "loaded_instances",
                Array(vec![Value::object(vec![("id", s(MODEL))])]),
            ),
        ])]),
    )])
}

// invariant_pipeline.py: def model_input(source, mode=None)
pub fn cli() -> Value {
    Value::object(vec![(
        "models",
        Array(vec![Value::object(vec![
            ("identifier", s(MODEL)),
            ("status", s("generating")),
        ])]),
    )])
}

// invariant_pipeline.py: def model_input(source, mode=None)
pub fn model_input(source: &str, mode: Option<&str>) -> Input {
    let mut payload = if source == "api" { api() } else { cli() };
    match mode {
        Some("missing") => return Err("FILENOTFOUNDERROR"),
        Some("unreadable" | "hidden") => return Err("PERMISSIONERROR"),
        Some("malformed") => payload.set("models", s("not a list")),
        Some("partial") => rows_mut(&mut payload, "models").push(Value::object(vec![
            ("loaded_instances", Array(vec![Object(vec![])])),
            ("status", s("generating")),
        ])),
        Some("capped") => rows_mut(&mut payload, "models").extend((0..256).map(|i| {
            let id = Value::string(format!("capped-{i}"));
            if source == "api" {
                Value::object(vec![("key", id), ("loaded_instances", Array(vec![]))])
            } else {
                Value::object(vec![("identifier", id), ("status", s("idle"))])
            }
        })),
        _ => {}
    }
    Ok(payload)
}

// invariant_pipeline.py: def peer(platform, mode=None)
pub fn peer(platform: &str, mode: Option<&str>) -> Value {
    let host = format!("{platform}-fixture");
    let normalized = machine_state::platform_name(&s(platform));
    let reason = match mode {
        Some("missing") => "not_observed",
        Some("unreadable" | "hidden") => "read_error",
        Some("malformed") => "non_json",
        _ if normalized.is_none() => "schema_invalid",
        Some("stale") => "stale",
        Some("future") => "clock_skew",
        _ => "ok",
    };
    let platform = if matches!(mode, Some("missing" | "unreadable" | "hidden")) {
        platform
    } else {
        normalized.unwrap_or("unknown")
    };
    let win = platform == "windows";
    let ok = reason == "ok";
    let trust = if !ok {
        "unverified"
    } else if win {
        "share-reported"
    } else {
        "authenticated"
    };
    let state = if !ok {
        "unavailable"
    } else if win {
        "recorded"
    } else {
        "live"
    };
    let mut source = Value::object(vec![
        ("id", Value::string(format!("{platform}:{host}-telemetry"))),
        ("label", s(&host)),
        ("host", s(&host)),
        ("platform", s(platform)),
        ("state", s(state)),
        ("trust", s(trust)),
        ("reasonCode", s(reason)),
        (
            "ageSeconds",
            match reason {
                "ok" => Float(0.),
                "stale" => Float(60.),
                _ => Null,
            },
        ),
        (
            "detail",
            if !ok {
                Value::string(reason.replace('_', " "))
            } else if win {
                s("Unsigned report via share")
            } else {
                s("Authenticated peer report")
            },
        ),
    ]);
    if reason == "stale" {
        source.set("observedAt", Value::string(iso(NOW - 60.)));
    }
    let feed = if ok {
        let busy = |id: &str| {
            Value::object(vec![
                ("id", s(id)),
                ("loadedState", s("loaded")),
                ("activity", s("busy")),
            ])
        };
        let mut models = vec![busy(MODEL)];
        match mode {
            Some("partial-zero") => {
                models[0] =
                    Value::object(vec![("id", s("inactive")), ("loadedState", s("inactive"))])
            }
            Some("capped") => models.extend((0..31).map(|i| busy(&format!("capped-{i}")))),
            _ => {}
        }
        Value::object(vec![
            ("via", s(if win { "share" } else { "ssh" })),
            ("host", s(&host)),
            ("health", s("ok")),
            ("observedAt", Value::string(iso(NOW))),
            ("ageSeconds", Float(0.)),
            ("models", Array(models)),
            (
                "modelsComplete",
                Bool(!matches!(mode, Some("partial" | "partial-zero" | "capped"))),
            ),
            ("gpus", Array(vec![])),
            ("memory", Null),
            ("platform", s(platform)),
            ("trust", s(trust)),
            ("reasonCode", s("ok")),
        ])
    } else {
        Null
    };
    Value::object(vec![("feed", feed), ("source", source)])
}

// invariant_pipeline.py: def callers(mode=None, models=None)
pub fn callers(mode: Option<&str>, models: Option<&Value>) -> (Value, Value) {
    let mut sampler = LocalCallers::new(
        Some(Box::new(move |args, _| {
            let stdout=match mode {
            Some("unreadable"|"missing")=>return Err(CallerError("PERMISSIONERROR","fixture".into())),
            Some("hidden")=>String::new(),
            Some("malformed")=>"unparseable output\n".into(),
            Some("capped")=>"x".repeat((1<<20)+1),
            _ if args.iter().any(|arg|arg=="-sTCP:LISTEN")=>"p982\ncLM Studio\nn127.0.0.1:1234\n".into(),
            _=>"p982\ncLM Studio\nn127.0.0.1:1234->127.0.0.1:50000\np9\ncCodex\nn127.0.0.1:50000->127.0.0.1:1234\n".into()
        };
            Ok(CommandOutput {
                returncode: i32::from(mode == Some("hidden")),
                stdout,
                stderr: if mode == Some("partial") {
                    "lsof: permission denied for a process".into()
                } else {
                    String::new()
                },
            })
        })),
        Some(Box::new(|| 100.)),
        Some(Box::new(|_| Some(EXE.into()))),
    );
    let default = [Value::object(vec![
        ("host", s("mac")),
        ("state", s("busy")),
    ])];
    let (rows, mut source) = sampler.sample(
        models.map_or(&default[..], array),
        &num(1234),
        Some(&[num(982), s(EXE)]),
        &Bool(true),
    );
    if let Some(age) = mutated_age(mode) {
        source.set("ageSeconds", age);
    }
    (rows.map_or(Null, Array), source)
}

// invariant_pipeline.py: def generate()
fn mutated_age(mode: Option<&str>) -> Option<Value> {
    match mode {
        Some("stale") => Some(num(30)),
        Some("future") => Some(Value::integer(-30)),
        _ => None,
    }
}

// invariant_pipeline.py: def collect(*, api=None, cli=None, peers=None)
pub fn collect(api_input: Option<Value>, cli_input: Option<Value>, peers: Vec<Value>) -> Value {
    collect_inputs(
        Ok(api_input.unwrap_or_else(api)),
        Ok(cli_input.unwrap_or_else(cli)),
        peers,
    )
}

// telemetry.py: def _collect_lmstudio_inventory(sampled, sources, models_by_id)
fn inventory_source(input: Input, models: &mut Value) -> Value {
    let status = Value::object(vec![("port", num(1234)), ("running", Bool(true))]);
    let listener = Array(vec![num(982), s("lmstudio"), s(EXE)]);
    let (route, why) = inventory::lmstudio_route(1234, Some(&status), Some(&listener));
    let suffix = format!(" at 127.0.0.1:1234 (port from lms server status); {why}");
    let mut row = Value::object(vec![
        ("id", s("lmstudio-api")),
        ("label", s("LM Studio inventory")),
        ("endpoint", s("127.0.0.1:1234")),
        ("endpointConfigured", Bool(false)),
        ("portSource", s("lms")),
        ("route", s(&route)),
        ("via", Null),
    ]);
    let mut parsed = match &input {
        Ok(v @ Object(_)) => inventory::parse_api(v, NOW),
        Ok(_) => Err(TelemetryError("VALUEERROR")),
        Err(code) => Err(TelemetryError(code)),
    };
    let detail = match parsed {
        Ok(Array(ref mut items)) => {
            for item in items.drain(..) {
                let id = text(get(&item, "id")).expect("parsed model id").to_owned();
                models.set(&id, item);
            }
            let identity = Value::object(vec![
                ("pid", num(982)),
                ("kind", s("lmstudio")),
                ("executable", s(EXE)),
            ]);
            update(
                &mut row,
                [
                    ("state", s("live")),
                    ("ageSeconds", Float(0.)),
                    ("verifiedListener", identity),
                    ("modelsComplete", Bool(true)),
                ],
            );
            "Local model inventory sampled".into()
        }
        Ok(_) => unreachable!(),
        Err(TelemetryError("TIMEOUTERROR")) => {
            update(
                &mut row,
                [
                    ("state", s("unavailable")),
                    ("ageSeconds", Null),
                    ("reasonCode", s("timeout")),
                ],
            );
            "Local inventory timed out or unavailable".into()
        }
        Err(TelemetryError("_INCOMPLETEINVENTORYERROR")) => {
            update(
                &mut row,
                [
                    ("state", s("error")),
                    ("ageSeconds", Null),
                    ("modelsComplete", Bool(false)),
                ],
            );
            let items = array(get(input.as_ref().expect("parsed payload"), "models"));
            let cause = incomplete_reason(items);
            format!("Local inventory incomplete: {cause}; this source cannot establish the loaded count")
        }
        Err(TelemetryError(code)) => {
            let reason = match code {
                "VALUEERROR" => "schema_invalid",
                "FILENOTFOUNDERROR" | "PERMISSIONERROR" | "OSERROR" => "read_error",
                "CONNECTIONREFUSEDERROR" => "refused",
                "JSONDECODEERROR" | "UNICODEERROR" | "UNICODEDECODEERROR" => "non_json",
                _ => panic!("unexpected inventory refusal {code}"),
            };
            update(
                &mut row,
                [
                    ("state", s("error")),
                    ("ageSeconds", Null),
                    ("reasonCode", s(reason)),
                ],
            );
            "Local inventory invalid or unavailable".into()
        }
    };
    row.set("detail", Value::string(detail + &suffix));
    row
}

// telemetry_inventory.py: def _parse_api(payload, now)
fn incomplete_reason(items: &[Value]) -> &'static str {
    if items.len() > 256 {
        return "model list exceeds 256 entries";
    }
    if let Some(first) = items.iter().position(|item| !matches!(item, Object(_))) {
        let prefix = Value::object(vec![("models", Array(items[..first].to_vec()))]);
        if inventory::parse_api(&prefix, NOW).is_ok() {
            return "invalid model row";
        }
    }
    "invalid or duplicate model identifier"
}

// telemetry.py: def _collect_lms_activity(sampled, sources, models_by_id)
fn merge_activity(input: Input, models: &mut Value) -> (Value, Value) {
    let mut src = Value::object(vec![
        ("id", s("lms-ps")),
        ("label", s("LM Studio activity")),
    ]);
    let parsed = match &input {
        Err("TIMEOUTERROR") => {
            update(
                &mut src,
                [
                    ("state", s("unavailable")),
                    ("ageSeconds", Null),
                    ("detail", s("lms status timed out")),
                ],
            );
            return (src, Array(vec![]));
        }
        Ok(v @ Object(_)) => inventory::parse_lms_detailed(v, NOW),
        _ => Err(LmsFailure::MissingList),
    };
    let result = parsed.and_then(|mut rows| {
        inventory::merge_cli_rows(models, &mut rows, true).map_err(|TelemetryError(code)| {
            assert_eq!(code, "_INCOMPLETEINVENTORYERROR");
            LmsFailure::Incomplete(
                "Local inventory incomplete: instance identifier conflicts with another model key; \
                 this source cannot establish the loaded count",
            )
        })
    });
    let instances = match result {
        Ok(items) => {
            update(
                &mut src,
                [
                    ("state", s("live")),
                    ("modelsComplete", Bool(true)),
                    ("ageSeconds", Float(0.)),
                    ("detail", s("Loaded models and reported activity sampled")),
                ],
            );
            items
        }
        Err(error) => {
            update(&mut src, [("state", s("error")), ("ageSeconds", Null)]);
            let detail = match error {
                LmsFailure::Incomplete(detail) => {
                    src.set("modelsComplete", Bool(false));
                    detail
                }
                LmsFailure::MissingList => "lms status invalid or unavailable",
            };
            src.set("detail", s(detail));
            Array(vec![])
        }
    };
    (src, instances)
}

// invariant_pipeline.py: def collect(*, api=None, cli=None, peers=None)
pub fn collect_inputs(api: Input, cli: Input, peers: Vec<Value>) -> Value {
    let mut models = Object(vec![]);
    let inventory = inventory_source(api, &mut models);
    let (activity, instances) = merge_activity(cli, &mut models);
    let unknown = || Value::object(vec![("state", s("unknown"))]);
    let source = |id| {
        Value::object(vec![
            ("id", s(id)),
            ("state", s("unavailable")),
            ("ageSeconds", Null),
            ("detail", s("Fixture unavailable")),
        ])
    };
    let afm = unknown();
    let mut sources = vec![
        inventory,
        activity,
        telemetry::afm_source(&afm),
        source("pipeline-router"),
        source("windows-worker"),
    ];
    sources.extend(peers.iter().map(|peer| get(peer, "source").clone()));
    sources.extend(["canary", "nisi-v02-runtime", "windows-jobs"].map(source));
    let mut sources = Array(sources);
    inventory::flag_oversized_inventory(&mut sources, &models);
    inventory::inventory_complete(&mut sources, &models);
    let Object(models) = &mut models else {
        unreachable!()
    };
    let peers = Array(peers);
    let mut worker = unknown();
    worker.set("headless", unknown());
    let mut snapshot = Value::object(vec![
        ("schemaVersion", num(1)),
        ("host", s("mac")),
        (
            "observedAt",
            Value::string(machine_state::utc_iso(&Float(NOW)).expect("clock")),
        ),
        ("sampledAt", Float(NOW)),
        (
            "models",
            Array(models.drain(..).take(256).map(|(_, row)| row).collect()),
        ),
        ("localInstanceObservations", instances),
        ("afm", afm),
        ("sources", sources),
        (
            "pipeline",
            Value::object(vec![("status", s("unknown")), ("pipelines", Array(vec![]))]),
        ),
        ("onlineCodeMode", unknown()),
        ("windowsWorker", worker),
        (
            "windowsLive",
            telemetry::windows_live_feed(&peers).unwrap_or(Null),
        ),
        (
            "windowsJobs",
            Value::object(vec![
                ("journal", s("absent")),
                ("inFlight", Array(vec![])),
                ("recent", Array(vec![])),
            ]),
        ),
        ("canary", Value::object(vec![("enabled", Null)])),
        (
            "nisiV02",
            Value::object(vec![("runtimeIntegrity", s("UNKNOWN"))]),
        ),
        ("pair", Null),
    ]);
    snapshot.set(
        "machines",
        machine_state::machines_summary(&snapshot, &peers).expect("fixture machines"),
    );
    snapshot.set("components", Array(vec![]));
    snapshot
}

// invariant_pipeline.py: def matrix()
pub fn matrix() -> Vec<Value> {
    let mut cases = vec![Object(vec![])];
    for name in SOURCES {
        cases.extend(MODES.map(|mode| Value::object(vec![(name, s(mode))])));
    }
    for (i, first) in SOURCES.iter().enumerate() {
        for second in &SOURCES[i + 1..] {
            for a in MODES {
                cases.extend(MODES.map(|b| Value::object(vec![(first, s(a)), (second, s(b))])));
            }
        }
    }
    cases.extend(
        MODES.map(|mode| Value::object(vec![("model-age", s(mode)), ("profile", s("idle"))])),
    );
    cases.extend(
        [
            ("profile", s("idle")),
            ("profile", s("empty")),
            ("feed-age", s("stale")),
            ("feed-age", s("future")),
            ("router", s("projection-cap")),
            ("combined-cap", Bool(true)),
            ("windows", s("partial-zero")),
            ("jobs", s("partial-success")),
        ]
        .map(|entry| Value::object(vec![entry])),
    );
    cases
}

// invariant_pipeline.py: def generate()
fn model_snapshot(mutations: &Value) -> Value {
    let mode = |name| text(get(mutations, name));
    let mut api = model_input("api", mode("api"));
    let mut cli = model_input("cli", mode("cli"));
    if get(mutations, "combined-cap").truthy() {
        let inactive = (0..256)
            .map(|i| {
                Value::object(vec![
                    ("key", Value::string(format!("inactive-{i}"))),
                    ("loaded_instances", Array(vec![])),
                ])
            })
            .collect();
        api = Ok(Value::object(vec![("models", Array(inactive))]));
        cli = Ok(Value::object(vec![(
            "models",
            Array(vec![Value::object(vec![
                ("identifier", s("outside")),
                ("status", s("generating")),
            ])]),
        )]));
    }
    match mode("profile") {
        Some("idle") => rows_mut(cli.as_mut().expect("idle model fixture"), "models")[0]
            .set("status", s("idle")),
        Some("empty") => {
            api = Ok(Value::object(vec![("models", Array(vec![]))]));
            cli = api.clone();
        }
        _ => {}
    }
    let peers = ["windows", "linux"].map(|p| peer(p, mode(p))).to_vec();
    let mut snap = collect_inputs(api, cli, peers);
    for (name, id) in [("api", "lmstudio-api"), ("cli", "lms-ps")] {
        if let Some(age) = mutated_age(mode(name)) {
            for key in ["sources", "models"] {
                for row in rows_mut(&mut snap, key) {
                    if text(get(row, "id")) == Some(id) || text(get(row, "source")) == Some(id) {
                        row.set("ageSeconds", age.clone());
                    }
                }
            }
        }
    }
    if let Some(mode) = mode("model-age") {
        for row in rows_mut(&mut snap, "models") {
            if mode == "missing" {
                let Object(items) = row else { unreachable!() };
                items.retain(|(k, _)| k != "ageSeconds");
            } else {
                row.set(
                    "ageSeconds",
                    if mode == "malformed" {
                        s("bad")
                    } else {
                        mutated_age(Some(mode)).unwrap_or(Null)
                    },
                );
            }
        }
    }
    let local = machine_state::local_summary(&snap).expect("local machine");
    rows_mut(&mut snap, "machines")[0] = local;
    snap
}

// invariant_pipeline.py: def generate()
pub fn generate(root: &Path) -> impl Iterator<Item = Value> {
    use std::collections::HashMap;
    let modes = std::iter::once(None).chain(MODES.map(Some));
    let routers = modes
        .clone()
        .chain([Some("projection-cap")])
        .map(|m| (m, router_fixture(root, m)))
        .collect::<HashMap<_, _>>();
    let workers = modes
        .clone()
        .map(|m| (m, worker(m, root)))
        .collect::<HashMap<_, _>>();
    let journals = modes
        .clone()
        .chain([Some("partial-success")])
        .map(|m| (m, jobs(m)))
        .collect::<HashMap<_, _>>();
    let activities = modes
        .map(|m| (m, activity_fixture(root, m)))
        .collect::<HashMap<_, _>>();
    matrix().into_iter().map(move |mutations| {
        let mode = |name| text(get(&mutations, name));
        let mut snap = model_snapshot(&mutations);
        let ((pipe, router_source), online) = routers[&mode("router")].clone();
        let (worker, worker_source) = workers[&mode("worker")].clone();
        let (callers, caller_source) = callers(mode("callers"), snap.get("models"));
        let (jobs, job_source) = journals[&mode("jobs")].clone();
        let act = &activities[&mode("activity")];
        let activity = crate::eci_fast_check::values::subset(
            act,
            "runs historyBound sampledAt currentEvidence complete",
        );
        update(
            &mut snap,
            [
                ("pipeline", pipe),
                ("onlineCodeMode", online),
                ("windowsWorker", worker),
                ("localCallers", callers),
                ("windowsJobs", jobs),
                ("activity", activity),
            ],
        );
        let mut replacements = vec![router_source, worker_source, caller_source, job_source];
        replacements.extend_from_slice(array(get(act, "sources")));
        let sources = rows_mut(&mut snap, "sources");
        sources.retain(|src| !replacements.iter().any(|r| r.get("id") == src.get("id")));
        sources.extend(replacements);
        snap.set(
            "components",
            Array(vec![
                Value::object(vec![
                    ("id", s("nisi")),
                    ("label", s("Nisi route adapter")),
                    ("state", s("unknown")),
                    ("detail", s("v0.2 pins verified; loaded models unknown")),
                ]),
                Value::object(vec![
                    ("id", s("jev")),
                    ("label", s("Jev")),
                    ("state", s("unavailable")),
                    (
                        "detail",
                        s("No private Jev opt-in file; no archived Jev judgment yet"),
                    ),
                    ("lastJudgedAgeSeconds", Null),
                ]),
            ]),
        );
        let now = NOW
            + match mode("feed-age") {
                Some("stale") => 10.,
                Some("future") => -10.,
                _ => 0.,
            };
        let published = publish(snap, now);
        let (presence, error) = match publisher::presence(&published) {
            Ok(doc) => (doc, Null),
            Err(message) => (Null, s(message)),
        };
        Value::object(vec![
            ("case", mutations),
            ("now", Float(now)),
            ("snapshot", published),
            ("presence", presence),
            ("presenceError", error),
        ])
    })
}
