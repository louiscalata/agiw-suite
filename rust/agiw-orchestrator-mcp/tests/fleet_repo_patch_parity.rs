pub mod l18;
use agiw_orchestrator_mcp::fleet_repo_patch as patch;
use agiw_orchestrator_mcp::json::{self, Value as V};
use agiw_orchestrator_mcp::python_str::fsdecode;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::cell::RefCell;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;

const ORACLE: &str = include_str!("fleet_repo_patch.pyfragment");

// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
fn surrogate() -> String {
    let V::String(s) = json::loads_with_message(r#""\udc80""#).unwrap() else {
        panic!("surrogate fixture")
    };
    s
}

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
fn n(v: usize) -> V {
    V::integer(v as i128)
}

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
fn strings(v: &[String]) -> V {
    V::Array(v.iter().cloned().map(V::String).collect())
}

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
fn spec(task: &str) -> V {
    V::object(vec![
        ("repo", V::string("github.com/example/fixture.git (PUBLIC)")),
        (
            "allowlist",
            V::Array(vec![V::string("a"), V::string("dir/b")]),
        ),
        ("task", V::unicode(task)),
        ("max_diff_bytes", n(65536)),
        ("commit", V::String("A".repeat(40))),
    ])
}

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
fn refused(message: &str) -> V {
    wire(patch::refusal(message))
}

// fleet_repo_patch.py: def _ref(code)
fn wire(error: agiw_orchestrator_mcp::fleet_state::FleetError) -> V {
    V::Array(vec![
        V::string(error.code),
        V::String(error.message),
        V::Null,
    ])
}

// fleet_repo_patch.py: def parse_edits(text, allowlist=None)
fn edit_error(error: patch::EditRefused) -> V {
    V::Array(vec![
        V::string(error.wire_code()),
        V::string(error.code),
        error.reason.map_or(V::Null, V::string),
    ])
}

// fleet_repo_patch.py: def run(spec, patcher, *, allow_local_source=False, tmp_root=None, jev_pre=None, jev_post=None)
fn compare(cases: &[V], actual: Vec<Vec<V>>) {
    for (i, (expected, observed)) in l18::oracle(ORACLE, cases)
        .into_iter()
        .zip(actual)
        .enumerate()
    {
        let V::Array(expected) = expected else {
            panic!("oracle tuple")
        };
        assert_eq!(expected.len(), observed.len());
        for (index, (a, b)) in expected.iter().zip(&observed).enumerate() {
            assert_eq!(a, b, "case {i} function {index}");
        }
    }
}

#[test]
// fleet_repo_patch.py: def parse_edits(text, allowlist=None)
fn edit_blocks_and_replacements() {
    let (mut seed, count) = l18::fuzz();
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    for (i, fixed) in (0..count)
        .map(|i| (i, false))
        .chain((0..19).map(|i| (i, true)))
    {
        let mut choose = |choices: &[&str]| {
            let at = if fixed {
                0
            } else {
                l18::next(&mut seed) as usize % choices.len()
            };
            choices[at].to_owned()
        };
        let source = choose(&[
            "old\n",
            "old\r\n",
            "old\nold\n",
            "  old  \n",
            "a old b",
            "new",
            "α β 🥑",
            "old\rline",
            "",
        ]);
        let search = choose(&[
            "old", "old", "\nold\n", "  old", "", "old\r\n", "β", "a", "  ",
        ]);
        let replacement = choose(&["new", "", "old", "other\ntext", "α β", "🥑"]);
        let (source, search, replacement) = match (fixed, i) {
            (true, 15) => (source, "x".repeat(599) + &surrogate() + "end", replacement),
            (true, 16) => (format!("a{}b", surrogate()), "\u{d7ff}".into(), replacement),
            (true, 17) => (
                format!("a{}b", surrogate()),
                "\u{10fc80}".into(),
                replacement,
            ),
            (true, 18) => ("a\u{d7ff}b".into(), "b".into(), "\u{10f800}".into()),
            _ => (source, search, replacement),
        };
        let path = choose(&[
            "a",
            "a",
            "a",
            "dir/b",
            "**file: a**",
            "### Path: a",
            "<path>",
            "greeting.txt",
            "  ",
        ]);
        let allow = if i % 2 == 0 {
            vec!["a".to_owned()]
        } else {
            vec!["a".to_owned(), "dir/b".to_owned()]
        };
        let block =
            format!("{path}\n<<<<<<< SEARCH\n{search}\n=======\n{replacement}\n>>>>>>> REPLACE");
        let value = match i % 15 {
            _ if fixed && i >= 15 => block,
            0 => "".to_owned(),
            1 => "not an edit".to_owned(),
            2 => format!("<think hidden>run</think>\n\x60\x60\x60txt\n{block}\n\x60\x60\x60"),
            3 => block.replace('\n', "\r\n"),
            4 => format!("{block}\n{block}"),
            5 => block.replace("<<<<<<< SEARCH", "<<<<<search"),
            6 => block.replace(">>>>>>> REPLACE", ""),
            7 => "{\"files\":{\"a\":\"new\\n\"}}".to_owned(),
            8 => "[]".to_owned(),
            9 => format!("<think>{block}"),
            10 => block.replace("=======", "<<<<<<< SEARCH"),
            11 => block.split_once('\n').unwrap().1.to_owned(),
            _ => block,
        };
        let input = V::unicode(&value);
        let files = V::object(vec![("a", V::unicode(&source))]);
        let result = V::object(vec![(&path, V::unicode(&replacement))]);
        let edits = [(path.clone(), search.clone(), replacement.clone())];
        let parsed = patch::parse_edits(&input, &allow)
            .map(|edits| {
                V::Array(
                    edits
                        .into_iter()
                        .map(|(p, a, b)| strings(&[p, a, b]))
                        .collect(),
                )
            })
            .unwrap_or_else(edit_error);
        actual.push(vec![
            patch::clean_edit_text(&input)
                .map(V::String)
                .unwrap_or_else(edit_error),
            patch::legacy_json_files(&input)
                .map(|v| v.unwrap_or(V::Null))
                .unwrap_or_else(edit_error),
            patch::edit_path(&path).map_or(V::Null, V::string),
            parsed,
            patch::replace_once_unicode(&source, &search, &replacement)
                .map(V::String)
                .unwrap_or_else(edit_error),
            patch::apply_edits(&files, &edits, &allow).unwrap_or_else(edit_error),
            V::String(patch::normalize_edit_text(&value)),
            n(patch::noop_file_count(&files, &result)),
            n(patch::noop_edit_count(&files, &edits, &result)),
            patch::match_line_endings(&V::unicode(&source), &V::unicode(&replacement)),
            patch::misdirected(&edits, &allow).map_or(V::Null, V::string),
            V::String(patch::retry_note(
                "NOOP_EDITS",
                &allow,
                &[search.clone(), replacement.clone()],
            )),
        ]);
        cases.push(V::Array(vec![
            V::string("editing"),
            input,
            V::String(source),
            V::String(search),
            V::String(replacement),
            V::String(path),
            strings(&allow),
        ]));
    }
    compare(&cases, actual);
}

// fleet_repo_patch.py: def _select_windows(content, task)
fn windows(values: Vec<patch::Window>) -> V {
    V::Array(
        values
            .into_iter()
            .map(|(a, b)| V::Array(vec![n(a), n(b)]))
            .collect(),
    )
}

// fleet_repo_patch.py: def _line_index(lines)
fn integers(values: Vec<usize>) -> V {
    V::Array(values.into_iter().map(n).collect())
}

#[test]
// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
fn specs_advice_and_excerpts() {
    let (mut seed, count) = l18::fuzz();
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    for (i, fixed) in (0..count)
        .map(|i| (i, false))
        .chain((0..20).map(|i| (i, true)))
    {
        let active = i % 4 != 3;
        let task = [
            "fix colours in path/doc.md",
            "license files",
            "Foo_BAR and examples/a.json",
            "make this behaviour correct",
            "the",
            "",
        ][if fixed {
            i % 6
        } else {
            l18::next(&mut seed) as usize % 6
        }];
        let boundary = fixed && i >= 16;
        let long_task = if boundary {
            " ".repeat(if i == 16 { 7998 } else { 7999 }) + &surrogate()
        } else {
            String::new()
        };
        let task = if boundary { long_task.as_str() } else { task };
        let mut payload = spec(task);
        match i % 16 {
            _ if boundary => {}
            0 => payload.set("repo", V::string("https://github.com/user/name?x")),
            1 => payload.set("repo", V::string("https://GITHUB.COM///example/abc///")),
            2 => payload.set(
                "allowlist",
                V::Array(vec![
                    V::string("./a"),
                    V::string("a"),
                    V::string("foo//bar"),
                ]),
            ),
            3 => payload.set("allowlist", V::Array(vec![V::string(".Git. /x")])),
            4 => payload.set("allowlist", V::Array(vec![V::string("../etc")])),
            5 => payload.set("commit", V::string("bad")),
            6 => payload.set("max_diff_bytes", V::Bool(true)),
            7 => payload.set("timeout_seconds", n(901)),
            8 => payload.set("max_changed_lines", n(0)),
            9 => payload.set("jev_analysis", n(1)),
            10 => payload.set("allowlist", V::Null),
            11 => payload.set("repo", V::Null),
            13 => payload.set("repo", V::string("https://[::/x/y")),
            12 => payload.set("repo", V::string("http://github.com/example/abc")),
            _ => {}
        }
        let body = match i % 10 {
            _ if boundary => match i {
                16 => "x".repeat(3987) + &surrogate() + &"z".repeat(13),
                17 => "a".repeat(5999) + &surrogate() + "middle" + &surrogate() + &"z".repeat(5999),
                18 => surrogate().repeat(16000) + "\n",
                _ => "x".repeat(15999) + &surrogate(),
            },
            0 => format!(
                "{}# Licence\nA color example.\n## Behaviour\n{}\n# Section\n{}",
                "a regular plain line\n".repeat(800),
                "β".repeat(400),
                "trailing content\n".repeat(60)
            ),
            1 => format!("{}{}", "head\n".repeat(15), "behaviour ".repeat(1800)),
            2 => String::new(),
            3 => "αβγ\n".repeat(1002),
            _ => format!(
                "# heading\r\n   ## license\n\x60\x60\x60\n{}\n  colour\nFINAL\n",
                " this behaviour supports licences\r\n".repeat(if fixed {
                    i % 10
                } else {
                    l18::next(&mut seed) as usize % 10
                })
            ),
        };
        let long_diff;
        let diff = if boundary {
            long_diff = format!("+{}{}\n-a\n", " ".repeat(4094), surrogate());
            &long_diff
        } else if active {
            "--- a\n+++ b\n@@ -1 +1 @@\n+++ example\n-x\n+a\n"
        } else {
            "diff --git a b\n--- a\n+++ b\n"
        };
        let reply = match i % 7 {
            _ if boundary => V::object(vec![
                ("status", V::string("ok")),
                ("plan", V::unicode(&body)),
                ("verdict", V::String("p".repeat(63) + &surrogate())),
            ]),
            0 => V::string("timeout"),
            1 => V::string("error"),
            2 => V::object(vec![
                ("status", V::string("unavailable")),
                ("stage", V::string(" pending ")),
                ("errorCode", V::Null),
            ]),
            3 => V::Null,
            4 => V::object(vec![
                ("status", V::string("ok")),
                ("plan", V::String("é".repeat(4020))),
                ("verdict", V::string("!bad")),
            ]),
            _ => V::object(vec![
                ("status", V::string("ok")),
                ("plan", V::string(" plan ")),
                ("verdict", V::string(" PASS ")),
            ]),
        };
        let mut seen = vec![];
        let mut advise = |input: &str| {
            seen.push(V::unicode(input));
            match &reply {
                V::String(s) if s == "timeout" => Err("TIMEOUTERROR"),
                V::String(_) => Err("VALUEERROR"),
                _ => Ok(reply.clone()),
            }
        };
        let mut analyze = |phase: &str, key: &str| {
            patch::analyze(
                if active { Some(&mut advise) } else { None },
                &body,
                phase,
                key,
            )
        };
        let lines = agiw_orchestrator_mcp::python_str::splitlines(&body);
        let (prefix, levels, above) = patch::line_index(&lines);
        let prompt = patch::user_prompt(
            &V::object(vec![("a", V::unicode(&body))]),
            task,
            &["a".into(), "b".into()],
            Some(&body),
        );
        let limits = patch::parse_diff_limits(diff, Some(1), None).map_or_else(
            |e| {
                V::Array(vec![
                    V::string(patch::DiffRefused::WIRE_CODE),
                    V::string(e.code),
                    V::Null,
                    n(e.diff_bytes),
                    n(e.changed_lines),
                    e.excerpt.map_or(V::Null, V::String),
                ])
            },
            |()| V::Null,
        );
        let environment = patch::env(
            Path::new("isolated"),
            active,
            &[
                ("PATH".to_owned(), String::new()),
                ("COMSPEC".to_owned(), "command".to_owned()),
            ],
        );
        actual.push(vec![
            patch::normalize_repo(payload.get("repo").unwrap(), false)
                .map(V::String)
                .unwrap_or_else(refused),
            patch::validate_allowlist(payload.get("allowlist").unwrap())
                .map(|p| strings(&p))
                .unwrap_or_else(refused),
            patch::validate_spec_detailed(&payload, false).unwrap_or_else(wire),
            patch::pending_analysis(active, "pre"),
            V::String(patch::bound_plan(&body)),
            analyze("pre", "plan"),
            analyze("post", "verdict"),
            V::Array(seen),
            n(patch::changed_line_count(diff)),
            limits,
            V::Array(
                patch::task_keywords(task)
                    .into_iter()
                    .map(V::String)
                    .collect(),
            ),
            V::Array(vec![integers(prefix), integers(levels), integers(above)]),
            V::Array(
                patch::keyword_scores(&lines, task)
                    .into_iter()
                    .map(V::Float)
                    .collect(),
            ),
            windows(patch::select_windows(&body, task)),
            V::String(patch::fence_for(&body)),
            patch::file_excerpt(&body, task).map_or(V::Null, |(lines, ranges)| {
                V::Array(vec![
                    V::Array(lines.into_iter().map(V::unicode).collect()),
                    windows(ranges),
                ])
            }),
            n(patch::estimate_max_tokens(task, prompt.visible)),
            V::String(prompt.user),
            prompt.excerpts,
            prompt.file_chars,
            V::Object(
                environment
                    .into_iter()
                    .map(|(k, v)| (k, V::String(v)))
                    .collect(),
            ),
        ]);
        cases.push(V::Array(vec![
            V::string("planning"),
            payload,
            V::String(body),
            reply,
            V::unicode(diff),
            V::Bool(active),
        ]));
    }
    compare(&cases, actual);
}

// fleet_repo_patch.py: def _git_out(args, cwd, tmp, timeout)
fn git_fixture(
    mode: &str,
    content: &[u8],
    diff: &str,
    request: patch::GitRequest<'_>,
    commands: &mut Vec<V>,
    staged: &mut Vec<V>,
) -> Result<Vec<u8>, patch::GitError> {
    use patch::GitError;
    let args = &request.argv[11..];
    let cwd = request.cwd;
    let tmp = if args[0] == "clone" {
        cwd
    } else {
        cwd.parent().unwrap()
    };
    let home = tmp.join("home");
    assert!(request
        .environment
        .contains(&("HOME".to_owned(), home.to_str().unwrap().to_owned())));
    commands.push(V::Array(vec![
        V::Array(
            request
                .argv
                .iter()
                .map(|s| V::String(s.replace(tmp.to_str().unwrap(), "<tmp>")))
                .collect(),
        ),
        n(request.timeout),
    ]));
    match args[0].as_str() {
        "clone" => {
            match mode {
                "git" => {
                    return Err(GitError::Exit(
                        b"denied https://example@invalid.invalid/repo".to_vec(),
                    ))
                }
                "timeout" => return Err(GitError::Timeout(b"timeout".to_vec())),
                "io" => return Err(GitError::Io),
                _ => {}
            }
            fs::create_dir_all(tmp.join("repo/.git")).unwrap();
            let path = tmp.join("repo/a");
            if mode == "symlink" {
                symlink(home, path).unwrap();
            } else {
                fs::write(path, content).unwrap();
            }
        }
        "-c" if mode == "checkout" => return Err(GitError::Exit(b"bad commit".to_vec())),
        "rev-parse" => {
            return Ok(if mode == "commit" {
                b"bad".to_vec()
            } else {
                vec![b'A'; 40]
            })
        }
        "add" if mode == "raw" => staged.push(byte_list(&fs::read(cwd.join("a")).unwrap())),
        "add" => {
            for path in ["a", "dir/b"] {
                staged.push(fs::read_to_string(cwd.join(path)).map_or(V::Null, V::String));
            }
        }
        "diff" if args[2] == "--name-only" => {
            return Ok(if mode == "wrong" {
                b"other\0".to_vec()
            } else if diff.is_empty() {
                vec![]
            } else {
                b"a\0".to_vec()
            })
        }
        "diff" => return Ok(diff.as_bytes().to_vec()),
        _ => {}
    }
    Ok(vec![])
}

// fleet_repo_patch.py: def _chat_reply(opener, endpoint, prompt, timeout, last)
fn choice(content: &str, finish: &str) -> V {
    V::object(vec![
        ("message", V::object(vec![("content", V::unicode(content))])),
        ("finish_reason", V::string(finish)),
    ])
}

#[test]
// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
fn stored_reports_and_callbacks() {
    let (mut seed, count) = l18::fuzz();
    let temp = l18::Temp(mkdtemp("patch-jobs-"));
    let tmp = temp.0.join("checkouts");
    let store = temp.0.join("reports");
    let mut cases = vec![];
    let mut actual = vec![];
    let modes = [
        "ok",
        "git",
        "timeout",
        "io",
        "checkout",
        "commit",
        "symlink",
        "wrong",
        "http",
        "late",
        "envelope",
        "large",
        "json",
        "delete",
        "malformed",
        "missing",
        "off",
        "repeat",
        "example",
        "noop",
        "empty",
        "lines",
        "bytes",
        "create",
        "retry",
        "huge",
        "excerpt",
        "ambiguous",
        "custom",
        "disabled",
        "mixed",
    ];
    let good = "a\n<<<<<<< SEARCH\nold\n=======\nnew\n>>>>>>> REPLACE";
    for (mode, fixed) in (0..count)
        .map(|i| (modes[i % modes.len()], false))
        .chain(modes.map(|mode| (mode, true)))
        .chain([("surrogate", true)])
    {
        let mut payload = spec("fix colour and license");
        if mode == "surrogate" {
            payload.set("task", V::String(surrogate()));
        }
        if mode == "lines" {
            payload.set("max_changed_lines", n(1));
        }
        if mode == "bytes" {
            payload.set("max_diff_bytes", n(1));
        }
        if mode == "disabled" {
            payload.set("jev_analysis", V::Bool(false));
        }
        let content = match mode {
            "huge" => "x".repeat(65537),
            "excerpt" => format!(
                "old\n{}# License\n{}",
                "common line\n".repeat(1350),
                "plain\n".repeat(58)
            ),
            "ambiguous" => "old\nold\n".to_owned(),
            _ => {
                if fixed || l18::next(&mut seed).is_multiple_of(2) {
                    "old\r\n".into()
                } else {
                    "old\n".into()
                }
            }
        };
        let lone = surrogate();
        let first=match mode{
            "surrogate"=>lone.as_str(),
            "json"=>r#"{"files":{"a":"changed\n"}}"#,
            "delete"=>r#"{"files":{"a":null}}"#,
            "malformed"=>"a\n<<<<<<< SEARCH\nbroken",
            "missing"=>"a\n<<<<<<< SEARCH\nmissing\n=======\nnew\n>>>>>>> REPLACE",
            "off"|"repeat"=>"x\n<<<<<<< SEARCH\nmissing\n=======\nnew\n>>>>>>> REPLACE",
            "example"=>"notes.md\n<<<<<<< SEARCH\nmissing\n=======\nnew\n>>>>>>> REPLACE",
            "noop"|"empty"=>"a\n<<<<<<< SEARCH\nold\n=======\nold\n>>>>>>> REPLACE",
            "create"=>"dir/b\n<<<<<<< SEARCH\n=======\ncreated\n>>>>>>> REPLACE",
            "retry"=>"partial reply",
            "custom"=>r#"{"files":{"a":1}}"#,
            "mixed"=>"a\n<<<<<<< SEARCH\nold\n=======\nnew\n>>>>>>> REPLACE\nx\n<<<<<<< SEARCH\n=======\nignored\n>>>>>>> REPLACE",
            _=>good
        };
        let second = if matches!(mode, "repeat" | "empty") {
            first
        } else {
            good
        };
        let replies = [
            choice(first, if mode == "retry" { "length" } else { "stop" }),
            choice(second, "stop"),
        ];
        let diff = if mode == "empty" {
            ""
        } else {
            "--- a\n+++ b\n@@\n-old\n+new\n"
        };
        let mut requests = vec![];
        let mut commands = vec![];
        let mut staged = vec![];
        let analysis = RefCell::new(vec![]);
        let mut before = |value: &str| {
            analysis.borrow_mut().push(V::unicode(value));
            Ok(V::object(vec![
                ("status", V::string("ok")),
                ("plan", V::string("update a")),
            ]))
        };
        let mut after = |value: &str| {
            analysis.borrow_mut().push(V::unicode(value));
            Ok(V::object(vec![
                ("status", V::string("ok")),
                ("verdict", V::string("PASS")),
            ]))
        };
        let mut git = |request: patch::GitRequest<'_>| {
            git_fixture(
                mode,
                content.as_bytes(),
                diff,
                request,
                &mut commands,
                &mut staged,
            )
        };
        let mut opener = |url: &str, body: &[u8], timeout: usize| {
            requests.push(V::Array(vec![
                V::string(url),
                V::string(std::str::from_utf8(body).unwrap()),
                n(timeout),
            ]));
            match mode {
                "http" => Err(patch::ChatError::Http(502)),
                "late" => Err(patch::ChatError::Timeout),
                "envelope" => Ok(b"{}".to_vec()),
                "large" => Ok(vec![b' '; 1024 * 1024 + 1]),
                _ => Ok(json::dumps(
                    &V::object(vec![(
                        "choices",
                        V::Array(vec![replies[requests.len() - 1].clone()]),
                    )]),
                    json::DUMPS_COMPACT,
                )
                .into_bytes()),
            }
        };
        let tokens = match if fixed { 3 } else { l18::next(&mut seed) % 4 } {
            0 => None,
            1 => Some(2),
            2 => Some(4097),
            _ => Some(256),
        };
        let thinking = !fixed && l18::next(&mut seed).is_multiple_of(2);
        let chat = patch::Chat {
            endpoint: "http://127.0.0.1:1/v1/chat/completions",
            model: "fixture",
            timeout: 0,
            max_tokens: tokens,
            disable_thinking: thinking,
            opener: &mut opener,
        };
        let mut execution = patch::Execution {
            git: &mut git,
            tmp_root: &tmp,
            allow_local_source: false,
            jev_pre: Some(&mut before),
            jev_post: Some(&mut after),
        };
        let mut result = patch::execute_job(
            &payload,
            patch::PatchSource::Chat(chat),
            &mut execution,
            &store,
        )
        .unwrap();
        assert_eq!(tmp.read_dir().unwrap().count(), 0);
        let id = result.get("report").unwrap().get("runId").unwrap().clone();
        let Some(V::String(path)) = result.get("reportPath") else {
            panic!("report path")
        };
        let path = std::path::PathBuf::from(path);
        result.set(
            "reportPath",
            V::string(path.file_name().unwrap().to_str().unwrap()),
        );
        let data = fs::read_to_string(&path).unwrap();
        let permissions = path.metadata().unwrap().permissions().mode() & 0o777;
        actual.push(vec![
            result,
            V::String(data),
            n(permissions as usize),
            V::Array(commands),
            V::Array(requests),
            V::Array(staged),
            V::Array(analysis.into_inner()),
        ]);
        cases.push(V::Array(vec![
            V::string("workflow"),
            payload,
            V::string(mode),
            V::String(content),
            V::Array(Vec::from(replies)),
            V::string(diff),
            id,
            tokens.map_or(V::Null, |v| V::integer(v as i128)),
            V::Bool(thinking),
        ]));
    }
    compare(&cases, actual);
}

#[test]
// fleet_repo_patch.py: def _is_git_repo(path)
fn local_source() {
    let temp = l18::Temp(mkdtemp("patch-repo-"));
    let root = temp.0.canonicalize().expect("local root");
    let dir = root.join("fixture");
    let git = dir.join(".git");
    fs::create_dir_all(git.join("objects")).unwrap();
    fs::create_dir(git.join("refs")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let mut cases = Vec::new();
    let mut observed = Vec::new();
    for path in [&dir, &root, &root.join("absent")] {
        let repo = V::string(path.to_str().unwrap());
        let allowed = patch::normalize_repo(&repo, true);
        assert_eq!(allowed.is_ok(), path == &dir);
        let denied = patch::normalize_repo(&repo, false);
        cases.push(V::Array(vec![V::string("local"), repo]));
        observed.push(vec![
            allowed.map_or_else(refused, V::String),
            denied.map_or_else(refused, V::String),
        ]);
    }
    compare(&cases, observed);
}

// fleet_repo_patch.py: def _apply(workdir, allowlist, out)
fn byte_list(bytes: &[u8]) -> V {
    V::Array(bytes.iter().map(|&b| n(b.into())).collect())
}

#[test]
// fleet_repo_patch.py: def run(spec, patcher, *, allow_local_source=False, tmp_root=None, jev_pre=None, jev_post=None)
fn raw_files_and_patcher_failures() {
    let (mut seed, count) = l18::fuzz();
    let temp = l18::Temp(mkdtemp("patch-files-"));
    let mut payload = spec("append x");
    payload.set("jev_analysis", V::Bool(false));
    let mut cases = vec![];
    let mut actual = vec![];
    let fixed = [
        b"\0ff".to_vec(),
        b"\xff".to_vec(),
        b"\0FF\0\x80\x81\0ff".to_vec(),
        b"\r\n\xc3\xa9\xe2\x82".to_vec(),
        b"\xed\xb2\x80\0\0aa".to_vec(),
        "\u{fdd0}\u{e0ff}\u{fdd0}\u{fdd0}🦀".as_bytes().to_vec(),
        ('\u{e000}'..='\u{e0ff}').collect::<String>().into_bytes(),
        (0..=255).collect(),
        vec![],
    ];
    let random = (0..count).map(|_| {
        let len = l18::next(&mut seed) as usize % 512;
        (0..len)
            .map(|_| l18::next(&mut seed) as u8)
            .collect::<Vec<_>>()
    });
    for (mode, bytes) in fixed
        .into_iter()
        .chain(random)
        .map(|b| ("append", b))
        .chain([
            ("edit", b"\0ff\xff\r\nold\r\n".to_vec()),
            ("edit", b"\0ff\nold\n".to_vec()),
            (
                "edit",
                "\u{e000}\u{e001}\u{e0ff}\nold\n".as_bytes().to_vec(),
            ),
            ("escape", b"\x80\nold\n".to_vec()),
            ("exception", vec![]),
            ("refused", vec![]),
        ])
    {
        payload.set("jev_analysis", V::Bool(mode == "edit"));
        let mut staged = vec![];
        let mut git = |req: patch::GitRequest<'_>| {
            git_fixture("raw", &bytes, "diff", req, &mut vec![], &mut staged)
        };
        let mut execution = patch::Execution {
            git: &mut git,
            tmp_root: &temp.0,
            allow_local_source: false,
            jev_pre: None,
            jev_post: None,
        };
        let mut patcher = |req: patch::PatchRequest<'_>, diagnostics: &mut patch::Diagnostics| {
            diagnostics.last = Some(V::object(vec![("edits", n(1))]));
            match mode {
                "exception" => Err(patch::PatchError::Exception),
                "refused" => Err(patch::PatchError::Refused("CUSTOM")),
                _ => {
                    let [(name, content)] = req.files else {
                        panic!("fixture file")
                    };
                    assert_eq!(content, &bytes);
                    let mut updated = content.clone();
                    updated.push(b'x');
                    Ok(vec![(
                        name.clone(),
                        V::String(fsdecode(OsStr::from_bytes(&updated))),
                    )])
                }
            }
        };
        let result = if matches!(mode, "edit" | "escape") {
            let mut opener = |_: &str, _: &[u8], _: usize| {
                let escaped = format!(r#"{{"files":{{"a":"{}new"}}}}"#, surrogate());
                let reply = choice(
                    if mode == "escape" {
                        &escaped
                    } else {
                        "a\n<<<<<<< SEARCH\nold\n=======\nnew\n>>>>>>> REPLACE"
                    },
                    "stop",
                );
                Ok(json::dumps(
                    &V::object(vec![("choices", V::Array(vec![reply]))]),
                    json::DUMPS_COMPACT,
                )
                .into_bytes())
            };
            let mut chat = patch::chat_patcher(patch::Chat {
                endpoint: "http://127.0.0.1:1/v1/chat/completions",
                model: "fixture",
                timeout: 1,
                max_tokens: None,
                disable_thinking: false,
                opener: &mut opener,
            })
            .unwrap();
            patch::run(&payload, &mut chat, &mut execution)
        } else {
            patch::run(&payload, &mut patcher, &mut execution)
        }
        .unwrap();
        assert_eq!(temp.0.read_dir().unwrap().count(), 0);
        cases.push(V::Array(vec![
            V::string("raw"),
            payload.clone(),
            V::string(mode),
            byte_list(&bytes),
        ]));
        actual.push(vec![result, V::Array(staged)]);
    }
    compare(&cases, actual);
}

const BYTE_ORACLE: &str = include_str!("fleet_repo_patch_bytes.pyfragment");

// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
fn byte_checkout(
    temp: &Path,
    payload: V,
    content: &[u8],
    reply: impl AsRef<[u8]>,
    diff: &[u8],
) -> (V, V) {
    let root = temp.join("checkouts");
    let mirror = temp.join("mirror");
    let mut staged = vec![];
    let mut git = |request: patch::GitRequest<'_>| {
        if request.argv.iter().any(|arg| arg == "--binary") {
            return Ok(diff.to_vec());
        }
        let path = request.cwd.join("repo/a");
        let clone = request.argv[11] == "clone";
        let output = git_fixture("raw", content, "diff", request, &mut vec![], &mut staged)?;
        if clone {
            if matches!(payload.get("allowlist"), Some(V::Array(paths)) if paths.contains(&V::string("aux\r\nb")))
            {
                fs::write(path.with_file_name("aux\r\nb"), b"\xffaux\r\n").unwrap();
            }
            fs::hard_link(path, &mirror).unwrap();
        }
        Ok(output)
    };
    let reply = V::object(vec![
        (
            "message",
            V::object(vec![(
                "content",
                V::String(fsdecode(OsStr::from_bytes(reply.as_ref()))),
            )]),
        ),
        ("finish_reason", V::string("stop")),
    ]);
    let mut bodies = vec![];
    let mut opener = |_: &str, body: &[u8], _: usize| {
        bodies.push(V::string(std::str::from_utf8(body).unwrap()));
        Ok(json::dumps(
            &V::object(vec![("choices", V::Array(vec![reply.clone()]))]),
            json::DUMPS_COMPACT,
        )
        .into_bytes())
    };
    let analysis = RefCell::new(vec![]);
    let record = |input: &str, name: &str, value: &str| {
        analysis.borrow_mut().push(V::Array(
            json::text::codepoints(input)
                .map(|c| V::integer(c.into()))
                .collect(),
        ));
        Ok(V::object(vec![
            ("status", V::string("ok")),
            (name, V::string(value)),
        ]))
    };
    let mut before = |input: &str| record(input, "plan", "update a");
    let mut after = |input: &str| record(input, "verdict", "PASS");
    let mut execution = patch::Execution {
        git: &mut git,
        tmp_root: &root,
        allow_local_source: false,
        jev_pre: Some(&mut before),
        jev_post: Some(&mut after),
    };
    let chat = patch::Chat {
        endpoint: "http://127.0.0.1:1/v1/chat/completions",
        model: "fixture",
        timeout: 0,
        max_tokens: None,
        disable_thinking: false,
        opener: &mut opener,
    };
    let mut result = patch::execute_job(
        &payload,
        patch::PatchSource::Chat(chat),
        &mut execution,
        &temp.join("reports"),
    )
    .unwrap();
    assert_eq!(root.read_dir().unwrap().count(), 0);
    let id = result.get("report").unwrap().get("runId").unwrap().clone();
    let Some(V::String(path)) = result.get("reportPath") else {
        panic!("report path")
    };
    let path = std::path::PathBuf::from(path);
    result.set(
        "reportPath",
        V::string(path.file_name().unwrap().to_str().unwrap()),
    );
    let written = fs::read(&mirror).unwrap();
    fs::remove_file(mirror).unwrap();
    let observed = V::Array(vec![
        result,
        V::String(fs::read_to_string(path).unwrap()),
        V::Array(bodies),
        V::Array(analysis.into_inner()),
        V::Array(staged),
        byte_list(&written),
    ]);
    (
        V::Array(vec![
            V::string("checkout"),
            payload,
            byte_list(content),
            reply,
            byte_list(diff),
            id,
        ]),
        V::String(json::dumps(&observed, json::DUMPS_COMPACT_SORTED)),
    )
}

#[test]
// fleet_repo_patch.py: def run(spec, patcher, *, allow_local_source=False, tmp_root=None, jev_pre=None, jev_post=None)
fn surrogateescape_analysis_chat_and_receipt() {
    let (mut seed, count) = l18::fuzz();
    let temp = l18::Temp(mkdtemp("patch-text-"));
    let mut payload = spec("update a");
    payload.set("jev_analysis", V::Bool(true));
    let fixed = [
        b"\xffold\n".to_vec(),
        b"\0ff\xff\r\nold\r\n".to_vec(),
        b"\xed\xb2\x80\xe2\x82\nold\n".to_vec(),
        [
            "\u{e0ff}\u{40000}\u{4007f}\u{f0000}\u{f007f}\u{fffd}🦀\\udcff".as_bytes(),
            b"\xff\nold\n",
        ]
        .concat(),
        [b"\xff".as_slice(), &vec![b'x'; 16001], b"\x80\nold\n"].concat(),
        [
            b"\xc3".as_slice(),
            &vec![b'x'; 5980],
            b"\x80\x81",
            &vec![b'x'; 6060],
            b"\xff\nold\n",
        ]
        .concat(),
    ];
    let random = (0..count).map(|_| {
        let mut raw = vec![0xff];
        for _ in 0..l18::next(&mut seed) % 128 {
            raw.push(l18::next(&mut seed) as u8);
        }
        raw.extend_from_slice(b"\nold\n");
        raw
    });
    let (cases, observed): (Vec<_>, Vec<_>) = fixed
        .into_iter()
        .chain(random)
        .enumerate()
        .map(|(i, raw)| {
            let reply = if i == 0 {
                r#"{"files":{"a":"new\n"}}"#
            } else {
                "a\n<<<<<<< SEARCH\nold\n=======\nnew\n>>>>>>> REPLACE"
            };
            let diff = [b"@@\n-".as_slice(), &raw, b"+new\n"].concat();
            byte_checkout(&temp.0, payload.clone(), &raw, reply, &diff)
        })
        .unzip();
    assert_eq!(l18::oracle(BYTE_ORACLE, &cases), observed);
}

#[test]
// fleet_repo_patch.py: def _chat_reply(opener, endpoint, prompt, timeout, last)
fn echoed_surrogateescape_edits() {
    let temp = l18::Temp(mkdtemp("patch-echo-"));
    let mut payload = spec("edit lines");
    payload.set(
        "allowlist",
        V::Array(vec![V::string("a"), V::string("aux\r\nb")]),
    );
    let mut cases = vec![];
    let mut observed = vec![];
    for reply in [
        b"a\n<<<<<<< SEARCH\n\xffold\n=======\n\xffnew\n>>>>>>> REPLACE".as_slice(),
        br#"{"files":{"a":"\udcffnew\n"}}"#,
        br#"{"files":{"a":"\ud8c0\udc00\udcffnew\n"}}"#,
        b"a\n<<<<<<< SEARCH\n\x80old\n=======\n\xffnew\n>>>>>>> REPLACE",
        b"a\n<<<<<<< SEARCH\n\xffold\n=======\n\xffold\n>>>>>>> REPLACE",
    ] {
        for limit in [65536, 1] {
            payload.set("max_diff_bytes", n(limit));
            let (case, actual) = byte_checkout(
                &temp.0,
                payload.clone(),
                b"\xffold\n",
                reply,
                b"@@\n-\xffold\n+\xffnew\n",
            );
            cases.push(case);
            observed.push(actual);
        }
    }
    assert_eq!(l18::oracle(BYTE_ORACLE, &cases), observed);
}

#[test]
// fleet_repo_patch.py: def _apply(workdir, allowlist, out)
fn chat_applies_in_item_order() {
    let (mut seed, count) = l18::fuzz();
    let temp = l18::Temp(mkdtemp("patch-order-"));
    let mut payload = spec("edit files");
    payload.set(
        "allowlist",
        V::Array(["a", "dir", "dir/b", "other"].map(V::string).into()),
    );
    let bodies = [
        r#"{"files":{"a":"first","dir":"file","dir/b":"blocked","outside":1}}"#,
        r#"{"files":{"a":"first","dir/b":"file","dir":"blocked","other":1}}"#,
        r#"{"files":{"a":"first","outside":false,"other":1}}"#,
        r#"{"files":{"a":"first","other":1,"outside":false}}"#,
        r#"{"files":{"dir":"file","dir/b":1,"a":"last"}}"#,
    ];
    let extra = (0..count).map(|_| {
        let mut fields = [
            r#""a":"edited""#,
            r#""dir":"file""#,
            r#""dir/b":"child""#,
            r#""other":[] "#,
            r#""outside":false"#,
        ];
        for i in 1..fields.len() {
            fields.swap(i, l18::next(&mut seed) as usize % (i + 1));
        }
        format!(r#"{{"files":{{{}}}}}"#, fields.join(","))
    });
    let (cases, observed): (Vec<_>, Vec<_>) = bodies
        .into_iter()
        .map(str::to_owned)
        .chain(extra)
        .map(|reply| byte_checkout(&temp.0, payload.clone(), b"old\n", &reply, b""))
        .unzip();
    assert_eq!(l18::oracle(BYTE_ORACLE, &cases), observed);
}

#[test]
// fleet_repo_patch.py: def _parse_diff_limits(diff_text, max_changed_lines, diff_bytes=None)
fn diff_limits_count_surrogateescape_bytes() {
    let (mut seed, count) = l18::fuzz();
    let fixed = [
        b"@@\n-\xffold\n+new\n".to_vec(),
        b"-\0ff\n+\xff\xfe\x80\n".to_vec(),
        b"-\xf0\x9f\x98\n+\xe2\x82".to_vec(),
        ["-\u{f0000}\u{e0ff}🦀\n+".as_bytes(), b"\xff"].concat(),
        [b"-\x80\n+".as_slice(), &vec![0xff; 4100]].concat(),
    ];
    let random = (0..count).map(|_| {
        let mut bytes = b"@@\n-\xff\n+".to_vec();
        for _ in 0..l18::next(&mut seed) % 256 {
            bytes.push(l18::next(&mut seed) as u8);
        }
        bytes
    });
    let mut cases = Vec::new();
    let mut observed = Vec::new();
    for bytes in fixed.into_iter().chain(random) {
        for size in [None, Some(77)] {
            cases.push(V::Array(vec![
                V::string("limits"),
                byte_list(&bytes),
                n(1),
                size.map_or(V::Null, n),
            ]));
            let diff = fsdecode(OsStr::from_bytes(&bytes));
            let err = patch::parse_diff_limits(&diff, Some(1), size).unwrap_err();
            let value = V::Array(vec![
                V::string(patch::DiffRefused::WIRE_CODE),
                V::string(err.code),
                n(err.diff_bytes),
                n(err.changed_lines),
                err.excerpt.map_or(V::Null, V::String),
            ]);
            observed.push(V::String(json::dumps(&value, json::DUMPS_COMPACT_SORTED)));
        }
    }
    assert_eq!(l18::oracle(BYTE_ORACLE, &cases), observed);
}

#[test]
// fleet_repo_patch.py: def _replace_once(content, search, replace)
fn literal_and_surrogate_replacements() {
    let (mut seed, count) = l18::fuzz();
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    for i in 0..3 + count {
        let code = match i {
            0 => 0xd800,
            1 => 0xdfff,
            2 => 0xdc80,
            _ => 0xd800 + (l18::next(&mut seed) as u32 % 0x800),
        };
        let V::String(lone) = json::loads_with_message(&format!(r#""\u{code:04x}""#)).unwrap()
        else {
            panic!("surrogate fixture")
        };
        let raw = format!(
            "\u{d7ff}{}",
            char::from_u32(0x10f800 + code - 0xd800).unwrap()
        );
        let literal = json::text::from_utf8(&raw);
        for (content, search, replacement) in [
            (lone.clone(), raw.as_str(), "x"),
            (format!(" {lone} "), raw.as_str(), "x"),
            (format!("a{lone}b"), raw.as_str(), "x"),
            (format!("{lone}\n{literal}"), raw.as_str(), "x"),
            (format!("{lone}x"), "x", raw.as_str()),
        ] {
            let observed = patch::replace_once(&content, search, replacement)
                .map(V::String)
                .unwrap_or_else(edit_error);
            actual.push(vec![observed]);
            cases.push(V::Array(vec![
                V::string("replace"),
                V::String(content),
                V::String(json::text::from_utf8(search).into_owned()),
                V::String(json::text::from_utf8(replacement).into_owned()),
            ]));
        }
        let content = V::String(format!("{literal}\n{lone}"));
        let block = V::String(format!(
            "a\n<<<<<<< SEARCH\n{literal}\n=======\nfirst\n>>>>>>> REPLACE\na\n<<<<<<< SEARCH\n{lone}\n=======\n{literal}\n>>>>>>> REPLACE"
        ));
        let files = V::object(vec![("a", content.clone())]);
        let allow = ["a".to_owned()];
        let edits = patch::parse_edits(&block, &allow).unwrap();
        actual.push(vec![
            patch::apply_edits(&files, &edits, &allow).unwrap_or_else(edit_error)
        ]);
        cases.push(V::Array(vec![V::string("chained"), content, block]));
    }
    compare(&cases, actual);
}
