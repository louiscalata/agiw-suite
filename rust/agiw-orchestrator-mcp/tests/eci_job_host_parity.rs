mod eci_job_support;
mod fuzz_support;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, at, num, s, text, without};
use agiw_orchestrator_mcp::eci_job_host::{self as host, Host};
use agiw_orchestrator_mcp::eci_job_routes::{PREVIEW_PATH, STATUS_PATH};
use agiw_orchestrator_mcp::eci_jobs::JobError;
use agiw_orchestrator_mcp::json::{
    self, Value,
    Value::{Array, Bool, Null},
};
use eci_job_support::Temp;
use fuzz_support::{soup, XorShift64Star};
use std::fmt::Write;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock, TryLockError};

const SCRIPT: &str = include_str!("eci_job_host.pyfragment");
const QUERY: &str = "submission_id=fixture-1&target=registry:fixture:fast&model_id=synthetic&sample_set=screen&count=1";

// A fork can keep engine.lock open until exec.
static CHILD_PROCESSES: RwLock<()> = RwLock::new(());

fn oracle(script: &str, inputs: &[Value]) -> Vec<Value> {
    let _child = CHILD_PROCESSES.read().unwrap();
    eci_job_support::oracle(script, inputs)
}

// eci_job_host.py: def read_config(path)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5eed_a61f, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(100, |s| s.parse().unwrap());
    (XorShift64Star::new(seed), count)
}

// eci_job_host.py: def read_config(path)
fn example(kind: &str, arg: Value) -> Value {
    Array(vec![s(kind), arg])
}

// eci_job_host.py: def read_config(path)
fn compare(cases: &[Value]) {
    for (case, expected) in cases.iter().zip(oracle(SCRIPT, cases)) {
        let args = array(case);
        let arg = &args[1];
        let actual = match text(&args[0]) {
            "unique" => {
                let pairs: Vec<_> = array(arg)
                    .iter()
                    .map(|pair| {
                        let pair = array(pair);
                        (text(&pair[0]).to_owned(), pair[1].clone())
                    })
                    .collect();
                host::unique(&pairs)
            }
            "constant" => host::reject_constant(text(arg)),
            "directory" => host::directory(arg).map(s),
            "bytes" => host::read_bytes(Path::new(text(arg))).map(|bytes| {
                let mut encoded = String::new();
                for b in bytes {
                    write!(encoded, "{b:02x}").unwrap();
                }
                Value::string(encoded)
            }),
            "config" => host::read_config(Path::new(text(arg))),
            "registry" => {
                let registry = arg.clone();
                host::registry_targets(Arc::new(move || registry.clone()))()
            }
            "host" => run_host(Path::new(text(&array(arg)[0])), array(&array(arg)[1])),
            _ => unreachable!(),
        }
        .unwrap_or_else(|e: JobError| Array(vec![s(e.code()), s(&e.message)]));
        assert_eq!(
            json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
            json::dumps(&expected, json::DUMPS_COMPACT_SORTED),
            "{case:?}"
        );
    }
}

// eci_job_host.py: def _registry_targets(registry)
fn lane() -> Value {
    Value::object(vec![
        ("id", s("fast")),
        ("label", s("Fast")),
        ("localPort", num(26946)),
        ("contextTokens", num(16384)),
    ])
}

// eci_job_host.py: def _registry_targets(registry)
fn registry(lanes: Vec<Value>) -> Value {
    let machine = Value::object(vec![
        ("id", s("fixture")),
        ("label", s("Synthetic")),
        ("lanes", Array(lanes)),
    ]);
    Value::object(vec![
        ("schemaVersion", num(1)),
        ("machines", Array(vec![machine])),
    ])
}

#[test]
// eci_job_host.py: def _unique(pairs)
fn hooks_paths_and_registry_match_python() {
    let mut cases = Vec::new();
    let pair = Array(vec![s("a"), num(3)]);
    let other = Array(vec![s("A"), Null]);
    for pairs in [
        vec![],
        vec![pair.clone()],
        vec![pair.clone(), other.clone()],
        vec![pair.clone(), other, pair.clone()],
    ] {
        cases.push(example("unique", Array(pairs)));
    }
    for constant in ["NaN", "Infinity", "-Infinity"] {
        cases.push(example("constant", s(constant)));
    }
    for value in [
        Null,
        num(1),
        Array(vec![]),
        s(""),
        s("relative"),
        s("/"),
        s("/a/../b"),
        s("/a/./b"),
        s("//a//b/"),
        s("/a/.../b"),
        s(format!("/{}", "界".repeat(1023))),
        s(format!("/{}", "界".repeat(1024))),
        json::loads_with_message(&format!(r#""/{}""#, r"\ud800".repeat(1023))).unwrap(),
    ] {
        cases.push(example("directory", value));
    }
    for value in [
        Null,
        Value::object(vec![("error", s("config_invalid"))]),
        registry(vec![lane()]),
    ] {
        cases.push(example("registry", value));
    }
    let (mut rng, count) = corpus();
    for i in 0..count {
        let key = s(soup(&mut rng, 4));
        let value = if i % 2 == 0 {
            key.clone()
        } else {
            s(soup(&mut rng, 3))
        };
        cases.push(example(
            "unique",
            Array(vec![
                Array(vec![key, num(i)]),
                Array(vec![value, Bool(true)]),
            ]),
        ));
        cases.push(example(
            "directory",
            s(format!(
                "{}{}",
                rng.choice(&["/", "", "/x/../"]),
                soup(&mut rng, 5)
            )),
        ));
        let mut item = lane();
        item.set("contextTokens", num(rng.below(65_537)));
        item.set(
            "timeoutSeconds",
            Value::Float((rng.below(60) + 1) as f64 / 10.0),
        );
        item.set("thinking", s(rng.choice(&["on", "off", "unknown"])));
        if i % 2 == 0 {
            item.set(
                "speculative",
                Value::object(vec![
                    ("enabled", Bool(true)),
                    ("backend", s("llama.cpp")),
                    ("modelKey", s("synthetic")),
                    ("nMin", num(1)),
                    ("nMax", num(8)),
                ]),
            );
        }
        cases.push(example("registry", registry(vec![item])));
    }
    compare(&cases);
}

// eci_job_host.py: def read_config(path)
fn path_value(path: &Path) -> Value {
    s(path.to_str().unwrap())
}

// eci_job_host.py: def read_config(path)
fn fixture(root: &Path) -> Value {
    let sets = Value::object(vec![
        (
            "screen",
            Array(vec![path_value(&root.join("samples.json"))]),
        ),
        (
            "absent",
            Array(vec![path_value(&root.join("missing.json"))]),
        ),
    ]);
    Value::object(vec![
        ("state_dir", path_value(&root.join("state"))),
        ("dataset_dir", path_value(&root.join("dataset"))),
        ("sample_sets", sets),
        ("allowed_targets", Array(vec![s("registry:fixture:fast")])),
        ("max_wall_budget_s", s("90.5")),
        ("default_wall_budget_s", s("60")),
    ])
}

// eci_job_host.py: def _read_bytes(path)
fn write(path: &Path, raw: impl AsRef<[u8]>, mode: u32) {
    fs::write(path, raw).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
// eci_job_host.py: def _read_bytes(path)
fn ownership_modes_and_lengths_match_python() {
    let temp = Temp::new();
    let root = &temp.0;
    let config = json::dumps(&fixture(root), json::DUMPS_COMPACT);
    let mut paths = vec![
        s("relative.json"),
        path_value(&root.join("missing")),
        path_value(root),
        path_value(&root.join("state/../good")),
        path_value(&root.join("bad\0name")),
    ];
    for (name, mode) in [
        ("good", 0o600),
        ("readable", 0o644),
        ("group", 0o620),
        ("world", 0o602),
    ] {
        let path = root.join(name);
        write(&path, &config, mode);
        paths.push(path_value(&path));
    }
    paths.push(path_value(&root.join("good/.")));
    let link = root.join("symlink");
    symlink(root.join("good"), &link).unwrap();
    paths.push(path_value(&link));
    for width in [host::MAX_CONFIG_BYTES, host::MAX_CONFIG_BYTES + 1] {
        let path = root.join(format!("width-{width}"));
        let mut bytes = config.clone().into_bytes();
        bytes.resize(width, b' ');
        write(&path, bytes, 0o600);
        paths.push(path_value(&path));
    }
    let invalid = root.join("invalid");
    write(&invalid, [0xff, 0xff], 0o600);
    paths.push(path_value(&invalid));
    assert_eq!(paths.len(), 14);
    let cases: Vec<_> = paths
        .into_iter()
        .flat_map(|arg| [example("bytes", arg.clone()), example("config", arg)])
        .collect();
    compare(&cases);
}

// eci_job_host.py: def read_config(path)
fn changed(value: &Value, key: &str, item: Value) -> Value {
    let mut v = value.clone();
    v.set(key, item);
    v
}

// eci_job_host.py: def read_config(path)
fn samples(root: &Path, sets: usize, files: usize) -> Value {
    let paths = Array(
        (0..files)
            .map(|i| path_value(&root.join(format!("sample-{i}"))))
            .collect(),
    );
    Value::Object(
        (0..sets)
            .map(|i| (format!("set-{i}").into(), paths.clone()))
            .collect(),
    )
}

#[test]
// eci_job_host.py: def read_config(path)
fn exact_config_and_bad_shapes_match_python() {
    let temp = Temp::new();
    let root = &temp.0;
    let value = fixture(root);
    let mut docs = vec![
        value.clone(),
        Null,
        Array(vec![]),
        changed(&value, "gate", Bool(true)),
    ];
    for field in [
        "state_dir",
        "dataset_dir",
        "sample_sets",
        "allowed_targets",
        "max_wall_budget_s",
        "default_wall_budget_s",
    ] {
        docs.push(without(&value, field));
    }
    let file = path_value(&root.join("sample"));
    let target = s("registry:fixture:fast");
    let targets = |n| Array((0..n).map(|i| s(format!("registry:m:l{i}"))).collect());
    let sets = |name: &str, paths: Value| Value::object(vec![(name, paths)]);
    let values = [
        ("state_dir", s("relative")),
        ("state_dir", path_value(&root.join("dataset/./"))),
        (
            "state_dir",
            s(format!("/{}", text(at(&value, "dataset_dir")))),
        ),
        ("dataset_dir", Null),
        ("dataset_dir", path_value(&root.join("a/../state"))),
        ("sample_sets", Null),
        ("sample_sets", samples(root, 0, 1)),
        ("sample_sets", samples(root, 8, 1)),
        ("sample_sets", samples(root, 9, 1)),
        ("sample_sets", samples(root, 1, 0)),
        ("sample_sets", samples(root, 1, 16)),
        ("sample_sets", samples(root, 1, 17)),
        ("sample_sets", sets("Bad", Array(vec![file.clone()]))),
        ("sample_sets", sets("valid", file.clone())),
        ("sample_sets", sets("valid", Array(vec![s("relative")]))),
        (
            "sample_sets",
            sets("valid", Array(vec![file.clone(), file])),
        ),
        ("sample_sets", sets("valid", Array(vec![num(1)]))),
        ("allowed_targets", targets(0)),
        ("allowed_targets", targets(64)),
        ("allowed_targets", targets(65)),
        ("allowed_targets", Array(vec![target.clone(), target])),
        ("allowed_targets", Array(vec![s("registry:M:lane")])),
        ("allowed_targets", Array(vec![num(1)])),
        ("max_wall_budget_s", num(120)),
        ("max_wall_budget_s", s("0")),
        ("max_wall_budget_s", s("59.999")),
        ("max_wall_budget_s", s("1".repeat(33))),
        ("default_wall_budget_s", Null),
        ("default_wall_budget_s", s("90.5")),
        ("default_wall_budget_s", s("01")),
    ];
    docs.extend(values.into_iter().map(|(k, v)| changed(&value, k, v)));
    let (mut rng, count) = corpus();
    for i in 0..count {
        let (field, item) = match i % 6 {
            0 => (
                "max_wall_budget_s",
                s(format!("{}.{}", rng.below(100), rng.below(100))),
            ),
            1 => ("default_wall_budget_s", s(soup(&mut rng, 5))),
            2 => (
                "sample_sets",
                sets(&soup(&mut rng, 3), Array(vec![path_value(root)])),
            ),
            3 => ("allowed_targets", targets(rng.below(70))),
            4 => (
                "dataset_dir",
                path_value(&root.join(format!("fixture-{}", soup(&mut rng, 3)))),
            ),
            _ => ("state_dir", s(soup(&mut rng, 4))),
        };
        docs.push(changed(&value, field, item));
    }
    let raw = json::dumps(&value, json::DUMPS_COMPACT);
    let mut texts = vec![
        format!("\u{feff}{raw}"),
        raw[..raw.len() - 1].to_owned(),
        format!("{{\"state_dir\":null,{}", &raw[1..]),
        raw.replace("\"60\"", "NaN"),
        raw.replace("\"60\"", "Infinity"),
        raw.replace("\"60\"", "-Infinity"),
        "[".repeat(1024) + &"]".repeat(1024),
        raw.replace("\"screen\":", "\"screen\":[],\"screen\":"),
    ];
    texts.extend(docs.iter().map(|v| json::dumps(v, json::DUMPS_COMPACT)));
    assert_eq!(texts.len(), 48 + count);
    let mut same = agiw_orchestrator_mcp::python_str::fsdecode(root.as_os_str()) + "/state";
    same.push_codepoint(0xd800);
    let mut alias = changed(&value, "state_dir", s(&same));
    alias.set("dataset_dir", s(same + "//./"));
    texts.push(json::dumps(&alias, json::DUMPS_COMPACT));
    let mut cases = Vec::new();
    for (i, raw) in texts.iter().enumerate() {
        let path = root.join(format!("config-{i}"));
        write(&path, raw, 0o600);
        cases.push(example("config", path_value(&path)));
    }
    compare(&cases);
}

// eci_job_host.py: def __call__(self, path, query)
fn route(host: &Host, path: &str, query: &Value) -> Value {
    let (status, body) = host.routes(&s(path), query).unwrap();
    Array(vec![num(usize::from(status)), body])
}

// eci_job_host.py: def open_host(path, *, registry=None)
fn run_host(path: &Path, updates: &[Value]) -> Result<Value, JobError> {
    let _no_inherited_flock = CHILD_PROCESSES.write().unwrap();
    let shared = Arc::new(Mutex::new((Null, 0)));
    let reader = Arc::clone(&shared);
    let opened = host::open_host(
        path,
        Some(Arc::new(move || {
            let mut state = reader.lock().unwrap();
            state.1 += 1;
            state.0.clone()
        })),
    )?;
    let status = |host: &Host| route(host, STATUS_PATH, &s(""));
    let mut results = vec![Bool(opened.engine().is_some()), status(&opened)];
    let Some(engine) = opened.engine() else {
        results.extend([
            route(&opened, PREVIEW_PATH, &s("")),
            route(&opened, "/", &s("")),
        ]);
        opened.close();
        return Ok(Array(results));
    };
    let other = host::open_host(path, None)?;
    results.push(status(&other));
    other.close();
    for update in updates {
        let args = array(update);
        shared.lock().unwrap().0 = args[0].clone();
        results.push(route(&opened, PREVIEW_PATH, &args[1]));
    }
    results.push(num(shared.lock().unwrap().1));
    let preview = &array(&results[3])[1];
    let review = Value::object(vec![
        ("reviewed", Bool(true)),
        ("review_sha256", at(preview, "review_sha256").clone()),
    ]);
    let refused = engine.submit(at(preview, "request"), &review).unwrap_err();
    results.push(Array(vec![
        s(refused.wire_code()),
        s(refused.message),
        s(refused.code),
    ]));
    assert!(matches!(
        CHILD_PROCESSES.try_read(),
        Err(TryLockError::WouldBlock)
    ));
    opened.close();
    opened.close();
    results.push(status(&opened));
    let reopened = host::open_host(path, None)?;
    results.push(status(&reopened));
    reopened.close();
    Ok(Array(results))
}

#[test]
// eci_job_host.py: def open_host(path, *, registry=None)
fn live_previews_closed_gate_unknowns_and_lock_lifetime_match_python() {
    let temp = Temp::new();
    let root = &temp.0;
    let config = root.join("config.json");
    let invalid = root.join("invalid.json");
    let broken = root.join("unusable.json");
    let value = fixture(root);
    write(&config, json::dumps(&value, json::DUMPS_COMPACT), 0o600);
    write(&invalid, b"{}", 0o600);
    let bad = changed(&value, "state_dir", path_value(&root.join("bad\0state")));
    write(&broken, json::dumps(&bad, json::DUMPS_COMPACT), 0o600);
    write(
        &root.join("samples.json"),
        r#"{"arc":{"revision":null,"items":[{"id":"1","question":"synthetic","answer":"A"}]}}"#,
        0o600,
    );
    let fast = lane();
    let normal = registry(vec![fast.clone()]);
    let update = |doc: Value| Array(vec![doc, s(QUERY)]);
    let mut updates = vec![
        update(normal.clone()),
        update(Null),
        update(registry(vec![fast.clone(), fast.clone()])),
        update(registry(vec![without(&fast, "contextTokens")])),
        update(registry(vec![changed(&fast, "contextTokens", num(8192))])),
    ];
    for (name, bad) in [
        ("id", s("FAST")),
        ("label", s("bad!")),
        ("timeoutSeconds", num(0)),
        ("timeoutSeconds", num(7)),
        ("localPort", num(0)),
        ("localPort", num(65536)),
        ("contextTokens", Bool(true)),
        ("thinking", s("invalid")),
        ("extra", Null),
        ("speculative", Value::object(vec![("enabled", Bool(true))])),
        (
            "speculative",
            Value::object(vec![("nMin", num(8)), ("nMax", num(7))]),
        ),
    ] {
        updates.push(update(registry(vec![changed(&fast, name, bad)])));
    }
    for query in [
        QUERY.replace("screen", "absent"),
        QUERY.replace("screen", "other"),
        format!("{QUERY}&wall_budget_s=91"),
        QUERY.replace("fast", "other"),
    ] {
        updates.push(Array(vec![normal.clone(), s(&query)]));
    }
    let (mut rng, count) = corpus();
    for _ in 0..count {
        let doc = registry(vec![changed(
            &fast,
            "contextTokens",
            num(rng.below(65_537)),
        )]);
        let query = format!("{QUERY}&max_tokens={}", rng.below(65_537));
        updates.push(Array(vec![doc, s(&query)]));
    }
    assert_eq!(updates.len(), 20 + count);
    let mut cases = vec![example(
        "host",
        Array(vec![path_value(&config), Array(updates)]),
    )];
    for path in [
        &invalid,
        &broken,
        &root.join("missing.json"),
        &root.join("bad\0name"),
    ] {
        cases.push(example(
            "host",
            Array(vec![path_value(path), Array(vec![])]),
        ));
    }
    let mut filename = agiw_orchestrator_mcp::python_str::fsdecode(root.as_os_str()) + "/missing";
    filename.push_codepoint(0xdcff);
    let mut data = changed(&value, "dataset_dir", s(filename.clone() + "/dataset"));
    data.set(
        "sample_sets",
        Value::object(vec![(
            "screen",
            Array(vec![s(filename.clone() + "/samples.json")]),
        )]),
    );
    let escaped = root.join("escaped.json");
    write(&escaped, json::dumps(&data, json::DUMPS_COMPACT), 0o600);
    cases.push(example(
        "host",
        Array(vec![path_value(&escaped), Array(vec![update(normal)])]),
    ));
    filename.push_codepoint(0xd800);
    data.set("state_dir", s(filename));
    let refused = root.join("bad-path.json");
    write(&refused, json::dumps(&data, json::DUMPS_COMPACT), 0o600);
    cases.push(example(
        "host",
        Array(vec![path_value(&refused), Array(vec![])]),
    ));
    compare(&cases);
    assert_eq!(fs::read(root.join("state/jobs.jsonl")).unwrap(), b"");
    assert!(!root.join("dataset").exists());
}

#[test]
// eci_job_host.py: def _registry_targets(registry)
fn registry_errors_match_python() {
    let item = lane();
    let valid = registry(vec![item.clone()]);
    let machine = &array(at(&valid, "machines"))[0];
    let machines = |items| changed(&valid, "machines", Array(items));
    let replacement = changed(machine, "replaces", s("legacy-pc"));
    let alternate = changed(&item, "id", s("second"));
    let enabled = Value::object(vec![("enabled", Bool(true)), ("backend", s("llama.cpp"))]);
    let both = changed(
        &changed(&enabled, "modelKey", s("synthetic")),
        "modelPath",
        s("synthetic"),
    );
    let mut docs = vec![
        num(1),
        Array(vec![]),
        s("text"),
        Value::object(vec![]),
        changed(&valid, "schemaVersion", Bool(true)),
        changed(&valid, "other", Array(vec![s("quoted'"), Null])),
        machines(vec![]),
        machines(vec![machine.clone(); 33]),
        machines(vec![Null]),
        machines(vec![without(machine, "id")]),
        machines(vec![changed(machine, "id", s("BAD"))]),
        machines(vec![changed(machine, "label", s("☃"))]),
        machines(vec![changed(machine, "replaces", Bool(true))]),
        machines(vec![machine.clone(), machine.clone()]),
        machines(vec![
            replacement.clone(),
            changed(&replacement, "id", s("other")),
        ]),
        machines(vec![changed(machine, "speculative", num(1))]),
        registry(vec![]),
        registry(vec![item.clone(); 9]),
        registry(vec![Null]),
        registry(vec![without(&item, "id")]),
        registry(vec![item.clone(), item.clone()]),
        registry(vec![item.clone(), alternate]),
    ];
    let malformed = [
        ("id", Null),
        ("id", s("BAD")),
        ("label", s("bad!")),
        ("localPort", num(1023)),
        ("localPort", Bool(true)),
        ("localPort", num(65536)),
        ("timeoutSeconds", Null),
        ("timeoutSeconds", Value::Float(6.01)),
        ("contextTokens", Value::integer(-1)),
        ("thinking", s("yes")),
        ("other", Value::object(vec![("x", s("y"))])),
    ];
    docs.extend(
        malformed
            .into_iter()
            .map(|(field, value)| registry(vec![changed(&item, field, value)])),
    );
    let specs = [
        ("enabled", num(1)),
        ("type", s("invalid")),
        ("modelKey", s("")),
        ("modelPath", num(7)),
        ("gpuLayersDraft", Bool(true)),
        ("threadsDraft", num(0)),
        ("nMin", num(33)),
        ("nMax", num(0)),
        ("deviceDraft", s("")),
        ("fallback", s("error")),
        ("backend", Array(vec![])),
        ("backend", s("invalid")),
        ("unexpected", Null),
        ("enabled", Bool(true)),
    ];
    let bad_specs = specs
        .into_iter()
        .map(|(field, v)| Value::object(vec![(field, v)]))
        .chain([
            enabled,
            both,
            Value::object(vec![("nMin", num(8)), ("nMax", num(4))]),
        ]);
    docs.extend(bad_specs.map(|spec| registry(vec![changed(&item, "speculative", spec)])));
    assert_eq!(docs.len(), 50);
    let (mut rng, count) = corpus();
    for _ in 0..count {
        let key = *rng.choice(&[
            "id",
            "label",
            "thinking",
            "timeoutSeconds",
            "contextTokens",
            "localPort",
            "speculative",
        ]);
        docs.push(registry(vec![changed(&item, key, s(soup(&mut rng, 6)))]));
    }
    for code in [0xd800, 0xdcff]
        .into_iter()
        .chain((0..count).map(|_| 0xd800 + rng.below(2048) as u32))
    {
        let mut key = json::PyStr::from("extra'");
        key.push_codepoint(code);
        let mut entry = item.clone();
        entry.set(&key, Null);
        docs.push(registry(vec![entry]));
        let spec = Value::Object(vec![(key, Null)]);
        docs.push(registry(vec![changed(&item, "speculative", spec)]));
    }
    compare(
        &docs
            .into_iter()
            .map(|doc| example("registry", doc))
            .collect::<Vec<_>>(),
    );
}

#[test]
// eci_jobs.py: def _open(self)
fn recovery_copy_depth() {
    let temp = Temp::new();
    let root = &temp.0;
    let config = root.join("config.json");
    write(
        &config,
        json::dumps(&fixture(root), json::DUMPS_COMPACT),
        0o600,
    );
    fs::create_dir(root.join("state")).unwrap();
    let journal = root.join("state/jobs.jsonl");
    let cases = [490, 550].map(|depth| Array(vec![path_value(&config), num(depth)]));
    let answers = oracle(&format!("{SCRIPT}\ncheck = recovery"), &cases);
    let _no_inherited_flock = CHILD_PROCESSES.write().unwrap();
    for answer in answers {
        let [raw, unavailable, unchanged] = array(&answer) else {
            unreachable!()
        };
        fs::write(&journal, text(raw)).unwrap();
        let host = host::open_host(&config, None).unwrap();
        assert_eq!(&Bool(host.engine().is_none()), unavailable);
        host.close();
        assert_eq!(
            &Bool(fs::read(&journal).unwrap() == text(raw).as_bytes()),
            unchanged
        );
    }
}

#[test]
// remote_machines.py: def load_config(path=None, environ=None)
fn missing_registry_warning() {
    if let Some(path) = std::env::var_os("ECI_REGISTRY_TEST_CONFIG") {
        let host = host::open_host(Path::new(&path), None).unwrap();
        for _ in 0..2 {
            assert_eq!(host.routes(&s(PREVIEW_PATH), &s(QUERY)).unwrap().0, 200);
        }
        host.close();
        return;
    }
    let temp = Temp::new();
    let path = temp.0.join("config");
    write(
        &path,
        json::dumps(&fixture(&temp.0), json::DUMPS_COMPACT),
        0o600,
    );
    let expected = oracle(&format!("{SCRIPT}\ncheck = warnings"), &[path_value(&path)]);
    let _child = CHILD_PROCESSES.read().unwrap();
    let actual = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "missing_registry_warning", "--nocapture"])
        .env_clear()
        .env("HOME", &temp.0)
        .env("ECI_REGISTRY_TEST_CONFIG", &path)
        .env(
            "AGIW_REMOTE_MACHINES_CONFIG",
            path.with_extension("missing"),
        )
        .output()
        .unwrap();
    assert!(actual.status.success(), "{actual:?}");
    assert_eq!(actual.stderr, text(&expected[0]).as_bytes());
}
