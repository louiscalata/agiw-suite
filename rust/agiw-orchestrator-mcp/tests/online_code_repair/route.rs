use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const ORACLE: &str = concat!(
    include_str!("../unreaped_session.pyfragment"),
    include_str!("../online_code_repair_bridge.pyfragment"),
    include_str!("../online_code_repair_route.pyfragment"),
);
const JOB: &str = "mac-0123456789ab";

// online_code_repair.py: def _new_readiness_receipt(path, started_at)
fn receipt(stamp: Value) -> Value {
    Value::object(vec![
        ("schemaVersion", i(1)),
        ("status", s("PREFLIGHT_COMPLETED")),
        ("observedAtUnix", stamp),
        ("source", s("online-code-mode")),
        ("client", Value::Null),
        ("chatId", Value::Null),
    ])
}

// online_code_repair.py: def _new_readiness_receipt(path, started_at)
fn write_receipt(path: &Path, value: &Value, mode: u32) {
    fs::write(path, json::dumps(value, json::DUMPS_COMPACT)).expect("write receipt");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("receipt permissions");
}

// online_code_repair.py: def _preflight_identity(active)
fn preflight(run: &str, digest: &str, mutate: usize) -> Value {
    let mut stages = Value::Object(Vec::new());
    for name in [
        "preflight",
        "prepare",
        "intake",
        "backend",
        "macReturn",
        "finalValidation",
    ] {
        stages.set(name, Value::object(vec![("status", s("NOT_RUN"))]));
    }
    if mutate == 1 {
        stages.set("backend", parse(r#"{"status":"NOT_RUN","extra":null}"#));
    }
    let mut evidence = Value::object(vec![
        ("kind", s("codemode.router.v1")),
        ("status", s("NOT_RUN")),
        ("code", s("NISI_RECOVERY_REQUIRED")),
        ("runId", s(run)),
        ("requestSha256", s(digest)),
        ("recoveryRequired", Value::Bool(true)),
        ("candidate", Value::Null),
        ("selectedHost", Value::Null),
        ("stages", stages),
    ]);
    match mutate {
        2 => evidence.set("requestSha256", s("other")),
        3 => evidence.set("recoveryRequired", i(1)),
        4 => evidence.set("selectedHost", s("mac")),
        5 => evidence.set("candidate", i(0)),
        _ => (),
    }
    let mut active = Value::object(vec![
        ("runId", s(run)),
        ("inputSha256", s(digest)),
        ("stage", s("incomplete")),
        ("sequence", i(2)),
    ]);
    let mut checkpoint = active.clone();
    checkpoint.set("evidence", evidence);
    if mutate == 6 {
        checkpoint.set("sequence", Value::Float(2.0));
    }
    active.set("checkpoint", checkpoint);
    active.set(
        "schemaVersion",
        if mutate == 7 { Value::Bool(true) } else { i(1) },
    );
    active
}

#[test]
// online_code_repair.py: def _route_status_refusal(code, value)
fn route_refusals_identities_and_receipts() {
    let temp = Temp::new();
    let path = temp.0.join("readiness.json");
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    let (mut rng, cases) = fuzz();
    let refusals = [
        "ROUTER_OWNER_BUSY",
        "ROUTER_MULTIPLE_UNRESOLVED_RUNS",
        "ROUTER_OWNER_LOCK_MISSING",
        "ROUTER_OWNER_LOCK_REPLACED",
        "ROUTER_POLICY_BUSY",
        "ROUTER_BEGIN_UNCERTAIN",
        "ROUTER_INSTALL_IN_PROGRESS",
        "ROUTER_INSTALL_CHANGED",
        "ROUTER_INSTALL_FENCE_MISSING",
        "ROUTER_INSTALL_",
        "ROUTER_INSTALL_bad",
        "ROUTER_INSTALL_A0",
        "ROUTER_INSTALL_A\n",
        "UNKNOWN",
    ];
    for index in 0..refusals.len() + cases {
        let fixed = index < refusals.len();
        let name = if let Some(&name) = refusals.get(index) {
            name.to_owned()
        } else {
            let suffix = (0..rng.below(45))
                .map(|_| *rng.choice(&['A', 'B', '_', 'C', 'X', 'Y', 'Z']))
                .collect::<String>();
            format!("ROUTER_INSTALL_{suffix}")
        };
        let code = if fixed {
            3
        } else {
            *rng.choice(&[3, 3, 3, 0, 2])
        };
        let refusal = Value::object(vec![("code", s(&name))]);
        let run = if fixed {
            "r-1".to_owned()
        } else {
            rng.choice(&[".", "R", "a_", "2:", "a.b", "α"])
                .repeat(1 + rng.below(43))
        };
        let digest = if fixed {
            "f".repeat(64)
        } else {
            rng.choice(&["a", "f", "0", "0", "F"])
                .repeat(*rng.choice(&[63, 64, 64, 64, 65]))
        };
        let mutate = if fixed { index % 8 } else { rng.below(12) };
        let active = preflight(&run, &digest, mutate);
        let stamp = if fixed {
            index as i128 + 99
        } else {
            rng.below(204) as i128
        };
        let mut file = receipt(i(stamp));
        let shape = if fixed { index } else { rng.below(12) };
        let mode = match shape {
            2 => 0o644,
            3 => {
                file.set("schemaVersion", Value::Bool(true));
                0o600
            }
            4 => {
                file.set("client", s("x"));
                0o600
            }
            5 => {
                file.set("extra", Value::Null);
                0o600
            }
            6 => {
                file.set("observedAtUnix", Value::Float(1e20));
                0o600
            }
            7 => {
                file.set("source", s(&"x".repeat(4096)));
                0o600
            }
            _ => 0o600,
        };
        let original = temp.0.join("original");
        if matches!(shape, 8 | 9) {
            write_receipt(&original, &file, mode);
            if shape == 8 {
                symlink(&original, &path).expect("linked receipt");
            } else {
                fs::hard_link(&original, &path).expect("second link");
            }
        } else {
            write_receipt(&path, &file, mode);
        }
        let refused = r::route_status_refusal(code, &refusal)
            .map_or(Value::Null, |(kind, message)| {
                arr(vec![s(kind), s(&message)])
            });
        let identity = r::preflight_identity(&active)
            .map_or(Value::Null, |(id, hash)| arr(vec![s(id), s(hash)]));
        let valid = r::new_readiness_receipt(&path, 100.0);
        oracle.check(
            Value::object(vec![
                ("op", s("helpers")),
                ("exit", i(code.into())),
                ("refusal", refusal),
                ("active", active),
            ]),
            Ok(arr(vec![refused, identity, Value::Bool(valid)])),
        );
        fs::remove_file(&path).expect("clear fixture");
    }
    oracle.finish();
}

#[derive(Clone, Default)]
struct Calls(Arc<Mutex<Vec<Value>>>);

impl Calls {
    // online_code_repair.py: def _check_and_repair_held(self, started_at, *, fix)
    fn add(&self, call: Value) {
        self.0.lock().expect("calls").push(call);
    }
}

struct Share {
    mode: String,
    calls: Calls,
    dispatch: Option<Value>,
    control: r::ShareControl,
}

struct FailedUnlock(Box<dyn r::Guard>, Calls);

impl r::Guard for FailedUnlock {
    // online_code_repair.py: def _hold_lock(path)
    fn release(self: Box<Self>) -> r::Result<()> {
        const EIO: i32 = 5;
        self.0.release()?;
        self.1.add(s("unlock"));
        Err(std::io::Error::from_raw_os_error(EIO).into())
    }
}

impl r::Share for Share {
    // online_code_repair.py: def mounted(self)
    fn mounted(&self) -> Option<bool> {
        self.calls.add(s("mounted"));
        match self.mode.as_str() {
            "unknown" => None,
            "unmounted" => Some(false),
            _ => Some(true),
        }
    }

    // online_code_repair.py: def stuck_readers(self)
    fn stuck_readers(&self) -> Option<usize> {
        self.calls.add(s("stuck"));
        Some(0)
    }

    // online_code_repair.py: def dispatch_status(self)
    fn dispatch_status(&self) -> r::Result<String> {
        self.calls.add(s("dispatch"));
        if let Some(reply) = &self.dispatch {
            return r::dispatch_reason(reply);
        }
        Ok(if self.mode == "timeout" {
            "timeout"
        } else {
            "ok"
        }
        .into())
    }

    // online_code_repair.py: def settle(self, seconds)
    fn settle(&self, seconds: f64) -> r::Result<()> {
        self.calls
            .add(arr(vec![s("settle"), Value::Float(seconds)]));
        Ok(())
    }

    // online_code_repair.py: def open_jobs(self)
    fn open_jobs(&self) -> r::Result<Option<usize>> {
        self.calls.add(s("jobs"));
        if self.mode == "journal" {
            return self.control.open_jobs();
        }
        Ok(Some(usize::from(self.mode == "pending")))
    }

    // online_code_repair.py: def hold_router(self)
    fn hold_router(&self) -> (bool, Option<Box<dyn r::Guard>>) {
        self.calls.add(s("router"));
        if self.mode == "unlock" {
            let (held, guard) = self.control.hold_router();
            let failure = FailedUnlock(guard.expect("opened router"), self.calls.clone());
            return (held, Some(Box::new(failure)));
        }
        (self.mode != "busy", None)
    }
}

type Replies = Vec<(i32, Value)>;

// online_code_repair.py: def _check_and_repair_held(self, started_at, *, fix)
fn execute(root: &Path, oracle: &mut Oracle, request: &Value, replies: Replies) -> Value {
    let path = root.join("readiness.json");
    if path.exists() {
        fs::remove_file(&path).expect("clear fixture");
    }
    let mut request = request.clone();
    request.set(
        "replies",
        arr(replies
            .iter()
            .map(|(code, body)| arr(vec![i((*code).into()), body.clone()]))
            .collect()),
    );
    request.set("receipt", receipt(i(0)));
    let write = field(&request, "write") == &Value::Bool(true);
    let calls = Calls::default();
    let trace = calls.clone();
    let queue = Mutex::new(replies.into_iter());
    let target = path.clone();
    let mut options = r::Options::scripted(
        root,
        Arc::new(move |args, data, timeout| {
            trace.add(arr(vec![
                arr(args.iter().map(|a| s(a)).collect()),
                data.map_or(Value::Null, |b| s(std::str::from_utf8(b).expect("request"))),
                Value::Float(timeout),
            ]));
            let (code, body) = queue
                .lock()
                .expect("fixture replies")
                .next()
                .expect("unexpected extra owner call");
            if write && (args == r::READINESS || args == r::ENTRY_READINESS) {
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("clock")
                    .as_secs_f64();
                write_receipt(&target, &receipt(Value::Float(stamp)), 0o600);
            }
            Ok(r::CommandResult {
                returncode: code,
                stdout: json::dumps(&body, json::DUMPS_COMPACT).into_bytes(),
            })
        }),
    );
    options.l2_open = true;
    options.readiness_path = path;
    options.nisi_pending_path = root.join("pending.json");
    let sleeps = calls.clone();
    options.sleep = Some(Arc::new(move |delay| {
        sleeps.add(arr(vec![s("sleep"), Value::Float(delay)]))
    }));
    let probe = field(&request, "probe").clone();
    let probe_error = request.contains_key("probeError");
    let probes = calls.clone();
    options.inference_probe = Some(Arc::new(move || {
        probes.add(s("probe"));
        if probe_error {
            return Err(r::Error::new("RUNTIMEERROR", "probe failed"));
        }
        Ok(probe.clone())
    }));
    let bridge = field(&request, "bridge").clone();
    if let Some(Value::Float(now)) = request.get("bridgeNow").cloned() {
        let probe = options.bridge_probe;
        options.bridge_probe = Arc::new(move |_| probe(now));
    } else if bridge != Value::Null {
        let bridges = calls.clone();
        options.bridge_probe = Arc::new(move |_| {
            bridges.add(s("bridge"));
            Ok(bridge.clone())
        });
    }
    options.share = Some(Arc::new(Share {
        mode: text(field(&request, "share")).to_owned(),
        calls: calls.clone(),
        dispatch: request.get("dispatch").cloned(),
        control: r::ShareControl::new(root, "fixture", "10.9.8.7"),
    }));
    let repair = r::OnlineCodeRepair::new(options);
    let initial = match text(field(&request, "op")) {
        "entry" => repair.request_entry(),
        "fix" => repair.request_fix("route").expect("fix"),
        _ => repair.request(),
    };
    assert!(repair.join(5.0));
    let trace = calls.0.lock().expect("trace").clone();
    let state = repair.read();
    oracle.check(request, Ok(arr(vec![initial, state.clone(), arr(trace)])));
    state
}

// online_code_repair.py: def _check_and_repair_held(self, started_at, *, fix)
fn scenario(op: &str) -> Value {
    parse(&format!(
        r#"{{
        "op":"{op}", "write":true, "share":"healthy",
        "probe":{{"status":"success","jobId":"{JOB}","model":"model/1","answered":true,"elapsedSeconds":2.25}},
        "bridge":{{
            "schemaVersion":1, "kind":"agiw.nisi-v02.bridge-check.v1",
            "status":"RETURNED", "inventoryStatus":"LISTED", "activationHostBinding":"VERIFIED",
            "runtimeCount":1, "modelCount":2, "recoveryRequired":false,
            "modelInference":"NOT_RUN", "workflowAcceptance":"NOT_RUN", "releaseAcceptance":"NOT_ESTABLISHED"
        }}
    }}"#
    ))
}

// online_code_repair.py: def _check_and_repair_held(self, started_at, *, fix)
fn healthy() -> Replies {
    let idle = parse(r#"{"schemaVersion":1,"active":null}"#);
    let win = parse(
        r#"{"kind":"codemode.windows.status.v1","pending":null,"readyForWork":true,"inventory":{"ok":true}}"#,
    );
    let nisi = parse(r#"{"kind":"codemode.integrations.v1","nisi":{"recoveryRequired":false}}"#);
    vec![
        (0, idle.clone()),
        (0, win.clone()),
        (0, nisi.clone()),
        (0, Value::Null),
        (0, nisi),
        (0, win),
        (0, idle),
    ]
}

#[test]
// online_code_repair.py: def _nisi_v02_bridge(self)
fn unverified_bridge_steps() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    for op in ["check", "fix"] {
        let mut input = scenario(op);
        input.set("bridge", Value::Null);
        execute(&temp.0, &mut oracle, &input, healthy());
    }
    oracle.finish();
}

#[test]
// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
fn default_bridge_envelope() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    let options = scripted(&temp.0);
    let (mut rng, n) = fuzz();
    let fixed = [0.0, 1000.125, -0.125, 1.9999999, f64::NAN, f64::INFINITY];
    for now in fixed
        .into_iter()
        .chain((0..n).map(|_| rng.below(4_000_000_000) as f64 / 3.0))
    {
        oracle.check(bridge_request(now), (options.bridge_probe)(now));
    }
    oracle.finish();
}

// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
fn bridge_request(now: f64) -> Value {
    Value::object(vec![
        ("op", s("default-bridge")),
        ("now", s(&now.to_string())),
    ])
}

#[test]
// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
fn bridge_timestamp_overflow() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    let options = scripted(&temp.0);
    for stamp in [1e30, -1e30, 253_402_300_800.0, 0.0] {
        oracle.check(bridge_request(stamp), (options.bridge_probe)(stamp));
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def __init__(self, runner, **options)
fn production_bridge_default() {
    if std::env::var_os("AGIW_REPAIR_PRODUCTION_CHILD").is_none() {
        let temp = Temp::new();
        let mut child = ChildGuard(
            Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact", std::thread::current().name().expect("test name")])
                .env_clear()
                .env("PATH", std::env::var_os("PATH").expect("PATH"))
                .env("HOME", &temp.0)
                .env("TMPDIR", &temp.0)
                .env("AGIW_REPAIR_PRODUCTION_CHILD", &temp.0)
                .stdout(Stdio::null())
                .spawn()
                .expect("isolated production defaults"),
        );
        assert_eq!(child.0.wait().expect("production test").code(), Some(0));
        return;
    }
    let root = std::env::temp_dir();
    assert_eq!(
        std::env::var_os("AGIW_REPAIR_PRODUCTION_CHILD").as_deref(),
        Some(root.as_os_str())
    );
    assert_eq!(std::env::home_dir().as_deref(), Some(root.as_path()));
    let mut oracle = Oracle::new(ORACLE, &root);
    let mut request = bridge_request(1000.125);
    request.set("production", Value::Bool(true));
    oracle.check(
        request,
        (r::Options::production(checkout::root()).bridge_probe)(1000.125),
    );
    install(&mut oracle, true, "ok");
    let mut request = bridge_request(BRIDGE_NOW);
    request.set("production", Value::Bool(true));
    oracle.check(
        request,
        (r::Options::production(checkout::root()).bridge_probe)(BRIDGE_NOW),
    );
    oracle.finish();
}

#[test]
// nisi_v02.py: def collect_nisi_v02(now, *, home=None)
fn activation_pins_and_drift() {
    for generation in [false, true] {
        let temp = Temp::new();
        let mut oracle = Oracle::new(ORACLE, &temp.0);
        let options = scripted(&temp.0);
        install(&mut oracle, generation, "ok");
        let now = BRIDGE_NOW;
        for stamp in [1000.125, now] {
            oracle.check(bridge_request(stamp), (options.bridge_probe)(stamp));
        }
        let base = temp.0.join(".local/share/nisi-runtime");
        let receipt = fs::read_dir(&base)
            .unwrap()
            .map(|row| row.unwrap().path().join("receipt.json"))
            .find(|file| file.is_file())
            .unwrap();
        let original = fs::read_to_string(&receipt).unwrap();
        let mut data = parse(&original);
        data.set(
            "verifiedAt",
            parse(r#""2026-09-25\ud80012:00:00.00000000000000+00:00""#),
        );
        write_receipt(&receipt, &data, 0o600);
        oracle.check(bridge_request(now), (options.bridge_probe)(now));
        fs::write(receipt, original).unwrap();
        let scripts = temp.0.join(".codex/skills/local-llm-orchestrator/scripts");
        for name in ["nisi_validate.mjs", "nisi_bridge.mjs"] {
            fs::write(scripts.join(name), b"drift").expect("changed host file");
            oracle.check(bridge_request(now), (options.bridge_probe)(now));
        }
        let extra = base.join("rollback-00000000-new");
        fs::create_dir(&extra).expect("additional rollback");
        let invalid = extra.join("receipt.json");
        fs::write(&invalid, b"{}").expect("invalid receipt");
        fs::File::open(&invalid)
            .expect("receipt")
            .set_modified(UNIX_EPOCH + Duration::from_secs(2_000_000_000))
            .expect("latest receipt");
        oracle.check(bridge_request(now), (options.bridge_probe)(now));
        fs::remove_file(&invalid).expect("no receipt");
        oracle.check(bridge_request(now), (options.bridge_probe)(now));
        let runtime = fs::read_dir(&base)
            .expect("runtime entries")
            .map(|e| e.expect("entry").path())
            .find(|path| path.join("INSTALL-MANIFEST.json").is_file())
            .expect("runtime fixture");
        fs::write(runtime.join("workflow/contracts.mjs"), b"drift").expect("changed runtime");
        oracle.check(bridge_request(now), (options.bridge_probe)(now));
        oracle.finish();
    }
}

#[test]
// online_code_repair.py: def _check_entry(self, started_at)
fn entry_outcomes() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    for (code, status, evidence, write) in [
        (0, "ready", "fresh-launcher-receipt", true),
        (0, "ready", "fresh-launcher-receipt", false),
        (3, "ready", "fresh-launcher-receipt", false),
        (3, "degraded", "launcher-preflight-exit", false),
        (3, "unavailable", "launcher-timeout", false),
        (3, "unavailable", "other", false),
        (0, "invalid", "bad", false),
    ] {
        let mut input = scenario("entry");
        input.set("write", Value::Bool(write));
        let value = Value::object(vec![
            (
                "schemaVersion",
                if status == "invalid" {
                    Value::Bool(true)
                } else {
                    i(1)
                },
            ),
            ("operation", s("readiness")),
            ("status", s(status)),
            ("evidence", s(evidence)),
        ]);
        execute(&temp.0, &mut oracle, &input, vec![(code, value)]);
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _recover_share(self)
fn unhashable_dispatch_reason() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    let mut input = scenario("fix");
    input.set("dispatch", parse(r#"{"ok":false,"reason":[]}"#));
    let state = execute(&temp.0, &mut oracle, &input, healthy());
    assert_eq!(field(&state, "status"), &s("error"));
    oracle.finish();
}

#[test]
// online_code_repair.py: def _prove_windows_inference(self)
fn unhashable_journal_event() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    let path = temp.0.join(".local/state/chami-dispatch/jobs.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        b"{\"v\":1,\"id\":\"mac-abcdefghijkl\",\"unix\":1,\"event\":[]}\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut input = scenario("fix");
    input.set("share", s("journal"));
    let state = execute(&temp.0, &mut oracle, &input, healthy());
    assert_eq!(field(&state, "status"), &s("error"));
    oracle.finish();
}

#[test]
// online_code_repair.py: def _prove_windows_inference(self)
fn router_unlock_error_overrides_probe_and_busy() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    let path = temp.0.join(".local/state/codemode-router/owner.lock");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"").unwrap();
    for case in ["success", "probe-error", "busy"] {
        let mut input = scenario("fix");
        input.set("share", s("unlock"));
        if case == "probe-error" {
            input.set("probeError", Value::Bool(true));
        } else if case == "busy" {
            fs::hard_link(&path, path.with_extension("linked")).unwrap();
        }
        let state = execute(&temp.0, &mut oracle, &input, healthy());
        assert_eq!(field(&state, "status"), &s("error"));
        assert_eq!(
            field(&state, "message"),
            &s("A bounded launcher check failed; no further action was attempted.")
        );
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _prove_windows_inference(self)
fn guarded_route_probes() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    for mode in [
        "healthy",
        "timeout",
        "unknown",
        "unmounted",
        "pending",
        "busy",
    ] {
        let mut input = scenario("fix");
        input.set("share", s(mode));
        execute(&temp.0, &mut oracle, &input, healthy());
    }
    for probe in [
        r#"{"status":"not-run","code":"ROUTER_INSTALL_FENCE_MISSING"}"#,
        r#"{"status":"not-run","code":"ROUTER_INSTALL_CHANGED"}"#,
        r#"{"status":"not-run","code":"WORKER_NOT_READY"}"#,
        r#"{"status":"not-run","code":"WORKER_NOT_READY","model":null}"#,
        r#"{"status":"timeout"}"#,
        r#"{"status":"error","jobId":"mac-0123456789ab","model":"abc"}"#,
        r#"{"status":"success","jobId":"mac-0123456789ab","model":"a","elapsedSeconds":0.5,"answered":false}"#,
        r#"{"status":"success","jobId":"mac-0123456789ab","model":"!","elapsedSeconds":0.5,"answered":true}"#,
        r#"{"status":"success","jobId":"short","model":"a","elapsedSeconds":0.5,"answered":true}"#,
    ] {
        let mut input = scenario("fix");
        input.set("probe", parse(probe));
        execute(&temp.0, &mut oracle, &input, healthy());
    }
    for (key, value) in [
        ("activationHostBinding", s("DRIFT")),
        ("activationHostBinding", s("UNKNOWN")),
        ("modelCount", i(0)),
        ("runtimeCount", i(9)),
        ("recoveryRequired", Value::Bool(true)),
        ("inventoryStatus", s("PARTIAL")),
        ("kind", s("unknown")),
        ("driftedHostFiles", arr(vec![s("other")])),
    ] {
        let mut input = scenario("fix");
        let mut bridge = field(&input, "bridge").clone();
        bridge.set(
            "driftedHostFiles",
            arr(vec![s("nisi_local.ts"), s("nisi_bridge.mjs")]),
        );
        bridge.set(key, value);
        input.set("bridge", bridge);
        execute(&temp.0, &mut oracle, &input, healthy());
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _check_and_repair_held(self, started_at, *, fix)
fn reconciliation_and_grace() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    let input = scenario("check");
    execute(&temp.0, &mut oracle, &input, healthy());
    for response in [
        (3, parse(r#"{"code":"ROUTER_OWNER_BUSY"}"#)),
        (0, parse(r#"{"schemaVersion":1,"active":{}}"#)),
        (0, parse(r#"{"schemaVersion":true,"active":null}"#)),
    ] {
        execute(&temp.0, &mut oracle, &input, vec![response]);
    }
    for settled in [true, false] {
        let digest = "f".repeat(64);
        let mut replies = healthy();
        let active = Value::object(vec![
            ("schemaVersion", i(1)),
            ("active", preflight("r", &digest, 0)),
        ]);
        let confirmation = Value::object(vec![
            ("kind", s("codemode.router.v1")),
            ("status", s("NOT_RUN")),
            ("code", s("NISI_RECOVERY_REQUIRED")),
            ("runId", s("r")),
            ("requestSha256", s(&digest)),
            ("recoveryRequired", Value::Bool(!settled)),
            (
                "reconciliation",
                parse(r#"{"kind":"codemode.router.preflight-reconcile.v1"}"#),
            ),
        ]);
        let prefix = vec![
            (0, active),
            replies[2].clone(),
            replies[1].clone(),
            (3, confirmation),
        ];
        replies.splice(..0, prefix);
        execute(&temp.0, &mut oracle, &input, replies);
    }
    for (code, status) in [
        (0, "success"),
        (0, "error"),
        (3, "pending"),
        (3, "changed"),
        (0, "other"),
    ] {
        let mut replies = healthy();
        let mut pending = replies[1].1.clone();
        pending.set("pending", Value::object(vec![("id", s(JOB))]));
        let mut response = Value::object(vec![
            ("schema_version", i(1)),
            ("id", s(JOB)),
            ("status", s(status)),
        ]);
        if status == "changed" {
            response.set("code", s("EXPECTED_JOB_ID_MISMATCH"));
        }
        replies.splice(1..1, [(3, pending), (code, response)]);
        execute(&temp.0, &mut oracle, &input, replies);
    }
    for recovers in [true, false] {
        let mut replies = healthy();
        let mut unavailable = replies[5].1.clone();
        unavailable.set(
            "inventory",
            parse(r#"{"ok":false,"reason":"worker is not running"}"#),
        );
        replies[5] = (3, unavailable.clone());
        replies.push((3, unavailable.clone()));
        if recovers {
            replies.extend([replies[1].clone(), replies[2].clone(), replies[0].clone()]);
        } else {
            replies.push((3, unavailable));
        }
        execute(&temp.0, &mut oracle, &input, replies);
    }
    oracle.finish();
}

const BRIDGE_NOW: f64 = 1_800_000_000.0;

// test_nisi_v02.py: def fixture(home)
fn install(oracle: &mut Oracle, generation: bool, mode: &str) {
    oracle.check(
        Value::object(vec![
            ("op", s("activation")),
            ("generation", Value::Bool(generation)),
            ("mode", s(mode)),
        ]),
        Ok(Value::Null),
    );
}

#[test]
// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
fn pinned_bridge_default() {
    for generation in [false, true] {
        let temp = Temp::new();
        let mut oracle = Oracle::new(ORACLE, &temp.0);
        install(&mut oracle, generation, "ok");
        let probe = scripted(&temp.0).bridge_probe;
        let result = probe(BRIDGE_NOW).expect("probe");
        oracle.check(bridge_request(BRIDGE_NOW), Ok(result.clone()));
        if agiw_orchestrator_mcp::nisi_v02::node_binary(None).is_ok() {
            assert_eq!(field(&result, "status"), &s("RETURNED"));
            assert_eq!(field(&result, "inventoryStatus"), &s("LISTED"));
            assert_eq!(field(&result, "runtimeCount"), &i(1));
            assert_eq!(field(&result, "modelCount"), &i(1));
            assert_eq!(field(&result, "recoveryRequired"), &Value::Bool(false));
            assert_eq!(fs::read(temp.0.join("launches")).unwrap(), b"xx");
        } else {
            assert_eq!(field(&result, "status"), &s("UNAVAILABLE"));
        }
        oracle.finish();
    }
}

#[test]
// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
fn refused_bridge_never_starts() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    install(&mut oracle, false, "drift");
    let result = (scripted(&temp.0).bridge_probe)(BRIDGE_NOW);
    oracle.check(bridge_request(BRIDGE_NOW), result.clone());
    assert_eq!(field(&result.unwrap(), "status"), &s("REFUSED"));
    assert!(!temp.0.join("launches").exists());
    oracle.finish();
}

#[test]
// online_code_repair.py: def _work(self, operation_id, action)
fn bridge_worker_errors() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(ORACLE, &temp.0);
    install(&mut oracle, false, "unhashable");
    let result = (scripted(&temp.0).bridge_probe)(BRIDGE_NOW);
    oracle.check(bridge_request(BRIDGE_NOW), result.clone());
    assert_eq!(result.unwrap_err().code, "TYPEERROR");
    for op in ["check", "fix"] {
        let mut input = scenario(op);
        input.set("bridge", Value::Null);
        for overflow in [false, true] {
            if overflow {
                input.set("bridgeNow", Value::Float(1e30));
            }
            let state = execute(&temp.0, &mut oracle, &input, healthy());
            assert_eq!(field(&state, "status"), &s("error"));
        }
    }
    assert!(!temp.0.join("launches").exists());
    oracle.finish();
}

#[test]
// online_code_repair.py: def _check_and_repair_held(self, started_at, *, fix)
fn pinned_bridge_route() {
    for mode in ["ok", "recovery"] {
        let temp = Temp::new();
        let mut oracle = Oracle::new(ORACLE, &temp.0);
        install(&mut oracle, false, mode);
        for op in ["check", "fix"] {
            let mut input = scenario(op);
            input.set("bridge", Value::Null);
            let state = execute(&temp.0, &mut oracle, &input, healthy());
            let ready = mode == "ok" && agiw_orchestrator_mcp::nisi_v02::node_binary(None).is_ok();
            let status = if ready { "ready" } else { "needs-action" };
            assert_eq!(field(&state, "status"), &s(status));
            if ready {
                let Value::Array(steps) = field(&state, "steps") else {
                    panic!("expected steps");
                };
                let step = steps.last().expect("bridge step");
                assert_eq!(field(step, "name"), &s("nisi-v02-bridge"));
                assert_eq!(field(step, "result"), &s("inventory-verified"));
            }
        }
        oracle.finish();
    }
}
