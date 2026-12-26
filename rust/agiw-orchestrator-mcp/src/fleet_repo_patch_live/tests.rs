use super::*;
use crate::json;
use crate::python_str::fsdecode;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use suite_oracle::Oracle;

const FRAGMENT: &str = include_str!("../../tests/fleet_repo_patch_live.pyfragment");

// fleet_repo_patch.py: def _git_out(args, cwd, tmp, timeout)
fn fixture_git(home: &Path, mode: &str, mut request: GitRequest<'_>) -> Result<Vec<u8>, GitError> {
    assert!(request.cwd.starts_with(home.join("rust-work")));
    assert!(!request.argv.iter().any(|v| v == "push"));
    assert!(request
        .environment
        .iter()
        .any(|(k, v)| k == "GIT_CONFIG_NOSYSTEM" && v == "1"));
    assert!(request
        .environment
        .iter()
        .any(|(k, v)| k == "HOME" && v.as_str().is_some_and(|s| Path::new(s).starts_with(home))));
    if request.argv.iter().any(|arg| arg == "clone") {
        let source = request
            .argv
            .iter()
            .position(|arg| arg == "https://github.com/example/fixture")
            .unwrap();
        request.argv[source] = fsdecode(home.join("source").as_os_str());
        request.argv.insert(
            source,
            "--config=remote.origin.uploadpack=git upload-pack 2>/dev/null".into(),
        );
        request.argv.insert(source, "--no-hardlinks".into());
        if mode == "git_timeout" {
            request.argv = vec![
                fsdecode(suite_oracle::oracle_io::python().as_os_str()),
                "-I".into(),
                "-B".into(),
                "-c".into(),
                FRAGMENT.into(),
                "stall".into(),
            ];
        }
    }
    if request.argv.iter().any(|v| v == "rev-parse") {
        assert_ne!(mode, "revision");
        match mode {
            "encoding" => return Ok(vec![255]),
            "mismatch" => return Ok(vec![b'0'; 40]),
            _ => {}
        }
    }
    if request.argv.iter().any(|v| v == "add") {
        let config = fs::read_to_string(request.cwd.join(".git/config")).unwrap();
        assert!(config.contains("no-push://disabled"));
        assert!(config.contains("allow = never"));
        let hook = request.cwd.join(".git/hooks/pre-push");
        assert_eq!(fs::read_to_string(&hook).unwrap(), "#!/bin/sh\nexit 1\n");
        assert_eq!(hook.metadata().unwrap().permissions().mode() & 0o777, 0o755);
        if mode == "extra" {
            fs::write(request.cwd.join("extra"), []).unwrap();
        }
    }
    for (name, path) in [
        ("GIT_CONFIG_GLOBAL", "global"),
        ("GIT_CONFIG_SYSTEM", "system"),
        ("GIT_CEILING_DIRECTORIES", ""),
    ] {
        request
            .environment
            .push((name.to_owned(), fsdecode(home.join(path).as_os_str())));
    }
    request
        .environment
        .push(("GIT_ALLOW_PROTOCOL".into(), "file".into()));
    git(request)
}

// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
fn compare(oracle: &mut Oracle, mode: &str, reply: &str) {
    let case = Value::object(vec![
        ("mode", Value::string(mode)),
        ("reply", Value::string(reply)),
    ]);
    let info = oracle.ask(&case);
    let home = oracle.home.canonicalize().unwrap();
    let temp = home.join(if mode == "root" {
        "collision"
    } else {
        "rust-work"
    });
    let store = home.join(if mode == "store" {
        "collision"
    } else {
        "rust-reports"
    });
    let mut payload = Value::object(vec![
        ("repo", Value::string("github.com/example/fixture")),
        ("commit", info.get("commit").unwrap().clone()),
        ("task", Value::string("change the first line")),
        (
            "allowlist",
            Value::Array(vec![Value::string("a"), Value::string("dir/b")]),
        ),
        ("max_diff_bytes", Value::integer(262144)),
        (
            "timeout_seconds",
            Value::integer(if matches!(mode, "timeout" | "git_timeout") {
                1
            } else {
                10
            }),
        ),
    ]);
    match mode {
        "bytes" => payload.set("max_diff_bytes", Value::integer(1)),
        "lines" => payload.set("max_changed_lines", Value::integer(1)),
        "skip" => payload.set("jev_analysis", Value::Bool(false)),
        "link" => payload.set("allowlist", Value::Array(vec![Value::string("link")])),
        "local" => payload.set(
            "repo",
            Value::string(fsdecode(home.join("source").as_os_str())),
        ),
        "revision" => payload.set("commit", Value::string("a".repeat(40))),
        "task" => payload.set("task", json::loads_with_message(r#""\ud800""#).unwrap()),
        _ => {}
    }
    let config = Config {
        model_endpoint: info.get("endpoint").unwrap().as_str().unwrap(),
        model: "fixture",
        model_timeout_s: None,
        max_tokens: Some(321),
        disable_thinking: true,
        allow_local_source: false,
        tmp_root: &temp,
        report_store: &store,
    };
    let mut inputs = Vec::new();
    let mut analyzer = |phase: &str, text: &PyStr| {
        inputs.push(Value::string(text));
        let field = match phase {
            "pre" if mode == "unavailable" => return Err("TIMEOUTERROR"),
            "pre" => ("plan", Value::string("change a")),
            "post" => ("verdict", Value::string("PASS")),
            _ => panic!("unexpected phase"),
        };
        Ok(Value::object(vec![("status", Value::string("ok")), field]))
    };
    let result = if mode == "local" {
        execute_job(&payload, config, None)
    } else {
        let callback: Option<&mut Analyzer<'_>> = if mode == "none" {
            None
        } else {
            Some(&mut analyzer)
        };
        execute(&payload, config, callback, |req| {
            fixture_git(&home, mode, req)
        })
    };
    assert!(!temp.is_dir() || temp.read_dir().unwrap().next().is_none());
    let mut id = Value::Null;
    let actual = match result {
        Ok(mut result) => {
            id = result.get("report").unwrap().get("runId").unwrap().clone();
            let path = store.join(format!("repo-patch-{}.json", id.as_str().unwrap()));
            assert_eq!(
                result.get("reportPath"),
                Some(&Value::string(fsdecode(path.as_os_str())))
            );
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            let bytes = fs::read_to_string(&path).unwrap();
            result.set(
                "reportPath",
                Value::string(fsdecode(path.file_name().unwrap())),
            );
            Value::Array(vec![result, Value::string(bytes), Value::Array(inputs)])
        }
        Err(e) => Value::Array(vec![Value::string(e.code), Value::string(e.message)]),
    };
    let expected = oracle.ask(&Value::object(vec![("payload", payload), ("id", id)]));
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
        json::dumps(&expected, json::DUMPS_COMPACT_SORTED),
        "{mode}"
    );
}

#[test]
// fleet_repo_patch.py: def _clone(spec, tmp)
fn missing_revision() {
    let mut oracle = Oracle::new(&format!("revision_only = True\n{FRAGMENT}"));
    compare(&mut oracle, "revision", "");
}

#[test]
// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
fn checkout_chat_and_reports() {
    let mut oracle = Oracle::new(FRAGMENT);
    let edit = "a\n<<<<<<< SEARCH\nold\n=======\nnew\n>>>>>>> REPLACE";
    for mode in [
        "endpoint",
        "extra",
        "mismatch",
        "local",
        "root",
        "store",
        "revision",
        "encoding",
        "task",
        "link",
        "bytes",
        "lines",
        "skip",
        "chunked",
        "retry",
        "redirect",
        "http",
        "large",
        "timeout",
        "git_timeout",
        "none",
        "unavailable",
    ] {
        compare(&mut oracle, mode, edit);
    }
    for reply in [
        r#"{"files":{"a":null,"dir/b":"created"}}"#,
        r#"{"files":{"other":"new"}}"#,
        r#"{"files":{"a":"\ud800"}}"#,
        r#"{"files":{}}"#,
    ] {
        compare(&mut oracle, "files", reply);
    }
    let (mut rng, count) = suite_oracle::corpus(4);
    for _ in 0..count {
        let mut text = String::new();
        for _ in 0..=rng.below(30) {
            text.push_str(rng.choice(&["a", " ", "ß", "🚀", "\n", "x", "\t"]));
        }
        compare(&mut oracle, "seeded", &edit.replace("new", &text));
    }
}

#[test]
// fleet_repo_patch.py: def _chat_reply(opener, endpoint, prompt, timeout, last)
fn redirect_schemes() {
    let mut oracle = Oracle::new(include_str!(
        "../../tests/fleet_repo_patch_redirect.pyfragment"
    ));
    let mut observed = Vec::new();
    let mut expected = Vec::new();
    for headers in [
        vec![("Location", "about:blank")],
        vec![("URI", "data:text/plain,foo")],
        vec![("URI", "/ok"), ("Location", "FILE:/denied")],
        vec![("Location", "/relative")],
        vec![("Location", "https://example.invalid")],
        vec![("Location", "ftp://example.invalid")],
        vec![],
    ] {
        let case = headers
            .iter()
            .map(|&(k, v)| Value::Array(vec![Value::string(k), Value::string(v)]))
            .collect();
        expected.push(oracle.ask(&Value::Array(case)));
        let fields = headers
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect::<Vec<_>>();
        observed.push(if refused_redirect(302, &fields) {
            Value::string("redirect")
        } else {
            Value::integer(302)
        });
    }
    assert_eq!(observed, expected);
}
