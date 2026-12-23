pub mod cli_support;
mod service_io;
use agiw_orchestrator_mcp::json::{PyStr, Value as V};
use agiw_orchestrator_mcp::service::{self, CompletedProcess, ServiceError, ServiceManager};
use cli_support::{fuzz, Oracle};
use service_io::{exception, hex, strings, written, Fixture};

const SID: &str = "\"fixture, user\",\"S-1-5-21-1\"\r\n";

// agiw/service.py: def real_runner(argv)
fn completed(code: i32, text: &str) -> CompletedProcess {
    CompletedProcess {
        returncode: code,
        stdout: text.to_owned(),
        stderr: if code != 0 && code != 3 {
            " failed ".into()
        } else {
            String::new()
        },
    }
}

// agiw/service.py: def _run(self, argv, check=True)
fn response(p: &CompletedProcess) -> V {
    V::Array(vec![
        V::integer(p.returncode.into()),
        V::string(&p.stdout),
        V::string(&p.stderr),
    ])
}

struct Case<'a> {
    kind: &'a str,
    op: &'a str,
    replies: Vec<CompletedProcess>,
    existing: bool,
    args: Vec<PyStr>,
    opts: Vec<PyStr>,
    user: &'a str,
    domain: &'a str,
}

impl Case<'_> {
    // agiw/service.py: def __init__(self, kind, serve_args=(), serve_options=(), *, home=None, python=None, runner=None, env=None, uid=None, system_dir=None)
    fn request(&self) -> V {
        V::Array(vec![
            V::string(self.kind),
            V::string(self.op),
            V::Array(self.args.iter().map(V::string).collect()),
            V::Array(self.opts.iter().map(V::string).collect()),
            V::string(self.user),
            V::string(self.domain),
            V::Bool(self.existing),
            V::Array(self.replies.iter().map(response).collect()),
        ])
    }

    // agiw/service.py: def __init__(self, kind, serve_args=(), serve_options=(), *, home=None, python=None, runner=None, env=None, uid=None, system_dir=None)
    fn actual(self, home: std::path::PathBuf) -> V {
        let mut io = Fixture {
            home: home.clone(),
            calls: Vec::new(),
            responses: self.replies.into_iter(),
        };
        let mut path = None;
        let actual = (|| -> Result<V, ServiceError> {
            let data = if self.existing {
                home.join("Data").display().to_string()
            } else {
                "relative".into()
            };
            let env = [
                ("USERNAME".to_owned(), self.user.to_owned()),
                ("USERDOMAIN".into(), self.domain.into()),
                ("LOCALAPPDATA".into(), data),
            ]
            .into();
            let mut manager = ServiceManager::new(
                self.kind,
                self.args.clone(),
                self.opts,
                &home,
                "python",
                env,
            )?;
            manager.uid = Some(42);
            let definition = manager.definition_path();
            path = Some(definition.clone());
            if self.existing {
                std::fs::create_dir_all(definition.parent().expect("folder")).expect("create");
                std::fs::write(&definition, b"old").expect("write");
            }
            Ok(match self.op {
                "long_status" => {
                    manager.home.push("long/".repeat(1000));
                    manager.status(&mut io)?
                }
                "command" => V::Array(manager.command().into_iter().map(V::string).collect()),
                "install" => strings(&manager.install(&mut io)?),
                "uninstall" => strings(&manager.uninstall(&mut io)?),
                "status" => manager.status(&mut io)?,
                "windows_task" => V::string(manager.windows_task(&mut io)?),
                "render" => {
                    if self.existing {
                        std::fs::write(home.join("pythonw.exe"), []).expect("fixture");
                    }
                    let python = ServiceManager::default_python(
                        self.kind,
                        &home.join("bin/python.exe"),
                        &home,
                    );
                    V::Array(vec![
                        V::Array(manager.command().into_iter().map(V::string).collect()),
                        V::string(definition.display().to_string()),
                        manager
                            .log_path()
                            .map_or(V::Null, |p| V::string(p.display().to_string())),
                        V::string(manager.windows_user()),
                        V::string(python),
                        hex(&manager.render()?),
                    ])
                }
                "quote" => V::Array(
                    self.args
                        .iter()
                        .map(|a| V::string(service::windows_quote(a)))
                        .collect(),
                ),
                "runner" | "latin1" => {
                    let args = self
                        .args
                        .iter()
                        .cloned()
                        .map(PyStr::into_string)
                        .collect::<Result<Vec<_>, _>>()
                        .expect("runner fixture");
                    let capture = |argv: &[String], timeout: std::time::Duration| {
                        assert_eq!(argv, self.args);
                        assert_eq!(timeout.as_secs(), 60);
                        Ok((9, b"x\xff".to_vec(), b"\xc1!".to_vec()))
                    };
                    let result = if self.op == "runner" {
                        service::real_runner(&args, capture)?
                    } else {
                        service::real_runner_with_decoder(&args, capture, |bytes| {
                            bytes.iter().copied().map(char::from).collect()
                        })?
                    };
                    response(&result)
                }
                "state" => {
                    let state = service::derive_service_observation(
                        self.kind,
                        &io.responses.next().expect("state"),
                    );
                    service::transition_service_observation(
                        V::object(vec![("loaded", V::Bool(false)), ("running", V::Bool(true))]),
                        state,
                    )
                }
                _ => unreachable!(),
            })
        })()
        .unwrap_or_else(exception);
        let actual = V::Array(vec![
            actual,
            V::Array(io.calls),
            path.as_deref().map_or(V::Null, written),
            V::Bool(home.join("Library/Logs/agiw").is_dir()),
            V::string(""),
            V::string(""),
        ]);
        if home.exists() {
            std::fs::remove_dir_all(home).expect("cleanup");
        }
        actual
    }

    // agiw/service.py: def __init__(self, kind, serve_args=(), serve_options=(), *, home=None, python=None, runner=None, env=None, uid=None, system_dir=None)
    fn run(self, oracle: &mut Oracle) {
        let request = self.request();
        let expected = oracle.ask(&request);
        let actual = self.actual(oracle.home.join("service"));
        assert_eq!(actual, expected, "{request:?}");
    }
}

#[test]
#[should_panic(expected = "unexpected runner exception TYPEERROR:  failed ")]
// agiw/service.py: def windows_task(self)
fn windows_task_unexpected_runner_exception() {
    let case = Case {
        kind: "windows",
        op: "windows_task",
        replies: vec![completed(-996, "")],
        existing: false,
        args: vec![],
        opts: vec![],
        user: "account",
        domain: "test",
    };
    let mut oracle = Oracle::new(include_str!("service.pyfragment"));
    let V::Array(reply) = &oracle.ask(&case.request()) else {
        panic!("expected service result");
    };
    assert_eq!(
        reply[0],
        V::Array(vec![V::string("TYPEERROR"), V::string(" failed ")])
    );
    let home = oracle.home.join("service");
    oracle.finish();
    case.actual(home);
}

type Scenario<'a> = (&'a str, &'a str, &'a [(i32, &'a str)]);

#[test]
// agiw/service.py: def _run(self, argv, check=True)
fn runner_exceptions() {
    let mut oracle = Oracle::new(include_str!("service.pyfragment"));
    let (mut rng, count) = fuzz(0x517518, 48);
    let schedules: &[Scenario<'_>] = &[
        ("mac", "status", &[(0, "")]),
        ("mac", "uninstall", &[(0, ""), (113, "")]),
        (
            "mac",
            "install",
            &[(0, ""), (1, ""), (1, ""), (0, ""), (0, ""), (0, "")],
        ),
        ("windows", "status", &[(0, "Running")]),
        (
            "windows",
            "uninstall",
            &[(0, "Running"), (0, ""), (0, "Ready"), (0, "")],
        ),
        (
            "windows",
            "install",
            &[
                (0, ""),
                (0, "Running"),
                (0, ""),
                (0, "Ready"),
                (0, ""),
                (0, "Running"),
            ],
        ),
    ];
    for &(kind, op, schedule) in schedules {
        for i in 0..schedule.len() * 2 + count {
            let (step, code) = if i < schedule.len() * 2 {
                (i / 2, [-997, -996][i % 2])
            } else {
                (rng.below(schedule.len()), *rng.choice(&[-997, -996]))
            };
            let mut replies = Vec::new();
            if kind == "windows" {
                replies.push(completed(0, SID));
            }
            let index = replies.len() + step;
            replies.extend(schedule.iter().map(|&(rc, text)| completed(rc, text)));
            let mut failure = completed(code, "");
            failure.stderr = cli_support::fuzz_support::soup(&mut rng, 16);
            replies[index] = failure;
            let rollback = kind == "mac" && op == "install" && step >= 3;
            Case {
                kind,
                op,
                replies,
                existing: rollback || i % 2 == 0,
                args: vec![],
                opts: vec![],
                user: "account",
                domain: "test",
            }
            .run(&mut oracle);
        }
    }
    oracle.finish();
}

#[test]
// agiw/service.py: def install(self)
fn service_parity() {
    let mut oracle = Oracle::new(include_str!("service.pyfragment"));
    let (mut rng, count) = fuzz(0x517517, 192);
    let fixed: &[Scenario<'_>] = &[
        ("mac", "long_status", &[(113, "")]),
        ("linux", "status", &[]),
        ("mac", "runner", &[]),
        ("windows", "latin1", &[]),
        ("mac", "install", &[(0, ""), (0, "")]),
        ("mac", "install", &[(0, ""), (1, ""), (0, "")]),
        (
            "mac",
            "install",
            &[(0, ""), (1, ""), (1, ""), (0, ""), (0, ""), (0, "")],
        ),
        ("mac", "install", &[(-999, ""), (0, ""), (0, ""), (113, "")]),
        (
            "mac",
            "install",
            &[(7, ""), (1, ""), (5, ""), (0, ""), (1, ""), (1, "")],
        ),
        ("mac", "uninstall", &[(-999, ""), (113, "")]),
        ("mac", "uninstall", &[(0, ""), (-998, "")]),
        (
            "mac",
            "uninstall",
            &[(0, ""), (1, "Could not find service")],
        ),
        ("mac", "status", &[(0, "  state = running\n")]),
        (
            "windows",
            "install",
            &[
                (0, SID),
                (0, ""),
                (0, "Running"),
                (0, ""),
                (0, "Queued"),
                (0, "Ready"),
                (0, ""),
                (0, "Ready"),
                (0, "Running"),
            ],
        ),
        (
            "windows",
            "install",
            &[(0, SID), (0, ""), (0, "Ready"), (1, "")],
        ),
        (
            "windows",
            "install",
            &[
                (0, SID),
                (0, ""),
                (0, "Ready"),
                (0, ""),
                (0, "Queued"),
                (0, "Ready"),
                (0, "Queued"),
                (0, "Queued"),
                (0, "Queued"),
                (0, "Queued"),
            ],
        ),
        ("windows", "install", &[(0, SID), (0, ""), (0, "Unknown")]),
        (
            "windows",
            "install",
            &[
                (0, SID),
                (0, ""),
                (0, "Running"),
                (-999, ""),
                (0, "Running"),
                (0, "Running"),
                (0, "Running"),
                (0, "Running"),
                (0, "Running"),
                (0, "Running"),
            ],
        ),
        (
            "windows",
            "uninstall",
            &[(0, SID), (0, "Running"), (-999, ""), (0, "Ready"), (0, "")],
        ),
        ("windows", "uninstall", &[(0, SID), (3, "")]),
        (
            "windows",
            "uninstall",
            &[(0, SID), (0, "Unknown"), (0, ""), (0, "Queued")],
        ),
        ("windows", "status", &[(0, SID), (0, "Running")]),
        ("windows", "windows_task", &[(-999, "")]),
        ("windows", "windows_task", &[(-998, "")]),
        ("windows", "windows_task", &[(-997, "")]),
        ("windows", "install", &[(-997, "")]),
        ("windows", "uninstall", &[(-997, "")]),
        ("windows", "status", &[(-997, "")]),
        ("windows", "windows_task", &[(0, "S-1-2-3\rtrailing")]),
        ("windows", "windows_task", &[(0, "S-1-2-3\ntrailing")]),
        ("windows", "windows_task", &[(0, "\"x\"oops,S-1-5-21")]),
        ("windows", "windows_task", &[(0, "\"x\"\"y\",S-1-5-21")]),
        (
            "windows",
            "windows_task",
            &[(0, "\"x\n\",S-1-5-21,\"broken")],
        ),
    ];
    for &(kind, op, replies) in fixed {
        for existing in [false, true] {
            Case {
                kind,
                op,
                replies: replies
                    .iter()
                    .map(|&(code, text)| completed(code, text))
                    .collect(),
                existing,
                args: vec!["--state-dir".into(), "folder".into()],
                opts: vec![],
                user: "account",
                domain: "test",
            }
            .run(&mut oracle);
        }
    }
    let samples = [
        "",
        " ",
        "\r\n",
        "\u{1c}",
        "/a/b/",
        "🐛",
        "a\u{a0}b",
        "a\\",
        "\\\"",
        "x y\\",
        "<arg>&",
        "x\r\ny",
        "x\ty",
        "\\\\",
        "\"quote\"",
    ];
    let states = [
        "",
        "missing",
        "Running",
        "Queued",
        "Ready",
        "Disabled",
        "Unknown",
        "other",
        " state = running \n",
        "could NOT find SERVice",
        "Could not find ſervıce",
    ];
    for i in 0..count {
        let kind = *rng.choice(&["mac", "windows"]);
        let op = *rng.choice(&[
            "render",
            "quote",
            "status",
            "state",
            "uninstall",
            "install",
            "windows_task",
        ]);
        let mut replies = Vec::new();
        if (kind == "windows" || op == "windows_task") && op != "state" {
            replies.push(completed(
                0,
                rng.choice(&[SID, SID, SID, "\"invalid", "S-1-2-3", "x,y"]),
            ));
        }
        for _ in 0..18 {
            replies.push(completed(
                *rng.choice(&[0, 0, 0, 0, 1, 3, 113, -999, -998]),
                rng.choice(&states),
            ));
        }
        let args = (0..rng.below(9))
            .map(|_| PyStr::from(*rng.choice(&samples)))
            .collect();
        let opts = vec!["--name".into(), PyStr::from(*rng.choice(&samples))];
        Case {
            kind,
            op,
            replies,
            existing: i % 2 == 0,
            args,
            opts,
            user: rng.choice(&samples),
            domain: rng.choice(&samples),
        }
        .run(&mut oracle);
    }
    oracle.finish();
}

#[test]
// agiw/service.py: def render(self)
fn surrogate_service_arguments() {
    let mut oracle = Oracle::new(include_str!("service.pyfragment"));
    let (mut rng, count) = fuzz(0x517519, 48);
    for index in 0..count + 6 {
        let mut text = match index {
            0 => PyStr::new(),
            1 => PyStr::from("<&>\r\n🦀"),
            2 => PyStr::from("quoted \\\""),
            3 => PyStr::from("\u{7}"),
            4 => PyStr::from("🌿 \t"),
            5 => PyStr::from("text"),
            _ => PyStr::from(cli_support::fuzz_support::soup(&mut rng, 16)),
        };
        text.push_codepoint(match index {
            0 | 2 | 3 => 0xd800,
            1 | 4 => 0xdc80,
            5 => 0xdfff,
            _ => 0xd800 + rng.below(2048) as u32,
        });
        if matches!(index, 4 | 5) {
            text.push_codepoint(0xdcff);
        }
        if index == 5 {
            text.push_str(" trailing\\");
        }
        for kind in ["mac", "windows"] {
            for option in [false, true] {
                let mut args = vec!["--state-dir".into(), "dir <&>".into()];
                let mut opts = vec!["--name".into(), "test".into()];
                if option {
                    opts[1] = text.clone();
                } else {
                    args[1] = text.clone();
                }
                for op in ["command", "render", "install"] {
                    Case {
                        kind,
                        op,
                        replies: vec![completed(0, SID)],
                        existing: index % 2 == 0,
                        args: args.clone(),
                        opts: opts.clone(),
                        user: "account & 🦀",
                        domain: "test",
                    }
                    .run(&mut oracle);
                }
            }
        }
        Case {
            kind: "windows",
            op: "quote",
            replies: vec![],
            existing: false,
            args: vec![text],
            opts: vec![],
            user: "account",
            domain: "test",
        }
        .run(&mut oracle);
    }
    oracle.finish();
}
