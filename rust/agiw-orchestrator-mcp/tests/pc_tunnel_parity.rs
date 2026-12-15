mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::pc_tunnel::{
    apply, blank, config_file, describe, forwards, identity, load_config, port, runnable,
    ssh_command, supervise, targets, Config, Forward, StopSignal,
};
use fuzz_support::{soup, XorShift64Star};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import pc_tunnel as p
for line in sys.stdin:
 c=json.loads(line); k=c['kind']; v=c.get('value')
 try:
  if k=='port': a=p._port(v)
  elif k=='identity': a=p._identity(v)
  elif k=='forwards': a=p._forwards(v)
  elif k=='load_empty': a=p.load_config(path='', environ=c['env'])
  elif k=='config_file': a=p._config_file(c['path'], c['env'], c['use_home'])
  elif k=='blank':
   x=p._blank(); a={'user':x['user'],'host':x['host'],'identityFile':x['identityFile'],'forwards':x['forwards']}
  elif k=='apply':
   x=p._blank(); p._apply(x,c['parsed']); a={'user':x['user'],'host':x['host'],'identityFile':x['identityFile'],'forwards':x['forwards']}
  elif k in ('runnable','ssh','describe','targets','supervise'):
   cfg=c['config']; cfg['forwards']=p._forwards(cfg['forwards']) if cfg['forwards'] else []
   if k=='runnable': a=p.runnable(cfg)
   elif k=='ssh': a=p.ssh_command(cfg)
   elif k=='describe': a=p.describe(cfg, lambda port: port in c['opened'])
   elif k=='targets': a=p.targets(cfg, lambda port: port in c['opened'])
   else:
    stop=__import__('threading').Event(); stop.set(); a=p.supervise(cfg, stop)
  r={'ok':a}
 except Exception as e: r={'error':type(e).__name__.upper()}
 print(json.dumps(r,sort_keys=True,separators=(',',':')))
"#;

// pc_tunnel.py: def _port(value)
fn compare(cases: &[Value]) -> Vec<Value> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", ORACLE])
        .arg(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    let input = cases
        .iter()
        .map(|case| format!("{}\n", json::dumps(case, json::DUMPS_COMPACT)))
        .collect::<String>();
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("oracle input");
    let output = child.wait_with_output().expect("oracle output");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("oracle UTF-8")
        .lines()
        .map(|line| match json::loads(line, json::LOADS) {
            Parsed::Value(v) => v,
            other => panic!("{other:?}"),
        })
        .collect()
}

// pc_tunnel.py: def _port(value)
#[test]
fn python_matches_config_validation() {
    python_version::require_python();
    let mut rng = XorShift64Star::new(
        std::env::var("AGIW_FUZZ_SEED")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0x5043_5455_4e4e_454c),
    );
    let count = std::env::var("AGIW_FUZZ_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(512usize);
    let mut cases = Vec::new();
    let mut values = vec![
        Value::Null,
        Value::Bool(true),
        Value::integer(-1),
        Value::integer(0),
        Value::integer(1),
        Value::integer(65535),
        Value::integer(65536),
        Value::string("22"),
        Value::Float(22.0),
        Value::string(""),
        Value::string(&format!("/{}", "a".repeat(399))),
        Value::string(&format!("/{}", "a".repeat(400))),
        Value::string(&format!("/{}", "é".repeat(399))),
        Value::string(&format!("/{}", "é".repeat(400))),
        Value::string("/has\nline"),
        Value::string("/has\0nul"),
    ];
    for _ in 0..count {
        values.push(if rng.below(2) == 0 {
            Value::integer(rng.next_u64() as i64 as i128)
        } else {
            Value::string(&soup(&mut rng, 5))
        });
    }
    for value in values {
        cases.push(Value::object(vec![
            ("kind", Value::string("port")),
            ("value", value.clone()),
        ]));
        cases.push(Value::object(vec![
            ("kind", Value::string("identity")),
            ("value", value),
        ]));
    }
    for idx in 0..count {
        let value = if idx % 3 == 0 {
            Value::Array(vec![Value::object(vec![
                ("name", Value::string(&soup(&mut rng, 3))),
                ("localPort", Value::integer(rng.below(65537) as i128)),
                ("remotePort", Value::integer(rng.below(65537) as i128)),
            ])])
        } else {
            Value::Array(vec![])
        };
        cases.push(Value::object(vec![
            ("kind", Value::string("forwards")),
            ("value", value),
        ]));
    }
    let forward = |id: Option<Value>| {
        let mut row = vec![
            ("name", Value::string("worker")),
            ("localPort", Value::integer(1234)),
            ("remotePort", Value::integer(5678)),
        ];
        if let Some(id) = id {
            row.push(("id", id));
        }
        Value::Array(vec![Value::object(row)])
    };
    for value in [
        forward(None),
        forward(Some(Value::Null)),
        forward(Some(Value::string(""))),
        forward(Some(Value::string("lane:worker"))),
        forward(Some(Value::string(":::"))),
        forward(Some(Value::integer(4))),
        Value::Array(vec![Value::Null]),
        Value::Array(vec![Value::object(vec![
            ("name", Value::string("w")),
            ("localPort", Value::Bool(true)),
            ("remotePort", Value::integer(3)),
        ])]),
        Value::Array(
            (0..9)
                .map(|_| {
                    Value::object(vec![
                        ("name", Value::string("w")),
                        ("localPort", Value::integer(1)),
                        ("remotePort", Value::integer(2)),
                    ])
                })
                .collect(),
        ),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("forwards")),
            ("value", value),
        ]));
    }
    let expected = compare(&cases);
    assert_eq!(cases.len(), expected.len());
    for (case, py) in cases.iter().zip(expected) {
        let val = case.get("value").expect("value");
        let answer = match case
            .get("kind")
            .and_then(|v| {
                if let Value::String(s) = v {
                    Some(s.as_str())
                } else {
                    None
                }
            })
            .expect("kind")
        {
            "port" => Value::Bool(port(val)),
            "identity" => match identity(val) {
                Ok(Some(s)) => Value::object(vec![("ok", Value::string(&s))]),
                Ok(None) => Value::object(vec![("ok", Value::Null)]),
                Err(_) => Value::object(vec![("error", Value::string("VALUEERROR"))]),
            },
            _ => match forwards(val) {
                Ok(rows) => Value::object(vec![(
                    "ok",
                    Value::Array(
                        rows.iter()
                            .map(|f| {
                                Value::object(vec![
                                    ("name", Value::string(&f.name)),
                                    ("localPort", Value::integer(f.local_port.into())),
                                    ("remotePort", Value::integer(f.remote_port.into())),
                                    ("id", Value::string(&f.id)),
                                ])
                            })
                            .collect(),
                    ),
                )]),
                Err(_) => Value::object(vec![("error", Value::string("VALUEERROR"))]),
            },
        };
        let expected_normalized = py;
        let actual = if case.get("kind").and_then(|v| {
            if let Value::String(s) = v {
                Some(s.as_str())
            } else {
                None
            }
        }) == Some("port")
        {
            Value::object(vec![("ok", answer)])
        } else {
            answer
        };
        assert_eq!(
            json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
            json::dumps(&expected_normalized, json::DUMPS_COMPACT_SORTED),
            "{case:?}"
        );
    }
}

// pc_tunnel.py: def load_config(path=None, environ=None)
#[test]
fn python_matches_empty_path_and_environment_selection() {
    python_version::require_python();
    let env = Value::object(vec![
        ("AGIW_PC_SSH_USER", Value::string("alice")),
        ("AGIW_PC_SSH_CONFIG", Value::string("/tmp/ignored-config")),
    ]);
    let cases = vec![
        Value::object(vec![
            ("kind", Value::string("load_empty")),
            ("env", env.clone()),
        ]),
        Value::object(vec![
            ("kind", Value::string("config_file")),
            ("path", Value::Null),
            ("env", env),
            ("use_home", Value::Bool(false)),
        ]),
    ];
    let expected = compare(&cases);
    let rust = load_config(
        Some(""),
        Some(&[
            ("AGIW_PC_SSH_USER".into(), "alice".into()),
            ("AGIW_PC_SSH_CONFIG".into(), "/tmp/ignored-config".into()),
        ]),
    );
    assert_eq!(rust.user.as_deref(), Some("alice"));
    assert!(rust.error.is_none());
    assert_eq!(
        expected[1],
        Value::object(vec![("ok", Value::string("/tmp/ignored-config"))])
    );
    assert_eq!(
        config_file(
            None,
            &[("AGIW_PC_SSH_CONFIG".into(), "/tmp/ignored-config".into())],
            false
        )
        .as_deref(),
        Some("/tmp/ignored-config")
    );
}

// pc_tunnel.py: def _apply(config, parsed)
#[test]
fn python_matches_blank_and_apply() {
    python_version::require_python();
    let parsed = Value::object(vec![
        ("user", Value::string("alice")),
        ("host", Value::string("pc.local")),
        ("identityFile", Value::string("/keys/id")),
        (
            "forwards",
            Value::Array(vec![Value::object(vec![
                ("name", Value::string("api")),
                ("localPort", Value::integer(10)),
                ("remotePort", Value::integer(20)),
            ])]),
        ),
    ]);
    let invalid = Value::object(vec![("user", Value::string("bad name"))]);
    let cases = vec![
        Value::object(vec![("kind", Value::string("blank"))]),
        Value::object(vec![
            ("kind", Value::string("apply")),
            ("parsed", parsed.clone()),
        ]),
        Value::object(vec![("kind", Value::string("apply")), ("parsed", invalid)]),
    ];
    let expected = compare(&cases);
    let empty = blank();
    assert_eq!(
        json::dumps(&expected[0], json::DUMPS_COMPACT_SORTED),
        json::dumps(
            &Value::object(vec![(
                "ok",
                Value::object(vec![
                    ("user", Value::Null),
                    ("host", Value::Null),
                    ("identityFile", Value::Null),
                    ("forwards", Value::Array(vec![])),
                ])
            )]),
            json::DUMPS_COMPACT_SORTED
        )
    );
    let mut config = blank();
    assert!(apply(&mut config, &parsed).is_ok());
    let got = Value::object(vec![(
        "ok",
        Value::object(vec![
            ("user", Value::string(config.user.as_deref().unwrap_or(""))),
            ("host", Value::string(config.host.as_deref().unwrap_or(""))),
            (
                "identityFile",
                Value::string(config.identity_file.as_deref().unwrap_or("")),
            ),
            (
                "forwards",
                Value::Array(
                    config
                        .forwards
                        .iter()
                        .map(|f| {
                            Value::object(vec![
                                ("name", Value::string(&f.name)),
                                ("localPort", Value::integer(f.local_port.into())),
                                ("remotePort", Value::integer(f.remote_port.into())),
                                ("id", Value::string(&f.id)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]),
    )]);
    assert_eq!(
        json::dumps(&got, json::DUMPS_COMPACT_SORTED),
        json::dumps(&expected[1], json::DUMPS_COMPACT_SORTED)
    );
    let mut invalid_config = empty;
    assert!(apply(&mut invalid_config, cases[2].get("parsed").unwrap()).is_err());
    assert_eq!(
        expected[2],
        Value::object(vec![("error", Value::string("VALUEERROR"))])
    );
}

// pc_tunnel.py: def runnable(config)
#[test]
fn python_matches_runnable_truthiness() {
    python_version::require_python();
    let rows = Value::Array(vec![Value::object(vec![
        ("name", Value::string("api")),
        ("localPort", Value::integer(10)),
        ("remotePort", Value::integer(20)),
        ("id", Value::string("pc:api")),
    ])]);
    let cases = vec![
        Value::object(vec![
            ("kind", Value::string("runnable")),
            (
                "config",
                Value::object(vec![
                    ("user", Value::string("u")),
                    ("host", Value::string("h")),
                    ("identityFile", Value::string("")),
                    ("forwards", rows.clone()),
                ]),
            ),
        ]),
        Value::object(vec![
            ("kind", Value::string("runnable")),
            (
                "config",
                Value::object(vec![
                    ("user", Value::string("u")),
                    ("host", Value::string("h")),
                    ("identityFile", Value::string("/id")),
                    ("forwards", rows),
                    ("error", Value::string("")),
                ]),
            ),
        ]),
    ];
    let expected = compare(&cases);
    let base = Config {
        user: Some("u".into()),
        host: Some("h".into()),
        identity_file: Some("".into()),
        forwards: vec![Forward {
            name: "api".into(),
            local_port: 10,
            remote_port: 20,
            id: "pc:api".into(),
        }],
        error: None,
    };
    assert_eq!(
        expected[0],
        Value::object(vec![("ok", Value::Bool(runnable(&base)))])
    );
    let valid_empty_error = Config {
        identity_file: Some("/id".into()),
        error: Some(String::new()),
        ..base
    };
    assert_eq!(
        expected[1],
        Value::object(vec![("ok", Value::Bool(runnable(&valid_empty_error)))])
    );
}

// pc_tunnel.py: def targets(config, accepts)
#[test]
fn python_matches_tunnel_decisions_and_argv() {
    python_version::require_python();
    let rows = Value::Array(vec![Value::object(vec![
        ("name", Value::string("api")),
        ("localPort", Value::integer(18795)),
        ("remotePort", Value::integer(8080)),
        ("id", Value::string("pc:api")),
    ])]);
    let cfg_value = Value::object(vec![
        ("user", Value::string("alice")),
        ("host", Value::string("pc.local")),
        ("identityFile", Value::string("/keys/id")),
        ("forwards", rows),
    ]);
    let config_case = Value::object(vec![
        ("kind", Value::string("runnable")),
        ("config", cfg_value.clone()),
    ]);
    let cases = vec![
        config_case,
        Value::object(vec![
            ("kind", Value::string("ssh")),
            ("config", cfg_value.clone()),
        ]),
        Value::object(vec![
            ("kind", Value::string("describe")),
            ("config", cfg_value.clone()),
            ("opened", Value::Array(vec![Value::integer(18795)])),
        ]),
        Value::object(vec![
            ("kind", Value::string("targets")),
            ("config", cfg_value.clone()),
            ("opened", Value::Array(vec![Value::integer(18795)])),
        ]),
        Value::object(vec![
            ("kind", Value::string("supervise")),
            ("config", cfg_value),
        ]),
    ];
    let expected = compare(&cases);
    let cfg = Config {
        user: Some("alice".into()),
        host: Some("pc.local".into()),
        identity_file: Some("/keys/id".into()),
        forwards: vec![Forward {
            name: "api".into(),
            local_port: 18795,
            remote_port: 8080,
            id: "pc:api".into(),
        }],
        error: None,
    };
    assert_eq!(
        expected[0],
        Value::object(vec![("ok", Value::Bool(runnable(&cfg)))])
    );
    assert_eq!(
        expected[1],
        Value::object(vec![(
            "ok",
            Value::Array(
                ssh_command(&cfg)
                    .expect("ssh command")
                    .iter()
                    .map(|s| Value::string(s))
                    .collect()
            )
        )])
    );
    let status = describe(&cfg, |port| port == 18795);
    assert_eq!(
        json::dumps(
            &Value::object(vec![("ok", status.clone())]),
            json::DUMPS_COMPACT_SORTED
        ),
        json::dumps(&expected[2], json::DUMPS_COMPACT_SORTED)
    );
    let (target_status, target_rows) = targets(&cfg, |port| port == 18795);
    assert_eq!(
        json::dumps(
            &Value::object(vec![(
                "ok",
                Value::Array(vec![target_status, Value::Array(target_rows)])
            )]),
            json::DUMPS_COMPACT_SORTED
        ),
        json::dumps(&expected[3], json::DUMPS_COMPACT_SORTED)
    );
    let stopped = StopSignal::new();
    stopped.stop();
    assert_eq!(
        json::dumps(&expected[4], json::DUMPS_COMPACT_SORTED),
        json::dumps(
            &Value::object(vec![(
                "ok",
                supervise(&cfg, &stopped, std::time::Duration::ZERO)
            )]),
            json::DUMPS_COMPACT_SORTED
        )
    );
    let Value::Object(pairs) = status else {
        panic!("status object")
    };
    assert_eq!(
        pairs
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>(),
        ["state", "reason", "detail", "host", "user", "forwards"]
    );
}
