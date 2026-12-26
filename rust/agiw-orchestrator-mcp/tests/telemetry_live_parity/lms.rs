use super::*;
use agiw_orchestrator_mcp::python_str::fsdecode;
use agiw_orchestrator_mcp::telemetry_live::bounded_lms;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;

const INFO: &str = "LMS_API_SERVER_INFO_PATH";
const APP: &str = "  $uid\t/Applications/LM Studio.app/Contents/MacOS/LM Studio  \r\n";
const CLI: &str = r#"
printf '%s|%s|%s|%s|%s|%s\n' "$*" "${LMS_API_SERVER_INFO_PATH-unset}" "$HOME" "$TMPDIR" "$PATH" "$LMS_TEST_MARKER" >> "$0.calls"
case "$*" in
    "server status --json") printf '{"running":true,"port":19001}' ;;
    "ps --json") printf '[{"identifier":"fixture","status":"idle"}]' ;;
    *) exit 9 ;;
esac"#;

// telemetry.py: def _lms_environment()
fn isolated_environment(
    inherited: Option<&str>,
    run: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    if std::env::var_os("LMS_TEST_MARKER").as_deref() == Some(OsStr::new("unchanged")) {
        assert_eq!(std::env::var_os(INFO).as_deref(), inherited.map(OsStr::new));
        return run();
    }
    // Never change the environment of other tests running in this process.
    let thread = std::thread::current();
    let name = thread
        .name()
        .ok_or_else(|| std::io::Error::other("unnamed test"))?;
    let mut child = Command::new(std::env::current_exe()?);
    child.args(["--exact", name]);
    let python = oracle_io::python();
    let bin = python
        .parent()
        .ok_or_else(|| std::io::Error::other("Python directory"))?;
    child
        .env_clear()
        .env("PATH", bin)
        .env("LMS_TEST_MARKER", "unchanged");
    if let Some(path) = inherited {
        child.env(INFO, path);
    }
    let result = child.output()?;
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

// telemetry.py: def _bounded_lms_json(arguments, limit, *, timeout)
// telemetry.py: def _lms_server_status()
// telemetry.py: def _collect_lms_activity(sampled, sources, models_by_id)
fn compare(
    listing: &str,
    outcome: &str,
    pointer: Option<&[u8]>,
    inherited: Option<&str>,
) -> std::io::Result<()> {
    isolated_environment(inherited, || {
        sample(listing, outcome, pointer, Fixture::Standard)
    })
}

// telemetry.py: def _require_lmstudio_running()
fn blocked(listing: &str, outcome: &str) -> std::io::Result<()> {
    isolated_environment(None, || sample(listing, outcome, None, Fixture::Blocked))
}

// telemetry.py: def _lms_environment()
fn pointers(inputs: &[&[u8]]) -> std::io::Result<()> {
    isolated_environment(None, || {
        for bytes in inputs {
            sample(APP, "ok", Some(bytes), Fixture::Standard)?;
        }
        Ok(())
    })
}

#[derive(PartialEq)]
enum Fixture {
    Standard,
    Blocked,
    DirectoryPointer,
    ByteHome,
    RedundantHome,
    ReopenWithStaleUid,
}

// telemetry.py: def _require_lmstudio_running(), def _lms_environment()
fn sample(
    listing: &str,
    outcome: &str,
    pointer: Option<&[u8]>,
    fixture: Fixture,
) -> std::io::Result<()> {
    let scratch = Scratch::new();
    let (owner, executable) = scratch.script("owner", CLI);
    let bin = owner.join(".lmstudio/bin");
    let home = match fixture {
        Fixture::ByteHome => owner.join(OsStr::from_bytes(b"raw-\xff")),
        Fixture::RedundantHome => owner.join(".//models///./"),
        _ => owner,
    };
    let calls = executable.with_extension("calls");
    std::fs::write(&calls, "")?;
    let pointer_path = home.join(".lmstudio-home-pointer");
    if fixture == Fixture::DirectoryPointer {
        std::fs::create_dir(&pointer_path)?;
    } else if let Some(pointer) = pointer {
        std::fs::write(&pointer_path, pointer)?;
    }
    let mut roots = roots(home, scratch.path().join("router"));
    let listing = listing
        .replace("$uid", &roots.uid.to_string())
        .replace("$other", &roots.uid.wrapping_add(1).to_string());
    let mut models = value!(
        r#"{"a":{"loaded":true,"state":"generating"},"b":{"loaded":false,"state":"generating"}}"#
    );
    let reopen = fixture == Fixture::ReopenWithStaleUid;
    if reopen {
        roots.uid = roots.uid.wrapping_add(1);
    }
    let case = Value::object(vec![
        ("kind", Value::string("lms_sample")),
        ("home", Value::string(fsdecode(roots.home.as_os_str()))),
        ("bin", Value::string(fsdecode(bin.as_os_str()))),
        ("reopen", Value::Bool(reopen)),
        ("listing", Value::string(&listing)),
        ("outcome", Value::string(outcome)),
        ("models", models.clone()),
    ]);
    let mut oracle = Oracle::new();
    let python = oracle.ask(&case);
    if fixture == Fixture::Blocked {
        assert!(
            std::fs::read(&calls)?.is_empty(),
            "Python ran the CLI for a blocked sample"
        );
    }
    std::fs::write(&calls, "")?;
    let mut unread = None;
    if let (Some(_), Some(bytes)) = (std::env::var_os(INFO), pointer) {
        // The override still wins and the pipe must stay unread.
        let (reader, mut writer) = std::io::pipe()?;
        writer.write_all(bytes)?;
        drop(writer);
        std::fs::remove_file(&pointer_path)?;
        symlink(format!("/dev/fd/{}", reader.as_raw_fd()), &pointer_path)?;
        unread = Some(reader);
    }
    let mut checks = Vec::new();
    let mut initial = VecDeque::new();
    if reopen {
        initial.push_back(format!("{} /sbin/launchd", agiw_posix_sys::getuid()));
        initial.push_back(String::new());
    }
    let mut history = Vec::new();
    let initial_count = initial.len();
    let mut launch = oracle.runner();
    let mut runner = |spec: &CommandSpec| {
        if spec.arguments.first().is_some_and(|arg| arg == "/bin/ps") {
            assert_eq!(spec.arguments, ["/bin/ps", "-axo", "uid=,comm=", "-ww"]);
            assert_eq!(spec.ok_codes, [0]);
            assert!(spec.kill_process_group && !spec.return_on_exit && !spec.merge_stderr);
            checks.push(Value::Array(vec![
                Value::Array(spec.arguments.iter().map(Value::string).collect()),
                Value::integer(spec.limit as i128),
                Value::Float(spec.timeout.as_secs_f64()),
            ]));
            if let Some(table) = initial.pop_front() {
                return fake_outcome("ok", &table);
            }
            match outcome {
                "RUNTIMEERROR" => {
                    return CommandOutcome::ReadFailed(TelemetryError("RUNTIMEERROR"))
                }
                "SUBPROCESSERROR" => {
                    return CommandOutcome::NotStarted(TelemetryError("SUBPROCESSERROR"))
                }
                "UNICODEDECODEERROR" => {
                    return CommandOutcome::Exited {
                        code: Some(0),
                        stdout: vec![0xff],
                    }
                }
                _ => {}
            }
            if outcome == "VALUEERROR" {
                // A valid leading row must not authorize a truncated table.
                let mut stdout = listing.as_bytes().to_vec();
                stdout.resize(1_048_577, b' ');
                return CommandOutcome::Exited {
                    code: Some(0),
                    stdout,
                };
            }
            return fake_outcome(outcome, &listing);
        }
        assert_eq!(
            spec.arguments.first().map(Path::new),
            Some(executable.as_path())
        );
        let mut spec = spec.clone();
        assert!(spec.env_remove.is_empty());
        assert!(spec.env_set.iter().all(|(key, _)| key == INFO));
        spec.env_set
            .push(("PATH".into(), bin.as_os_str().to_owned()));
        launch(&spec)
    };
    let path = Some(bin.as_os_str());
    let mut cache = LmsStatusCache {
        next_check: f64::NEG_INFINITY,
        value: None,
    };
    for _ in 0..initial_count {
        let status = lms_server_status(&mut runner, &mut || 1000.0, &roots, path, &mut cache);
        history.push(match status {
            Some(value) => value,
            None => Value::Null,
        });
    }
    let status = lms_server_status(&mut runner, &mut || 1000.0, &roots, path, &mut cache);
    let inventory = wire_lms_result(bounded_lms(&mut runner, &roots, path));
    let mut sources = Value::Array(vec![]);
    let observations =
        collect_lms_activity(&mut runner, &roots, path, 1000.0, &mut sources, &mut models);
    if let Some(mut reader) = unread {
        let mut left = Vec::new();
        reader.read_to_end(&mut left)?;
        assert_eq!(Some(left.as_slice()), pointer, "read a non-regular pointer");
    }
    let recorded = std::fs::read(calls)?;
    if fixture == Fixture::Blocked {
        assert!(recorded.is_empty(), "Rust ran the CLI for a blocked sample");
        assert!(inventory.get("error").is_some());
    }
    let answer = Value::object(vec![
        ("checks", Value::Array(checks)),
        ("history", Value::Array(history)),
        ("status", status.unwrap_or(Value::Null)),
        ("inventory", inventory),
        ("backoff", Value::Bool(cache.next_check > 1000.0)),
        ("sources", sources),
        ("models", models),
        ("observations", observations),
        (
            "calls",
            Value::string(fsdecode(OsStr::from_bytes(&recorded))),
        ),
    ]);
    assert_same(&case, &python, &wire_ok(answer));
    Ok(())
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn app_running() -> std::io::Result<()> {
    compare(APP, "ok", None, None)
}

#[test]
// telemetry.py: def _is_lmstudio_executable(path)
fn daemon_running() -> std::io::Result<()> {
    // A complete table at the byte cap is still usable.
    let mut row = format!("{} /owner/.lmstudio/llmster\n", agiw_posix_sys::getuid());
    row.extend(std::iter::repeat_n(' ', 1_048_576 - row.len()));
    compare(&row, "ok", None, None)
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn another_user_only() -> std::io::Result<()> {
    blocked(&APP.replace("$uid", "$other"), "ok")
}

#[test]
// telemetry.py: def _is_lmstudio_executable(path)
fn closed_with_lookalikes() -> std::io::Result<()> {
    blocked(
        "$uid /sbin/launchd\n$uid /bin/lms\n$uid /bin/not-llmster\n$uid LM Studio\n\
         $uid /Applications/Not LM Studio.app/Contents/MacOS/LM Studio\n\
         $uid /Applications/LM Studio.app/Contents/MacOS/LM Studio Helper\n",
        "ok",
    )
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn empty_table() -> std::io::Result<()> {
    blocked("", "ok")
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn no_two_field_rows() -> std::io::Result<()> {
    blocked(" \t\n  $uid  \ninvalid\n", "ok")
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn ps_nonzero() -> std::io::Result<()> {
    blocked(APP, "OSERROR")
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn ps_missing_does_not_back_off() -> std::io::Result<()> {
    blocked("", "FILENOTFOUNDERROR")
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn ps_timeout() -> std::io::Result<()> {
    blocked("", "TIMEOUTERROR")
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn ps_over_cap() -> std::io::Result<()> {
    blocked(APP, "VALUEERROR")
}

#[test]
// telemetry.py: def _lms_environment()
fn absolute_pointer() -> std::io::Result<()> {
    compare(
        APP,
        "ok",
        Some("\u{1c}\u{1d}\u{3000}\t/Volumes/Model Store//./lmstudio/ \n\u{1e}\u{1f}".as_bytes()),
        None,
    )
}

#[test]
// telemetry.py: def _lms_environment()
fn relative_pointer() -> std::io::Result<()> {
    pointers(&[b"relative/models\n", "\u{feff}/models".as_bytes()])
}

#[test]
// telemetry.py: def _lms_environment()
fn missing_pointer() -> std::io::Result<()> {
    isolated_environment(None, || {
        sample(APP, "ok", None, Fixture::DirectoryPointer)?;
        sample(
            "malformed\u{2028}$uid\u{2003}llmster\t",
            "ok",
            None,
            Fixture::Standard,
        )
    })
}

#[test]
// telemetry.py: def _lms_environment()
fn bounded_pointer() -> std::io::Result<()> {
    let pointer = format!("{:<4096}ignored", "/Volumes/Models");
    compare(APP, "ok", Some(pointer.as_bytes()), None)
}

#[test]
// telemetry.py: def _lms_environment()
fn existing_environment_wins() -> std::io::Result<()> {
    compare(APP, "ok", Some(b"/other/home"), Some("/owner/set.json"))
}

#[test]
// telemetry.py: def _lms_environment()
fn empty_environment_value_wins() -> std::io::Result<()> {
    compare(APP, "ok", Some(b"/other/home"), Some(""))
}

#[test]
// telemetry.py: def _lms_environment()
fn pointer_text_newlines() -> std::io::Result<()> {
    compare(
        "$other llmster\n$uid /Users/owner/Apps/LM Studio.app/Contents/MacOS/LM Studio\n",
        "ok",
        Some(b"/Volumes/Models\r\nStudio\r\n"),
        None,
    )
}

#[test]
// telemetry.py: def _lms_environment()
fn pointer_multibyte_character_limit() -> std::io::Result<()> {
    let split = format!("/{}Xignored", "é".repeat(4094));
    let aligned = format!("/x{}Yignored", "é".repeat(4093));
    pointers(&[split.as_bytes(), aligned.as_bytes()])
}

#[test]
// telemetry.py: def _lms_environment()
fn pointer_ideographic_spaces() -> std::io::Result<()> {
    let pointer = format!("/x{}", "\u{3000}".repeat(1365));
    compare(APP, "ok", Some(pointer.as_bytes()), None)
}

#[test]
// telemetry.py: def _lms_environment()
fn pointer_crlf_before_limit() -> std::io::Result<()> {
    let pointer = format!("{:<4094}\r\nXignored", "/x");
    compare(APP, "ok", Some(pointer.as_bytes()), None)
}

#[test]
// telemetry.py: def _lms_environment()
// CPython 3.13, Modules/_io/textio.c: textiowrapper_read_chunk
fn pointer_utf8_read_ahead() -> std::io::Result<()> {
    // Only offset 8192 is outside the initial read1() chunk.
    isolated_environment(None, || {
        for position in [4095, 8192, 4096, 8191] {
            let mut pointer = b"/x".to_vec();
            pointer.resize(position, b' ');
            pointer.push(0xff);
            sample(APP, "ok", Some(&pointer), Fixture::Standard)?;
        }
        Ok(())
    })
}

#[test]
// telemetry.py: def _lms_environment()
// CPython 3.13, Modules/_io/textio.c: textiowrapper_read_chunk
fn pointer_incomplete_utf8_at_limit() -> std::io::Result<()> {
    let mut pointer = b"/x".to_vec();
    pointer.resize(4095, b' ');
    pointer.push(0xf0);
    let buffered = [format!("/{}", "é".repeat(4095)).as_bytes(), &[0xf0]].concat();
    pointers(&[&pointer, &buffered])
}

#[test]
// telemetry.py: def _lms_environment()
// CPython 3.13, Modules/_io/textio.c: _PyIncrementalNewlineDecoder_decode
fn pointer_cr_and_utf8_across_chunks() -> std::io::Result<()> {
    let pointer = format!("/{}é\r\nXignored", "🌐".repeat(2047));
    let split = format!("/{}{}", "🌐".repeat(2047), "🌍".repeat(2048));
    pointers(&[pointer.as_bytes(), split.as_bytes()])
}

#[test]
// telemetry.py: def _lms_environment()
fn non_utf8_fallback_home() -> std::io::Result<()> {
    isolated_environment(None, || sample(APP, "ok", None, Fixture::ByteHome))
}

#[test]
// telemetry.py: def _lms_environment()
fn normalized_fallback_home() -> std::io::Result<()> {
    isolated_environment(None, || sample(APP, "ok", None, Fixture::RedundantHome))
}

#[test]
// telemetry.py: def _require_lmstudio_running(), def _lms_server_status()
fn reopens_with_real_uid_after_closed_and_unknown() -> std::io::Result<()> {
    isolated_environment(None, || {
        sample(APP, "ok", None, Fixture::ReopenWithStaleUid)
    })
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn unrelated_process_error_propagates() -> std::io::Result<()> {
    blocked("", "RUNTIMEERROR")
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn subprocess_error_is_chained() -> std::io::Result<()> {
    blocked("", "SUBPROCESSERROR")
}

#[test]
// telemetry.py: def _require_lmstudio_running()
fn invalid_process_utf8_is_chained() -> std::io::Result<()> {
    blocked("", "UNICODEDECODEERROR")
}

#[test]
fn fifo_pointer_regression() {
    let scratch = Scratch::new();
    let (home, _) = scratch.script("owner", CLI);
    assert!(Command::new("mkfifo")
        .arg(home.join(".lmstudio-home-pointer"))
        .status()
        .unwrap()
        .success());
    let roots = roots(home, scratch.path().join("router"));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut runner =
            |spec: &CommandSpec| running_lmstudio(spec).unwrap_or_else(|| fake_outcome("ok", "[]"));
        let result = bounded_lms_json(
            &mut runner,
            &roots,
            Some(OsStr::new("")),
            &["ps".into()],
            4096,
            Duration::from_millis(50),
        );
        tx.send(result).unwrap();
    });
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap(),
        Value::Array(vec![])
    );
}
