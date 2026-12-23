pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, at, num, s, text};
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::nisi_v02::probe_nisi_v02_bridge;
use agiw_orchestrator_mcp::online_code_repair as repair;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use suite_oracle::{corpus, Oracle};

const ORACLE: &str = concat!(
    include_str!("unreaped_session.pyfragment"),
    include_str!("online_code_repair_inventory.pyfragment")
);

// online_code_repair.py: def _check_and_repair_held(self, started_at, *, fix)
fn options(home: &Path) -> repair::Options {
    let receipt = home.join("readiness.json");
    let target = receipt.clone();
    let mut opts = repair::Options::scripted(
        home,
        Arc::new(move |args, _, _| {
            let body = match args {
                ["--route", "status"] => r#"{"schemaVersion":1,"active":null}"#,
                ["--windows", "status"] => {
                    r#"{"kind":"codemode.windows.status.v1","pending":null,"readyForWork":true,"inventory":{"ok":true}}"#
                }
                ["--nisi", "status"] => {
                    r#"{"kind":"codemode.integrations.v1","nisi":{"recoveryRequired":false}}"#
                }
                [] => {
                    let stamp = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .expect("clock")
                        .as_secs_f64();
                    let mut file = OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(&target)?;
                    write!(
                        file,
                        r#"{{"schemaVersion":1,"status":"PREFLIGHT_COMPLETED","source":"online-code-mode","client":null,"chatId":null,"observedAtUnix":{stamp}}}"#
                    )?;
                    ""
                }
                _ => panic!("unexpected owner request"),
            };
            Ok(repair::CommandResult {
                returncode: 0,
                stdout: body.as_bytes().to_vec(),
            })
        }),
    );
    opts.l2_open = true;
    opts.readiness_path = receipt;
    opts
}

// online_code_repair.py: def _nisi_v02_bridge(self)
fn check(oracle: &mut Oracle, index: usize, mode: &str, counts: &[usize]) {
    let folder = format!("case-{index}");
    let home = oracle.home.join(&folder);
    let now = 1_800_000_000.125;
    let request = Value::object(vec![
        ("folder", s(folder)),
        ("mode", s(mode)),
        (
            "counts",
            Value::Array(counts.iter().copied().map(num).collect()),
        ),
        ("generation", Value::Bool(index.is_multiple_of(2))),
        ("now", Value::Float(now)),
    ]);
    let expected = oracle.ask(&request);
    let mut opts = options(&home);
    let probe_home = home.clone();
    let node = home.join("node");
    let evidence = Arc::new(OnceLock::new());
    let captured = evidence.clone();
    let clock = opts.clock.clone();
    let before = clock();
    opts.bridge_probe = Arc::new(move |wall| {
        assert!((before..=clock()).contains(&wall));
        let result = probe_nisi_v02_bridge(
            &Value::Float(now),
            &probe_home,
            Some(&node),
            &Value::Float(2.0),
        )
        .map_err(|error| repair::Error::new(error.code, error.message))?;
        captured.set(result.clone()).expect("single bridge check");
        Ok(result)
    });
    let repair = repair::OnlineCodeRepair::new(opts);
    let start = Instant::now();
    repair.request();
    assert!(repair.join(6.0));
    if mode == "hang" {
        assert!((2.0..6.0).contains(&start.elapsed().as_secs_f64()));
        fs::File::open(home.join("live"))
            .expect("stand-in started")
            .try_lock()
            .expect("stand-in released its lock before the probe returned");
    }
    let result = evidence.get().expect("bridge reached");
    let state = repair.read();
    let step = array(at(&state, "steps")).last().expect("bridge step");
    let marker = home.join("invocations");
    let ran = marker.exists();
    assert_eq!(
        ran,
        !matches!(
            mode,
            "missing" | "bridge-drift" | "runtime-drift" | "wrong-node"
        )
    );
    if ran {
        let bridge = home.join(".codex/skills/local-llm-orchestrator/scripts/nisi_bridge.mjs");
        assert_eq!(
            fs::read_to_string(marker).unwrap(),
            format!("2\n{}\nstatus\n", bridge.display())
        );
    }
    assert_eq!(
        Value::Array(vec![result.clone(), step.clone(), Value::Bool(ran)]),
        expected,
        "{request:?}"
    );
    if matches!(mode, "listed" | "limit") {
        assert_eq!(at(result, "runtimeCount"), &num(counts.len()));
        assert_eq!(at(result, "modelCount"), &num(counts.iter().sum()));
        let ready = counts.iter().any(|&n| n > 0);
        assert_eq!(
            text(at(&state, "status")),
            if ready { "ready" } else { "needs-action" }
        );
    } else {
        assert_eq!(text(at(&state, "status")), "needs-action");
    }
}

#[test]
// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
fn repair_bridge_inventory() {
    let mut oracle = Oracle::new(ORACLE);
    let modes = [
        "listed",
        "listed",
        "missing",
        "runtime-drift",
        "bridge-drift",
        "wrong-node",
        "hang",
        "limit",
        "oversized",
        "bad-json",
        "nonzero",
        "recovery",
    ];
    for (index, mode) in modes.iter().enumerate() {
        check(&mut oracle, index, mode, &[2, 1]);
    }
    let (mut rng, cases) = corpus(8);
    for index in 0..cases {
        let counts: Vec<_> = (0..=rng.below(8)).map(|_| rng.below(8)).collect();
        check(&mut oracle, modes.len() + index, "listed", &counts);
    }
}
