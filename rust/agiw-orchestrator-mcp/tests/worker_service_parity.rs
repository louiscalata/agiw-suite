mod checkout;
pub mod cli_support;
mod service_io;
use agiw_orchestrator_mcp::fleet::WORKERS;
use agiw_orchestrator_mcp::json::Value as V;
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::service::{CompletedProcess, ServiceError};
use agiw_orchestrator_mcp::urandom::mkdtemp;
use agiw_orchestrator_mcp::worker_service::{self as worker, WorkerService};
use cli_support::{fuzz, Oracle};
use service_io::{exception, hex, strings, written, Fixture};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

struct Case<'a> {
    op: &'a str,
    args: Vec<String>,
    node: &'a str,
    git: &'a str,
    uid: Option<u32>,
    rc: i32,
    load: bool,
    width: usize,
}

impl Case<'_> {
    // agiw/worker_service.py: def main(argv=None)
    fn run(self, oracle: &mut Oracle) {
        let fallback = self.op.starts_with("fallback");
        let process_home = std::env::var("HOME").expect("fixture home");
        let input = V::Array(vec![
            V::string(self.op),
            strings(&self.args),
            V::string(self.node),
            V::string(self.git),
            self.uid.map_or(V::Null, |uid| V::integer(uid.into())),
            V::integer(self.rc.into()),
            V::Bool(self.load),
            V::integer(self.width as i128),
            V::string(&process_home),
        ]);
        let expected = oracle.ask(&input);
        let home = oracle.home.join("worker");
        let env = [
            ("HOME".into(), home.display().to_string()),
            ("AGIW_NODE".into(), self.node.into()),
            ("AGIW_GIT".into(), self.git.into()),
            ("PATH".into(), String::new()),
        ]
        .into();
        let root = if self.op.starts_with("config_") {
            let config = home.join(agiw_orchestrator_mcp::fleet::ROUTER_CONFIG);
            fs::create_dir_all(config.parent().unwrap()).unwrap();
            fs::write(
                config,
                if self.op == "config_json" {
                    b"{"
                } else {
                    b"\xff"
                },
            )
            .unwrap();
            home.as_path()
        } else {
            checkout::root()
        };
        let mut service = WorkerService::new(root, &home, "python", env);
        service.uid = self.uid;
        service.repo_root = home.join("root");
        service.fallback_dirs.clear();
        if fallback {
            service.fallback_dirs.push("~/.local/bin".into());
            if self.op == "fallback" {
                service.home = process_home.into();
            }
        }
        let mut io = Fixture {
            home: home.clone(),
            calls: vec![],
            responses: vec![CompletedProcess {
                returncode: self.rc,
                ..Default::default()
            }]
            .into_iter(),
        };
        let mut stdout = String::new();
        let mut stderr = String::new();
        let args = &self.args;
        let actual = (|| -> Result<V, ServiceError> {
            Ok(match self.op {
                "worker_id" => V::string(worker::worker_id_of(checkout::root(), args)?),
                "render" | "fallback_render" => {
                    let (worker, data) = service.render_plist(args)?;
                    V::Array(vec![V::string(worker), hex(&data)])
                }
                "mac_path" => V::string(worker::mac_path(self.node)?),
                "minimal_path" => V::string(worker::minimal_path(
                    &args.iter().map(String::as_str).collect::<Vec<_>>(),
                )),
                "plist_path" => {
                    V::string(worker::plist_path(&args[0], &home)?.display().to_string())
                }
                "resolve" | "fallback" | "fallback_resolve" => {
                    let (node, git) = worker::resolve_tools(&service, |_| None)?;
                    strings(&[node, git])
                }
                "install" => {
                    let (path, cmd) = service.install(args, self.load, &mut io)?;
                    V::Array(vec![V::string(path.display().to_string()), strings(&cmd)])
                }
                "main" | "config_utf8" | "config_json" => {
                    let exit = worker::main(
                        "worker_service.py",
                        args,
                        Some(&self.width.to_string()),
                        &service,
                        &mut io,
                    )?;
                    stdout = exit.stdout;
                    stderr = exit.stderr;
                    if exit.system_exit {
                        V::Array(vec![
                            V::string("SYSTEMEXIT"),
                            V::string(exit.code.to_string()),
                        ])
                    } else {
                        V::integer(exit.code.into())
                    }
                }
                _ => unreachable!(),
            })
        })()
        .unwrap_or_else(exception);
        let definition = WORKERS
            .iter()
            .map(|id| worker::plist_path(id, &home).expect("known worker"))
            .find(|p| p.exists());
        let result = V::Array(vec![
            actual,
            V::Array(io.calls),
            definition.as_deref().map_or(V::Null, written),
            V::Bool(home.join("Library/Logs/agiw").is_dir()),
            V::string(stdout),
            V::string(stderr),
        ]);
        assert_eq!(result, expected, "{input:?}");
        if home.exists() {
            fs::remove_dir_all(home).expect("cleanup");
        }
    }
}

#[test]
// agiw/worker_service.py: def main(argv=None)
fn worker_service_parity() {
    if std::env::var_os("AGIW_WORKER_PARITY_CHILD").is_none() {
        let home = mkdtemp("agiw-worker-").expect("mkdtemp");
        let path = home.join(".local/bin/node");
        fs::create_dir_all(path.parent().expect("tool dir")).expect("mkdir");
        fs::write(&path, []).expect("empty tool");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("mode");
        let mut child = ChildGuard(
            Command::new(std::env::current_exe().expect("test binary"))
                .args([
                    "--exact",
                    std::thread::current().name().expect("test name"),
                    "--nocapture",
                ])
                .env("HOME", &home)
                .env("AGIW_WORKER_PARITY_CHILD", "1")
                .stdout(Stdio::null())
                .spawn()
                .expect("run with temporary HOME"),
        );
        let status = child.0.wait().expect("fixture status");
        fs::remove_dir_all(home).expect("remove fixture");
        assert!(status.success());
        return;
    }
    let mut oracle = Oracle::new(include_str!("worker_service.pyfragment"));
    let (mut rng, count) = fuzz(0x51748, 192);
    let valid = [
        "--worker-id",
        WORKERS[0],
        "--token-file",
        "fixture",
        "--label",
        "a & b<>\r\n😀",
    ]
    .map(str::to_owned)
    .to_vec();
    for (op, args) in [
        ("render", valid.clone()),
        ("install", valid.clone()),
        ("worker_id", valid.clone()),
        ("worker_id", vec!["--token".into()]),
        ("worker_id", vec!["--token-file=".into()]),
        (
            "worker_id",
            vec!["--worker-id=bad".into(), "--token-file".into()],
        ),
        ("fallback", vec![]),
        ("fallback_resolve", vec![]),
        ("fallback_render", valid.clone()),
        ("main", vec![]),
        ("main", vec!["--help".into()]),
        ("main", vec!["bad".into()]),
        ("main", vec!["--oops".into(), "render".into()]),
        ("main", vec!["install".into(), "--load".into()]),
        (
            "main",
            [
                vec!["--load".into(), "install".into(), "--".into()],
                valid.clone(),
            ]
            .concat(),
        ),
        (
            "main",
            [vec!["render".into(), "--".into()], valid.clone()].concat(),
        ),
    ] {
        for (rc, uid) in [(0, Some(42)), (3, Some(42)), (0, None)] {
            Case {
                op,
                args: args.clone(),
                node: if op.starts_with("fallback") {
                    ""
                } else {
                    "/bin/node"
                },
                git: "/usr/bin/git",
                uid,
                rc,
                load: true,
                width: 80,
            }
            .run(&mut oracle);
        }
    }
    for rc in (-35..=-1).chain([-64, -65, i32::MIN]) {
        Case {
            op: "install",
            args: valid.clone(),
            node: "/bin/node",
            git: "/usr/bin/git",
            uid: Some(42),
            rc,
            load: true,
            width: 80,
        }
        .run(&mut oracle);
    }
    let prefixes: &[&[&str]] = &[
        &["install", "--load", "--"],
        &["--load", "install"],
        &["install", "--load"],
        &["install", "--", "--load"],
        &["--load", "install", "--", "--"],
        &["--", "install", "--", "--"],
        &["--lo", "--load", "install", "--", "--", "--"],
        &["render", "--help"],
        &["render", "-h", "--load"],
        &["--load", "--", "render", "--"],
        &["--load=true", "install"],
        &["--l", "install", "--worker-id=unknown"],
        &["--bad", "--lo", "render", "--"],
        &["-1", "--help"],
        &["--", "--load", "install"],
        &["--help", "--load", "install"],
        &["install", "--", "--", "--", "--"],
    ];
    for prefix in prefixes {
        let args = prefix
            .iter()
            .map(|s| s.to_string())
            .chain(valid.iter().cloned())
            .collect();
        Case {
            op: "main",
            args,
            node: "/bin/node",
            git: "/usr/bin/git",
            uid: Some(42),
            rc: -15,
            load: true,
            width: 80,
        }
        .run(&mut oracle);
    }
    let paths = [
        "/bin/git",
        "/usr/bin/node",
        "/bin/tool",
        "a",
        "/a/../b",
        "/opt/./bin/",
        "//dir//node",
        "///",
        "/abc/b&c",
        "bad-dir/name",
        "",
        "../../p",
        "q<r",
        "a\r\nb",
        "🐛",
        "\x01",
    ];
    for _ in 0..count {
        let op = *rng.choice(&[
            "mac_path",
            "minimal_path",
            "worker_id",
            "plist_path",
            "resolve",
            "render",
            "install",
            "main",
            "main",
        ]);
        let mut args = match op {
            "minimal_path" | "plist_path" => (0..=rng.below(6))
                .map(|_| rng.choice(&paths).to_string())
                .collect(),
            _ => match rng.below(6) {
                0 => vec!["--worker-id".into()],
                1 => vec!["--token-file=".into(), "--worker-id=unknown".into()],
                _ => vec![
                    format!("--worker-id={}", rng.choice(&WORKERS)),
                    "--token-file=fixture".into(),
                    rng.choice(&paths).to_string(),
                ],
            },
        };
        if op == "main" {
            let prefix: &[&str] = rng.choice(&[
                &["--help"][..],
                &["--lo", "install", "--"],
                &["--load", "install"],
                &["--", "render", "--"],
                &["render"],
                &["install", "--load"],
                &["install"],
                &["bad"],
                &["--bad", "render"],
            ]);
            args.splice(..0, prefix.iter().map(|s| s.to_string()));
        }
        let node = if rng.below(2) == 0 {
            "/usr/bin/node"
        } else {
            rng.choice(&paths)
        };
        let git = if rng.below(2) == 0 {
            "/usr/bin/git"
        } else {
            rng.choice(&paths)
        };
        Case {
            op,
            args,
            node,
            git,
            uid: *rng.choice(&[Some(0), Some(42), None]),
            rc: rng.below(3) as i32,
            load: rng.below(2) == 0,
            width: 40 + rng.below(70),
        }
        .run(&mut oracle);
    }
    oracle.finish();
}

#[test]
// agiw/worker_service.py: def main(argv=None)
fn config_decoding_errors() {
    let mut oracle = Oracle::new(include_str!("worker_service.pyfragment"));
    for op in ["config_json", "config_utf8"] {
        Case {
            op,
            args: [
                "render",
                "--",
                "--worker-id",
                WORKERS[0],
                "--token-file=fixture",
            ]
            .map(str::to_owned)
            .to_vec(),
            node: "/bin/node",
            git: "/bin/git",
            uid: Some(42),
            rc: 0,
            load: false,
            width: 80,
        }
        .run(&mut oracle);
    }
    oracle.finish();
}
