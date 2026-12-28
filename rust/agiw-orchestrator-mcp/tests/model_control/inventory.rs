use crate::fuzz_support::{soup, XorShift64Star};
use crate::{compare, Temp};
use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::json::{self, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::mem_guard_common::GIB;
use agiw_orchestrator_mcp::model_control::{self as control, Outcome};
use std::fmt::Write;
use std::fs;

const SCRIPT: &str = r#"
import json, sys, types
sys.path.insert(0, sys.argv[1])
import model_control as m
m.time = types.SimpleNamespace(time=lambda: 1000.0)

def outcome(func, *args):
    try:
        return {"ok":func(*args)}
    except Exception as exc:
        return {"raised":type(exc).__name__.upper(), "message":str(exc), "status":getattr(exc, "status", None)}

def config():
    if cfg is None:
        raise OSError("fixture")
    return cfg

for line in sys.stdin:
    snap, action, selected, key, after, cfg = json.loads(line)
    rows = snap.get("models") if isinstance(snap, dict) else None
    rows = rows if isinstance(rows, list) else []
    row = rows[0] if rows else None
    result = [
        outcome(m._target, snap, action, selected),
        outcome(m._source_live, snap, "lmstudio-api"),
        outcome(m.load_need_bytes, row),
        outcome(m._memory_gate, snap, row, config),
        outcome(m._exact_loaded_instance, rows, selected, key),
        outcome(m._observed, snap, action, selected, key, after),
        outcome(m._positive_settlement, snap, action, selected, key, after),
    ]
    print(json.dumps(result, sort_keys=True, separators=(",", ":")))
"#;

const MODEL: &str = "Publisher/draft-v2:3_0+Q4.gguf";

// model_control.py: def _target(snapshot, action, model_id)
fn outcome(result: Outcome<Value>) -> Value {
    match result {
        Ok(value) => Value::object(vec![("ok", value)]),
        Err(error) => Value::object(vec![
            ("raised", Value::string(error.code())),
            ("message", Value::string(error.message)),
            (
                "status",
                error
                    .status
                    .map_or(Value::Null, |v| Value::integer(v.into())),
            ),
        ]),
    }
}

// model_control.py: def _target(snapshot, action, model_id)
fn row(loaded: bool) -> Value {
    Value::object(vec![
        ("host", s("mac")),
        ("id", s(MODEL)),
        ("modelKey", s(MODEL)),
        ("instanceId", if loaded { s(MODEL) } else { Value::Null }),
        (
            "loadedInstanceIds",
            Value::Array(if loaded { vec![s(MODEL)] } else { vec![] }),
        ),
        ("state", s(if loaded { "idle" } else { "unloaded" })),
        ("loaded", Value::Bool(loaded)),
        ("queued", Value::integer(0)),
        ("ageSeconds", Value::integer(0)),
        ("sizeBytes", Value::integer(16 * GIB)),
        ("source", s(if loaded { "lms-ps" } else { "lmstudio-api" })),
    ])
}

// model_control.py: def _source_live(snapshot, source_id)
fn sources(ids: &[&str]) -> Value {
    Value::Array(
        ids.iter()
            .map(|id| Value::object(vec![("id", s(id)), ("state", s("live"))]))
            .collect(),
    )
}

// model_control.py: def _target(snapshot, action, model_id)
fn sample(rows: Vec<Value>) -> Value {
    Value::object(vec![
        ("sampledAt", Value::Float(1000.0)),
        ("sources", sources(&["lmstudio-api", "lms-ps"])),
        ("models", Value::Array(rows)),
        (
            "memory",
            Value::object(vec![
                ("ramBytes", Value::integer(64 * GIB)),
                ("availablePercent", Value::integer(60)),
                ("pressure", Value::integer(1)),
            ]),
        ),
    ])
}

#[test]
fn overlays_do_not_refresh_model_evidence() {
    let mut model = row(true);
    model.set("ageSeconds", Value::Float(0.8));
    let mut snapshot = sample(vec![model]);
    snapshot.set("fullSampledAt", Value::Float(999.2));
    assert!(!control::observed(&snapshot, "load", MODEL, MODEL, 999.5).unwrap());
    assert!(!control::positive_settlement(&snapshot, "load", MODEL, MODEL, 999.5, 1000.1).unwrap());
    assert!(control::target(&snapshot, &s("unload"), &s(MODEL), 1002.7).is_err());
    snapshot.set("fullSampledAt", Value::Float(1000.0));
    assert!(control::target(&snapshot, &s("unload"), &s(MODEL), 1002.7).is_err());
}

#[test]
// model_control.py: def _positive_settlement(snapshot, action, model_id, model_key, after)
fn inventory_and_admission() {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(512, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let home = Temp::new();
    let mut input = String::new();
    let mut expected = String::new();
    let mut check =
        |snap: Value, action: &str, id: &str, key: &str, after: f64, cfg: Option<Value>| {
            let rows = match snap.get("models") {
                Some(Value::Array(values)) => values.as_slice(),
                _ => &[],
            };
            let selected = rows.first().unwrap_or(const { &Value::Null });
            let result = Value::Array(vec![
                outcome(control::target(&snap, &s(action), &s(id), 1000.0).cloned()),
                outcome(control::source_live(&snap, "lmstudio-api").map(Value::Bool)),
                outcome(Ok(Value::integer(control::load_need_bytes(selected)))),
                outcome(
                    control::memory_gate(&snap, selected, || cfg.clone()).map(|()| Value::Null),
                ),
                outcome(Ok(Value::Bool(control::exact_loaded_instance(
                    rows, id, key,
                )))),
                outcome(control::observed(&snap, action, id, key, after).map(Value::Bool)),
                outcome(
                    control::positive_settlement(&snap, action, id, key, after, 1000.0)
                        .map(Value::Bool),
                ),
            ]);
            let args = Value::Array(vec![
                snap,
                s(action),
                s(id),
                s(key),
                Value::Float(after),
                cfg.unwrap_or(Value::Null),
            ]);
            writeln!(input, "{}", json::dumps(&args, json::DUMPS_COMPACT)).unwrap();
            writeln!(expected, "{}", json::dumps(&result, DUMPS_COMPACT_SORTED)).unwrap();
        };
    let mut model = row(false);
    model.set("name", json::loads_with_message(r#""n\ud800""#).unwrap());
    let mut snap = sample(vec![model]);
    snap.set(
        "memory",
        json::loads_with_message(r#"{"suggestions":["s\ud800"]}"#).unwrap(),
    );
    check(snap, "load", MODEL, MODEL, 999.0, None);
    let bad = [
        Value::Null,
        Value::Bool(false),
        Value::Bool(true),
        Value::integer(0),
        Value::integer(1),
        Value::Float(0.0),
        Value::Float(f64::NAN),
        Value::Float(f64::INFINITY),
        Value::Integer("9".repeat(330)),
        s(""),
        s("unknown"),
        Value::Array(vec![]),
        Value::object(vec![]),
    ];
    for loaded in [false, true] {
        let action = if loaded { "unload" } else { "load" };
        let normal = row(loaded);
        let base = sample(vec![normal.clone()]);
        check(base.clone(), action, MODEL, MODEL, 999.0, None);
        check(
            base.clone(),
            if loaded { "load" } else { "unload" },
            MODEL,
            MODEL,
            999.0,
            None,
        );
        check(base.clone(), action, MODEL, MODEL, 1000.0, None);
        check(
            sample(vec![normal.clone(), normal.clone()]),
            action,
            MODEL,
            MODEL,
            999.0,
            None,
        );
        for sampled in [996.999, 997.0, 1000.5, 1000.501] {
            let mut snap = base.clone();
            snap.set("sampledAt", Value::Float(sampled));
            check(snap, action, MODEL, MODEL, 996.0, None);
        }
        for source in [
            sources(&["lmstudio-api"]),
            sources(&["lms-ps"]),
            Value::Array(bad.to_vec()),
        ] {
            let mut snap = base.clone();
            snap.set("sources", source);
            check(snap, action, MODEL, MODEL, 999.0, None);
        }
        for value in &bad {
            check(value.clone(), action, MODEL, MODEL, 999.0, None);
            check(
                sample(vec![value.clone()]),
                action,
                MODEL,
                MODEL,
                999.0,
                None,
            );
            for field in ["sampledAt", "fullSampledAt", "models", "sources", "memory"] {
                let mut snap = base.clone();
                snap.set(field, value.clone());
                check(snap, action, MODEL, MODEL, 999.0, None);
            }
            for field in [
                "ageSeconds",
                "host",
                "id",
                "state",
                "loaded",
                "queued",
                "source",
                "instanceId",
                "loadedInstanceIds",
                "modelKey",
                "sizeBytes",
            ] {
                let mut changed = normal.clone();
                changed.set(field, value.clone());
                check(sample(vec![changed]), action, MODEL, MODEL, 999.0, None);
            }
        }
        for id in [
            "",
            "-a",
            "a ",
            "a\n",
            "Å",
            &"x".repeat(160),
            &"x".repeat(161),
        ] {
            let mut changed = normal.clone();
            for field in ["modelKey", "id", "instanceId"] {
                changed.set(field, s(id));
            }
            changed.set("loadedInstanceIds", Value::Array(vec![s(id)]));
            check(sample(vec![changed]), action, id, id, 999.0, None);
        }
    }
    for age in [-0.001, 3.0, 3.001] {
        let mut changed = row(true);
        changed.set("ageSeconds", Value::Float(age));
        for action in ["load", "unload"] {
            check(
                sample(vec![changed.clone()]),
                action,
                MODEL,
                MODEL,
                999.0,
                None,
            );
        }
    }
    for size in [-1, 0, 1, (1 << 50) - 1, 1 << 50, (1 << 50) + 1] {
        let mut changed = row(false);
        changed.set("sizeBytes", Value::integer(size));
        check(sample(vec![changed]), "load", MODEL, MODEL, 999.0, None);
    }
    let mut api = row(true);
    api.set("source", s("lmstudio-api"));
    api.set("loadedInstanceIds", Value::Array(vec![s("instance")]));
    let mut cli = row(true);
    cli.set("id", s("instance"));
    cli.set("instanceId", s("instance"));
    cli.set("loadedInstanceIds", Value::Null);
    for rows in [
        vec![api.clone(), cli.clone()],
        vec![api.clone(), cli.clone(), cli.clone()],
        vec![api.clone()],
        vec![cli.clone()],
    ] {
        check(sample(rows.clone()), "load", MODEL, MODEL, 999.0, None);
        check(sample(rows), "unload", "instance", MODEL, 999.0, None);
    }
    for cfg in [
        Value::object(vec![("floor_gib", Value::Null)]),
        Value::object(vec![("floor_fraction", Value::Bool(true))]),
        Value::object(vec![("watch_available_percent", s("invalid"))]),
        Value::object(vec![("notes", Value::integer(1))]),
    ] {
        check(
            sample(vec![row(false)]),
            "load",
            MODEL,
            MODEL,
            999.0,
            Some(cfg),
        );
    }
    for (key, readings) in [
        ("floor_fraction", vec![]),
        ("critical_swap_fraction", vec![]),
        ("critical_vm_free_gib", vec![]),
        ("tight_compressor_fraction", vec![]),
        ("watch_available_percent", vec![("availablePercent", 1)]),
        (
            "watch_available_percent",
            vec![
                ("availablePercent", 1),
                ("ramBytes", 64 * GIB),
                ("compressedBytes", 1),
            ],
        ),
        (
            "watch_swap_fraction",
            vec![("ramBytes", 64 * GIB), ("swapUsedBytes", 40 * GIB)],
        ),
        (
            "tight_swap_fraction",
            vec![("ramBytes", 64 * GIB), ("swapUsedBytes", 4 * GIB)],
        ),
        (
            "watch_compressor_fraction",
            vec![("ramBytes", 64 * GIB), ("compressedBytes", 4 * GIB)],
        ),
    ] {
        let mut snap = sample(vec![row(false)]);
        snap.set(
            "memory",
            Value::object(
                readings
                    .into_iter()
                    .map(|(k, n)| (k, Value::integer(n)))
                    .collect(),
            ),
        );
        check(
            snap,
            "load",
            MODEL,
            MODEL,
            999.0,
            Some(Value::object(vec![(key, Value::Null)])),
        );
    }
    let mut snap = sample(vec![row(false)]);
    snap.set(
        "memory",
        Value::object(vec![("availablePercent", Value::Integer("9".repeat(330)))]),
    );
    check(snap, "load", MODEL, MODEL, 999.0, None);
    for _ in 0..count {
        let mut changed = row(rng.below(2) == 0);
        let mut action = *rng.choice(&["load", "unload"]);
        let mut id = MODEL;
        let mut key = MODEL;
        let after = *rng.choice(&[998.5, 999.0, 1000.0]);
        let cfg = (rng.below(2) == 0)
            .then(|| Value::object(vec![("floor_gib", Value::integer(rng.below(64) as i128))]));
        let random = soup(&mut rng, 8);
        changed.set(
            "sizeBytes",
            Value::integer(rng.below(70 * GIB as usize) as i128),
        );
        if rng.below(2) == 0 {
            changed.set("name", s(&random));
        }
        let mut rows = vec![changed];
        match rng.below(10) {
            0 => action = &random,
            1 => id = &random,
            2 => key = &random,
            3 => rows.push(rng.choice(&bad).clone()),
            4 => rows.push(rows[0].clone()),
            5 => rows = vec![api.clone(), cli.clone()],
            6 => rows[0].set("queued", rng.choice(&bad).clone()),
            7 => rows[0].set("ageSeconds", Value::Float(rng.below(5000) as f64 / 1000.0)),
            _ => (),
        }
        let mut snap = sample(rows);
        snap.set(
            "memory",
            Value::object(vec![
                (
                    "ramBytes",
                    Value::integer(*rng.choice(&[8, 32, 64, 128]) * GIB),
                ),
                (
                    "availablePercent",
                    Value::Float(rng.below(1020) as f64 / 10.0),
                ),
                ("pressure", Value::integer(*rng.choice(&[1, 1, 1, 2, 4]))),
                (
                    "suggestions",
                    Value::Array(vec![
                        Value::integer(1),
                        Value::Null,
                        s(""),
                        s(&random),
                        s("Free memory"),
                    ]),
                ),
            ]),
        );
        check(snap, action, id, key, after, cfg);
    }
    compare(SCRIPT, &home.0, &input, &expected);
}

#[test]
// model_control.py: def _memory_config()
fn memory_config() {
    let home = Temp::new();
    let mut input = String::new();
    let mut expected = String::new();
    for name in [
        "missing",
        "empty",
        "invalid",
        "overrides",
        "ignored",
        "directory",
        "link",
        "large",
        "encoding",
        "overflow",
        "unknown",
    ] {
        let path = home.0.join(name);
        match name {
            "missing" => (),
            "empty" => fs::write(&path, "{}").unwrap(),
            "invalid" => fs::write(&path, "{").unwrap(),
            "overrides" => fs::write(&path, r#"{"floor_gib":1,"notifications":false}"#).unwrap(),
            "ignored" => fs::write(&path, r#"{"floor_fraction":true,"notifications":2}"#).unwrap(),
            "directory" => fs::create_dir(&path).unwrap(),
            "link" => std::os::unix::fs::symlink(home.0.join("overrides"), &path).unwrap(),
            "large" => fs::write(&path, vec![b' '; 16385]).unwrap(),
            "encoding" => fs::write(&path, [0xff]).unwrap(),
            "overflow" | "unknown" => {
                let key = if name == "overflow" {
                    "floor_fraction"
                } else {
                    "unknown"
                };
                let config = Value::object(vec![
                    ("notifications", Value::Bool(false)),
                    (key, Value::Integer("9".repeat(330))),
                ]);
                fs::write(&path, json::dumps(&config, json::DUMPS_COMPACT)).unwrap();
            }
            _ => unreachable!(),
        }
        writeln!(input, "{name}").unwrap();
        writeln!(
            expected,
            "{}",
            json::dumps(&control::memory_config(&path), DUMPS_COMPACT_SORTED)
        )
        .unwrap();
    }
    compare(
        r#"
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import model_control as m
for line in sys.stdin:
    m.mem_guard.CONFIG_PATH = Path(sys.argv[2]) / line.strip()
    print(json.dumps(m._memory_config(), sort_keys=True, separators=(",",":")))
"#,
        &home.0,
        &input,
        &expected,
    );
}
