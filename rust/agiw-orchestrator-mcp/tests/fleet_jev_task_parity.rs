pub mod l18;
use agiw_orchestrator_mcp::{
    fleet_jev_task as j,
    json::{self, Value as V},
    posix_path,
    process::{self, Outcome, SurrogateOutcome},
    python_str::strip,
    urandom,
};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    time::Duration,
};

// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
fn isolated_resolver(vary_home: bool) -> bool {
    if let Some(root) = std::env::var_os("AGIW_RESOLVER_CHILD").filter(|root| {
        let path = std::path::Path::new(root);
        path.file_name()
            .is_some_and(|s| s.as_encoded_bytes().starts_with(b"resolver-"))
            && std::env::args_os()
                .skip(1)
                .eq(["--exact", std::thread::current().name().unwrap()])
            && std::env::var_os("TMPDIR").as_ref() == Some(root)
            && std::env::var_os("PATH")
                == std::env::join_paths([path.to_path_buf(), path.join("bin")]).ok()
    }) {
        assert_eq!(
            std::env::current_dir().unwrap(),
            fs::canonicalize(root).unwrap()
        );
        return true;
    }
    let tmp = l18::Temp(urandom::mkdtemp("resolver-").expect("mkdtemp"));
    let home = tmp.0.to_str().unwrap();
    symlink(l18::interpreter::python(), tmp.0.join("python3")).unwrap();
    fs::create_dir(tmp.0.join("bin")).unwrap();
    let mut env = vec![
        ("AGIW_RESOLVER_CHILD".into(), home.into()),
        ("TMPDIR".into(), home.into()),
        ("PATH".into(), format!("{home}:{home}/bin")),
    ];
    for name in ["AGIW_FUZZ_SEED", "AGIW_FUZZ_CASES"] {
        if let Ok(value) = std::env::var(name) {
            env.push((name.into(), value));
        }
    }
    let mut homes = vec![Some(home.to_owned())];
    if vary_home {
        homes.extend([Some(format!("{home}///")), Some(String::new()), None]);
    }
    for process_home in homes {
        let mut child_env = env.clone();
        if let Some(value) = process_home {
            child_env.push(("HOME".into(), value));
        }
        let outcome = process::run(
            &[
                std::env::current_exe().unwrap().to_str().unwrap().into(),
                "--exact".into(),
                std::thread::current().name().unwrap().into(),
            ],
            Some(&tmp.0),
            &child_env,
            Duration::from_secs(120),
        );
        assert!(
            matches!(&outcome, Outcome::Exited {code: Some(0), stderr, stdout} if stderr.is_empty() && stdout.contains("1 passed")),
            "{outcome:?}"
        );
    }
    false
}

// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
fn compare_resolver(inputs: Vec<(String, V, bool)>) {
    let home = std::env::var("HOME").ok();
    let mut process = V::object(vec![("PATH", V::string(std::env::var("PATH").unwrap()))]);
    if let Some(home) = &home {
        process.set("HOME", V::string(home));
    }
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    for (i, (path, mut env, exists)) in inputs.into_iter().enumerate() {
        let configured = (i % 2 == 0).then_some(path.as_str());
        env.set("AGIW_JEV_TASK", V::string(&path));
        let mut checked = V::Null;
        let resolved =
            j::resolve_jev_task_bin_with(configured.map(Into::into).as_ref(), &env, |p| {
                checked = V::string(p);
                exists
            });
        let expanded = match posix_path::try_expanduser(&path, home.as_deref()) {
            Ok(value) => V::string(value),
            Err(message) => V::Array(vec![V::string("VALUEERROR"), V::string(message)]),
        };
        let result = match resolved {
            Ok(value) => value.map_or(V::Null, V::string),
            Err(e) => V::Array(vec![V::string(e.code), V::string(e.message)]),
        };
        expected.push(V::Array(vec![
            expanded,
            result,
            checked,
            V::string(j::keyword(strip(&path))),
            V::string(""),
            V::string(""),
        ]));
        cases.push(V::Array(vec![
            configured.map_or(V::Null, V::string),
            env,
            V::Bool(exists),
            process.clone(),
        ]));
    }
    let replies = l18::oracle(include_str!("fleet_jev_task_expanduser.pyfragment"), &cases);
    for (i, (want, got)) in expected.iter().zip(replies).enumerate() {
        assert_eq!(want, &got, "case {i}");
    }
}

#[test]
// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
fn expanduser_parity() {
    if !isolated_resolver(true) {
        return;
    }
    let (mut seed, n) = l18::fuzz();
    let tmp = l18::Temp(urandom::mkdtemp("resolver-").expect("mkdtemp"));
    let home = tmp.0.to_str().unwrap();
    let env = V::object(vec![("HOME", V::string(home))]);
    let paths = [
        "~",
        "~/x",
        "~//x/",
        "~root",
        "~root/x",
        "~root//./x",
        "~agiw_missing_user_81c52",
        "~agiw_missing_user_81c52/x",
        "x/~root",
        "~root\0bad/x",
    ];
    let mut cases = Vec::new();
    for i in 0..paths.len() + n {
        let path = if i < paths.len() {
            paths[i].to_owned()
        } else {
            let user = ["", "root", "agiw_missing_user_81c52"][l18::next(&mut seed) as usize % 3];
            let slash = "/".repeat(1 + l18::next(&mut seed) as usize % 4);
            let tail = l18::next(&mut seed);
            format!("~{user}{slash}x-{tail:x}/../é")
        };
        cases.push((path, env.clone(), i % 3 != 1));
    }
    compare_resolver(cases);
}

// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
fn fixture(path: &str, mode: u32) {
    fs::File::create_new(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
fn auto_parity() {
    if !isolated_resolver(false) {
        return;
    }
    let (mut seed, n) = l18::fuzz();
    fs::create_dir("supplied").unwrap();
    fixture("supplied/jev-task", 0o700);
    let supplied = std::env::current_dir().unwrap().join("supplied");
    let env = V::object(vec![("PATH", V::string(supplied.to_str().unwrap()))]);
    compare_resolver(vec![("auto".into(), env.clone(), true)]);
    fixture("bin/jev-task", 0o700);
    let mut cases = vec![
        ("auto".into(), env.clone(), true),
        (
            " AuTo ".into(),
            V::object(vec![("PATH", V::string(""))]),
            false,
        ),
        ("AUTO".into(), V::object(vec![]), true),
    ];
    for _ in 0..n {
        let value = "auto"
            .chars()
            .map(|c| {
                if l18::next(&mut seed).is_multiple_of(2) {
                    c
                } else {
                    c.to_ascii_uppercase()
                }
            })
            .collect();
        cases.push((value, env.clone(), false));
    }
    compare_resolver(cases);
}

#[test]
// CPython 3.13, Lib/shutil.py: def _access_check(fn, mode)
fn auto_access_parity() {
    if !isolated_resolver(false) {
        return;
    }
    let env = V::object(vec![("PATH", V::string(std::env::var("PATH").unwrap()))]);
    fixture("bin/jev-task", 0o700);
    fs::File::create_new("jev-task").unwrap();
    for mode in [0o001, 0o010, 0o600, 0o100] {
        fs::set_permissions("jev-task", fs::Permissions::from_mode(mode)).unwrap();
        compare_resolver(vec![("auto".into(), env.clone(), false)]);
    }
}

#[test]
// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
fn keyword_parity() {
    if !isolated_resolver(false) {
        return;
    }
    let (seed, n) = l18::fuzz();
    let mut rng = l18::fuzz_support::XorShift64Star::new(seed);
    let words = [
        "K",
        "İ",
        "ΟΣ",
        "ＦＡＬＳＥ",
        "falſe",
        "ΑUTO",
        "Off",
        "FALSE",
        "0",
        "",
    ];
    compare_resolver(
        words
            .iter()
            .map(|s| s.to_string())
            .chain((0..n).map(|_| l18::fuzz_support::soup(&mut rng, 10)))
            .map(|word| (word, V::object(vec![]), true))
            .collect(),
    );
}

#[test]
// fleet_jev_task.py: def _interpret(phase, code, stdout, stderr, text_path)
fn analyzers() {
    let (mut seed, n) = l18::fuzz();
    let tmp = l18::Temp(urandom::mkdtemp("analyzer-").expect("mkdtemp"));
    let bin = tmp.0.join("fake.PY");
    fs::write(&bin, "").unwrap();
    let binary = bin.to_str().unwrap();
    let mut expected = vec![];
    let mut cases = vec![];
    let s = |value: &str| V::string(value);
    let snippets = [
        "",
        "ok\n[pre 1/4 flagged]",
        "[post 0/1 flagged]",
        "plan\n\n[post]",
        "{bad",
        r#"{"status":"ok","verdict":"READY"}"#,
        r#"{"status":"ok","plan":" example "}"#,
        r#"{"status":"ok","plan":"a","plan":"b"}"#,
        r#"{"status":"unavailable","errorCode":" BAD ","stage":" stage "}"#,
        "✓\n[post ٩ / ٤ flagged ]",
        "[preliminary]",
        "\n{\"status\":\"ok\"}\ntrailer",
        "\n\u{85}",
        "[pre_1]",
        "[post 2/4 flagged]",
        "\n\n  ABC  \n\n",
    ];
    for i in 0..33 + n {
        let r = if i < 32 {
            i
        } else if i == 32 + n {
            4
        } else {
            l18::next(&mut seed) as usize
        };
        let phase = if r % 2 == 0 { "pre" } else { "post" };
        let mode = r % 7;
        let code = [0, 0, 0, 1, 2, 3][(r / 2) % 6];
        let out = if i == 32 + n {
            r#"{"status":"unavailable","errorCode":" E\ud800 ","stage":" S\udcff "}"#
        } else {
            snippets[r % snippets.len()]
        };
        let err = [
            "",
            "note [unavailable pre details: NOT_SET at setup ; reason]",
            "[unavailable post x: bad code at input;]",
            "nothing",
        ][r % 4];
        let sibling = ["", "READY", "none", "NOT_READY", "x y", "custom_1", ""][mode];
        let timeout = [
            V::Null,
            V::Bool(false),
            V::Float(0.25),
            s("12.5"),
            s("bad"),
            V::integer(-1),
            V::Bool(true),
        ][mode]
            .clone();
        let env = V::object(vec![
            ("PATH", s("")),
            ("TMPDIR", s(tmp.0.to_str().unwrap())),
            ("TEMP", s("a")),
            ("COMSPEC", s("tool")),
            ("AGIW_JEV_TASK_TIMEOUT", s("7")),
        ]);
        let path = tmp.0.join(format!("input-{i}.txt"));
        let paths = j::sibling_paths(&path);
        let create = |p: &std::path::Path| {
            if !sibling.is_empty() {
                fs::write(
                    p,
                    json::dumps(
                        &V::object(vec![("statedVerdict", s(sibling))]),
                        json::DUMPS_COMPACT,
                    ),
                )
                .unwrap()
            }
        };
        create(&paths[mode % 2]);
        let mut trace = vec![];
        let mut dirs = vec![];
        let mut prior = None;
        let mut run = |request: j::Invocation<'_>| {
            let argv = &request.argv;
            let file = request.cwd.join("input.txt");
            let phase = argv[2].as_str().unwrap();
            let job = argv[4].as_str().unwrap();
            if phase == "pre" {
                prior = Some(job.to_owned())
            }
            let mut args = vec![
                "python3",
                binary,
                phase,
                "--id",
                job,
                "--text",
                file.to_str().unwrap(),
                "--driver",
                "never",
                "--kind",
                if phase == "pre" { "draft" } else { "review" },
            ];
            if phase == "post" {
                args.extend(["--pre-id", prior.as_deref().unwrap_or(job)])
            }
            trace.push(V::Array(vec![
                V::Bool(*argv == args),
                V::integer(job.len() as i128),
                V::Float(request.timeout),
                V::string(fs::read_to_string(&file).unwrap()),
                V::integer((fs::metadata(&file).unwrap().permissions().mode() & 0o777).into()),
                V::Bool(file.parent() == Some(request.cwd)),
                V::Bool(
                    request.env
                        == j::child_env(Some(&request.cwd.to_str().unwrap().into()), false, &env),
                ),
            ]));
            dirs.push(request.cwd.to_path_buf());
            match mode {
                1 => SurrogateOutcome::TimedOut,
                2 => SurrogateOutcome::NotStarted(std::io::ErrorKind::NotFound),
                _ => {
                    create(&j::sibling_paths(&file)[mode % 2]);
                    SurrogateOutcome::Exited {
                        code: Some(code),
                        stdout: out.into(),
                        stderr: err.into(),
                    }
                }
            }
        };
        let mut pair = j::make_analyzers(
            (mode != 0).then_some(&binary.into()),
            &timeout,
            "python3",
            &env,
            false,
            &mut run,
        );
        let results = V::Array(vec![
            pair.pre("projected").unwrap(),
            pair.post("review").unwrap(),
        ]);
        expected.push(V::Array(vec![
            j::resolve_jev_task_bin(Some(&binary.into()), &env)
                .unwrap()
                .map_or(V::Null, V::string),
            V::Float(j::timeout_seconds(&timeout, &env)),
            j::child_env(Some(&"work".into()), true, &env),
            j::child_env(None, false, &env),
            j::json_object(out).unwrap().unwrap_or(V::Null),
            j::ok_value(phase, out),
            V::string(j::last_line(out)),
            V::string(j::strip_summary(out)),
            V::Array(paths.iter().map(|p| s(p.to_str().unwrap())).collect()),
            j::sibling_verdict(&path)
                .unwrap()
                .map_or(V::Null, V::string),
            j::stderr_unavailable(phase, err),
            j::interpret(phase, code, out, err, &path).unwrap(),
            results,
            V::Array(trace),
            V::Bool(dirs.iter().all(|d| !d.exists())),
        ]));
        cases.push(V::Array(vec![
            s(phase),
            V::integer(code.into()),
            s(out),
            s(err),
            s(sibling),
            V::integer(mode as i128),
            timeout,
            env,
            s(binary),
            s(path.to_str().unwrap()),
        ]));
    }
    for (i, (a, b)) in expected
        .iter()
        .zip(l18::oracle(
            include_str!("fleet_jev_task.pyfragment"),
            &cases,
        ))
        .enumerate()
    {
        assert_eq!(a, &b, "case {i}")
    }
}

#[test]
// fleet_jev_task.py: def _sibling_verdict(text_path)
fn sibling_invalid_utf8() {
    let tmp = l18::Temp(urandom::mkdtemp("sibling-").expect("mkdtemp"));
    let mut cases = vec![];
    let mut actual = vec![];
    for (i, bytes) in [
        b"{\"note\":\"\xff\",\"statedVerdict\":\"READY\"}".as_slice(),
        b"{\"statedVerdict\":\"NOT_READY\",\"\x80\":\"extra\"}",
        b"{\"statedVerdict\":\"RE\xffADY\"}",
        b"{\"statedVerdict\":\"READY\"}\xff",
        br#"{"statedVerdict":"123456789012345678901234567890123456789012345678901234567890123\ud800"}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let path = tmp.0.join(format!("input-{i}.txt"));
        fs::write(&j::sibling_paths(&path)[i % 2], bytes).unwrap();
        cases.push(V::Array(vec![
            V::string("sibling"),
            V::string(path.to_str().unwrap()),
        ]));
        actual.push(j::sibling_verdict(&path).unwrap().map_or(V::Null, V::string));
    }
    assert_eq!(
        actual,
        l18::oracle(include_str!("fleet_jev_task.pyfragment"), &cases)
    );
}

#[test]
fn failed_analyzer_stops_background_writer() {
    let tmp = l18::Temp(urandom::mkdtemp("analyzer-exit-").unwrap());
    let result = process::run_surrogateescape(
        &[
            "/bin/sh".into(),
            "-c".into(),
            "(/bin/sleep .3; /usr/bin/touch done) >/dev/null 2>&1 & exit 7".into(),
        ],
        Some(&tmp.0),
        &[],
        Duration::from_secs(3),
    );
    assert!(matches!(
        result,
        SurrogateOutcome::Exited { code: Some(7), .. }
    ));
    std::thread::sleep(Duration::from_millis(600));
    assert!(!tmp.0.join("done").exists());
}

#[test]
// fleet_jev_task.py: def _invoke(bin_path, phase, text, timeout, job_id, pre_id=None)
fn analyzer_bytes() {
    use agiw_orchestrator_mcp::python_str::fsdecode;
    let tmp = l18::Temp(urandom::mkdtemp("analyzer-codec-").expect("mkdtemp"));
    let bin = tmp.0.join("fixture.py");
    fs::write(&bin, include_str!("fleet_analyzer_output.pyfragment")).unwrap();
    let env = json::loads_with_message(
        r#"{"PATH":"/bin:\udcff","TMPDIR":"/tmp/\udc80","AGIW_JEV_TASK":"~/fixture-\udcff"}"#,
    )
    .unwrap();
    let mut env = env;
    let mut fake = fsdecode(tmp.0.as_os_str()) + "/fixture-";
    fake.push_codepoint(0xdcff);
    env.set("AGIW_JEV_TASK", V::string(&fake));
    let binary = bin.to_str().unwrap();
    let oracle = l18::oracle(
        include_str!("fleet_analyzer_bytes.pyfragment"),
        &[V::Array(vec![V::string(binary), env.clone()])],
    );
    let mut checked = V::Null;
    let resolved = j::resolve_jev_task_bin_with(None, &env, |path| {
        checked = V::string(path);
        true
    })
    .unwrap();
    let mut run = |request: j::Invocation<'_>| request.run();
    let interpreter = l18::interpreter::python();
    let mut adapter = j::make_analyzers(
        Some(&binary.into()),
        &V::Null,
        interpreter.to_str().unwrap(),
        &env,
        false,
        &mut run,
    );
    let answer = adapter.pre("sample").unwrap();
    let mut fail = |_: j::Invocation<'_>| panic!("invalid text reached runner");
    adapter.run = &mut fail;
    let lone = json::loads_with_message(r#""\ud800""#).unwrap();
    let error = adapter
        .try_invoke("pre", lone.as_pystr().unwrap())
        .unwrap_err();
    assert_eq!(error.code, "UNICODEENCODEERROR");
    let raised = V::string(format!("UnicodeEncodeError: {}", error.message));
    assert_eq!(
        oracle,
        [V::Array(vec![
            answer,
            raised,
            j::child_env(None, false, &env),
            resolved.map_or(V::Null, V::string),
            checked
        ])]
    );
}

#[test]
// fleet_jev_task.py: def _interpret(phase, code, stdout, stderr, text_path)
fn post_conversion_errors() {
    let tmp = l18::Temp(urandom::mkdtemp("post-").unwrap());
    let path = tmp.0.join("input.txt");
    fs::write(&path, "").unwrap();
    let outputs = [
        format!("{}/1 flagged", "０".repeat(4300)),
        format!("0/{} flagged", "1".repeat(4301)),
        format!("{}/1 flagged", "0".repeat(4301)),
        format!("{}0{}\n0/1 flagged", "[".repeat(10010), "]".repeat(10010)),
    ];
    let cases = outputs
        .iter()
        .map(|out| {
            V::Array(vec![
                V::string("analyze"),
                V::string(out),
                V::string(path.to_str().unwrap()),
            ])
        })
        .collect::<Vec<_>>();
    let results = outputs
        .iter()
        .map(|out| {
            let mut run = |_: j::Invocation<'_>| SurrogateOutcome::Exited {
                code: Some(0),
                stdout: out.as_str().into(),
                stderr: "".into(),
            };
            let env = V::Null;
            let mut pair = j::make_analyzers(
                Some(&path.to_str().unwrap().into()),
                &V::Null,
                "python3",
                &env,
                false,
                &mut run,
            );
            agiw_orchestrator_mcp::fleet_repo_patch::analyze(
                Some(&mut |s| pair.post(s)),
                &"x".into(),
                "post",
                "verdict",
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        results,
        l18::oracle(include_str!("fleet_jev_task.pyfragment"), &cases)
    );
}

#[test]
// fleet_jev_task.py: def _timeout_seconds(timeout)
fn timeouts_fit_poll_and_overflow_is_unavailable() {
    let limits = vec![
        V::string("inf"),
        V::Float(1e100),
        V::Integer("9".repeat(500)),
        V::Float(2147483.648),
        V::Float(2147483.647),
    ];
    let values: Vec<_> = limits
        .iter()
        .map(|v| j::timeout_seconds(v, &V::Null))
        .collect();
    assert_eq!(values, [30.0, 30.0, 30.0, 30.0, 2147483.647]);
    let cases = [V::Array(vec![V::string("wait"), V::Array(limits)])];
    let mut run =
        |_: j::Invocation<'_>| SurrogateOutcome::NotStarted(std::io::ErrorKind::InvalidInput);
    let env = V::object(vec![]);
    let mut pair = j::make_analyzers(
        Some(&file!().into()),
        &V::Null,
        "python3",
        &env,
        false,
        &mut run,
    );
    let answer = pair.pre("test").unwrap();
    assert_eq!(
        l18::oracle(include_str!("fleet_jev_task.pyfragment"), &cases),
        [V::Array(vec![
            V::Array(values.into_iter().map(V::Float).collect()),
            answer
        ])]
    );
}
