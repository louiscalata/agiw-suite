pub mod l18;
use agiw_orchestrator_mcp::{
    fleet_jev_task as j,
    json::{self, Value as V},
    posix_path,
    process::Outcome,
    urandom,
};
use std::{fs, os::unix::fs::PermissionsExt};

#[test]
// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
fn expanduser_parity() {
    let (mut seed, n) = l18::fuzz();
    let tmp = l18::Temp(urandom::mkdtemp("resolver-"));
    let home = tmp.0.to_str().unwrap();
    let trailing = format!("{home}///");
    let homes = [Some(home), Some(trailing.as_str()), Some(""), None];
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
    let mut expected = Vec::new();
    let fixed = paths.len() * homes.len();
    for i in 0..fixed + n {
        let (path, home) = if i < fixed {
            (paths[i / homes.len()].to_owned(), homes[i % homes.len()])
        } else {
            let user = ["", "root", "agiw_missing_user_81c52"][l18::next(&mut seed) as usize % 3];
            let slash = "/".repeat(1 + l18::next(&mut seed) as usize % 4);
            let tail = l18::next(&mut seed);
            (
                format!("~{user}{slash}x-{tail:x}/../é"),
                homes[l18::next(&mut seed) as usize % homes.len()],
            )
        };
        let configured = (i % 2 == 0).then_some(path.as_str());
        let mut env = V::object(vec![("AGIW_JEV_TASK", V::string(&path))]);
        if let Some(home) = home {
            env.set("HOME", V::string(home));
        }
        let exists = i % 3 != 1;
        let mut checked = V::Null;
        let resolved = j::resolve_jev_task_bin_with(configured, &env, |p| {
            checked = V::string(p);
            exists
        });
        let expanded = match posix_path::try_expanduser(&path, home) {
            Ok(value) => V::String(value),
            Err(message) => V::Array(vec![V::string("VALUEERROR"), V::string(message)]),
        };
        let result = match resolved {
            Ok(value) => value.map_or(V::Null, V::String),
            Err(e) => V::Array(vec![V::string(e.code), V::String(e.message)]),
        };
        expected.push(V::Array(vec![
            expanded,
            result,
            checked,
            V::string(""),
            V::string(""),
        ]));
        cases.push(V::Array(vec![
            configured.map_or(V::Null, V::string),
            env,
            V::Bool(exists),
        ]));
    }
    let replies = l18::oracle(include_str!("fleet_jev_task_expanduser.pyfragment"), &cases);
    for (i, (want, got)) in expected.iter().zip(replies).enumerate() {
        assert_eq!(want, &got, "case {i}");
    }
}

#[test]
// fleet_jev_task.py: def _interpret(phase, code, stdout, stderr, text_path)
fn analyzers() {
    let (mut seed, n) = l18::fuzz();
    let tmp = l18::Temp(urandom::mkdtemp("analyzer-"));
    let bin = tmp.0.join("fake.PY");
    fs::write(&bin, "").unwrap();
    let binary = bin.to_str().unwrap();
    let mut expected = vec![];
    let mut cases = vec![];
    let s = V::string;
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
    for i in 0..32 + n {
        let r = if i < 32 {
            i
        } else {
            l18::next(&mut seed) as usize
        };
        let phase = if r % 2 == 0 { "pre" } else { "post" };
        let mode = r % 7;
        let code = [0, 0, 0, 1, 2, 3][(r / 2) % 6];
        let out = snippets[r % snippets.len()];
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
            let phase = &argv[2];
            let job = &argv[4];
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
                args.extend(["--pre-id", prior.as_ref().unwrap_or(job)])
            }
            trace.push(V::Array(vec![
                V::Bool(*argv == args),
                V::integer(job.len() as i128),
                V::Float(request.timeout),
                V::String(fs::read_to_string(&file).unwrap()),
                V::integer((fs::metadata(&file).unwrap().permissions().mode() & 0o777).into()),
                V::Bool(file.parent() == Some(request.cwd)),
                V::Bool(request.env == j::child_env(request.cwd.to_str(), false, &env)),
            ]));
            dirs.push(request.cwd.to_path_buf());
            match mode {
                1 => Outcome::TimedOut,
                2 => Outcome::NotStarted(std::io::ErrorKind::NotFound),
                _ => {
                    create(&j::sibling_paths(&file)[mode % 2]);
                    Outcome::Exited {
                        code: Some(code),
                        stdout: out.into(),
                        stderr: err.into(),
                    }
                }
            }
        };
        let mut pair = j::make_analyzers(
            (mode != 0).then_some(binary),
            &timeout,
            "python3",
            &env,
            false,
            &mut run,
        );
        let results = V::Array(vec![pair.pre("projected"), pair.post("review")]);
        expected.push(V::Array(vec![
            j::resolve_jev_task_bin(Some(binary), &env)
                .unwrap()
                .map_or(V::Null, V::String),
            V::Float(j::timeout_seconds(&timeout, &env)),
            j::child_env(Some("work"), true, &env),
            j::child_env(None, false, &env),
            j::json_object(out).unwrap_or(V::Null),
            j::ok_value(phase, out),
            s(j::last_line(out)),
            V::String(j::strip_summary(out)),
            V::Array(paths.iter().map(|p| s(p.to_str().unwrap())).collect()),
            j::sibling_verdict(&path).map_or(V::Null, V::String),
            j::stderr_unavailable(phase, err),
            j::interpret(phase, code, out, err, &path),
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
    let tmp = l18::Temp(urandom::mkdtemp("sibling-"));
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
        actual.push(j::sibling_verdict(&path).map_or(V::Null, V::String));
    }
    assert_eq!(
        actual,
        l18::oracle(include_str!("fleet_jev_task.pyfragment"), &cases)
    );
}
