use super::*;
use r::Share;
use std::os::unix::fs::{symlink, PermissionsExt};

const SOURCE: &str = include_str!("../online_code_repair_owner.pyfragment");

#[test]
// online_code_repair.py: def _share_config_from_env()
fn shares_and_dispatch() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &temp.0);
    let (mut rng, cases) = fuzz();
    let long_user = "a".repeat(64);
    let upper = "a".repeat(65);
    let users = [
        "agent",
        "GUEST",
        "Anonymous",
        "qa.user-1",
        "",
        "ß",
        "a:",
        ".agent",
        &long_user,
        &upper,
    ];
    let hosts = [
        "10.0.0.1",
        "172.31.255.255, 192.168.0.1,fixture.invalid",
        "10.0.0.1,10.0.0.1",
        "172.32.0.0",
        "172.16.0.1,10.0.0.1,.test",
        "10.0.0.01",
        "192.168.0.1,",
        "127.0.0.1",
        "",
        "10.0.0.1,192.168.0.1,example.invalid,other.invalid",
    ];
    let row = "//agent:@10.0.0.1/SharedChami on /Volumes/SharedChami (smbfs, nodev)";
    let duplicate = format!("{row}\n{row}");
    let rows = [
        row,
        "",
        "//AGENT@10.0.0.1/sharedchami on /volumes/sharedchami (SMBFS)",
        "//guest@10.0.0.1/SharedChami on /Volumes/SharedChami (smbfs,",
        &duplicate,
        "//AGENT@fixture.invalid/SharedChami on /Volumes/SharedChami (smbfs)",
    ];
    for index in 0..26 + cases {
        let (user, raw, listing) = match index {
            0..10 => (users[index], hosts[0], row),
            10..20 => (users[0], hosts[index - 10], row),
            20..26 => (users[0], hosts[usize::from(index == 25)], rows[index - 20]),
            _ => (*rng.choice(&users), *rng.choice(&hosts), *rng.choice(&rows)),
        };
        let config = r::share_config(user, raw);
        let share = r::ShareControl::new(&temp.0, user, raw);
        let mounted = config.as_ref().and_then(|cfg| cfg.mounted(listing));
        let result = arr(vec![
            Value::Bool(share.configuration_ready()),
            config.as_ref().map_or(Value::Null, |cfg| s(&cfg.username)),
            config.map_or(Value::Null, |cfg| {
                arr(cfg.hosts.iter().map(|host| s(host)).collect())
            }),
            mounted.map_or(Value::Null, Value::Bool),
        ]);
        oracle.check(
            arr(vec![s("config"), s(user), s(raw), s(listing)]),
            Ok(result),
        );
    }
    for raw in [
        "169.254.1.2",
        "169.254.0.1,192.168.1.2",
        "10.0.0.1,169.254.1.2",
        "8.8.8.8",
        "169.253.255.255",
        "127.0.0.1",
    ] {
        let config = r::share_config("agent", raw);
        let share = r::ShareControl::new(&temp.0, "agent", raw);
        let mounted = config.as_ref().and_then(|cfg| cfg.mounted(row));
        let result = arr(vec![
            Value::Bool(share.configuration_ready()),
            config.as_ref().map_or(Value::Null, |cfg| s(&cfg.username)),
            config.map_or(Value::Null, |cfg| {
                arr(cfg.hosts.iter().map(|host| s(host)).collect())
            }),
            mounted.map_or(Value::Null, Value::Bool),
        ]);
        oracle.check(
            arr(vec![s("config"), s("agent"), s(raw), s(row)]),
            Ok(result),
        );
    }
    let disabled = r::ShareControl::new(&temp.0, "", "");
    oracle.check(
        arr(vec![s("disabled")]),
        Ok(arr(vec![
            Value::Bool(disabled.force_unmount().expect("disabled")),
            disabled.reachable_host().map_or(Value::Null, Value::string),
            disabled.settle(0.0).map(|()| Value::Null).expect("settled"),
        ])),
    );
    oracle.check(
        arr(vec![s("disabled"), s("invalid")]),
        disabled.mount("invalid").map(Value::Bool),
    );
    let reasons = [
        r::SHARE_IO_FAULTS,
        r::PC_STATE_REASONS,
        &[
            "UnicodeDecodeError",
            "JSONDecodeError: invalid",
            "queue evidence exceeds bounded limit",
            "queue evidence is not a regular file",
            "duplicate JSON evidence key",
            "unknown",
            "not found",
        ],
    ]
    .concat();
    for payload in [
        parse(r#"{"ok":true,"reason":[]}"#),
        parse(r#"{"ok":false,"reason":7}"#),
        parse(r#"{"ok":false,"reason":null}"#),
        parse(r#"{"ok":false,"reason":{}}"#),
        parse(r#"{"ok":false,"reason":[]}"#),
    ] {
        oracle.check(
            arr(vec![s("dispatch"), payload.clone()]),
            r::dispatch_reason(&payload).map(Value::string),
        );
    }
    for index in 0..reasons.len() + cases {
        let reason = if index < reasons.len() {
            reasons[index].to_string()
        } else {
            format!(
                "{}{}",
                rng.choice(&["ValueError: ", "IO_1: ", "1x: ", "Error:: ", ""]),
                rng.choice(&reasons)
            )
        };
        let payload = Value::object(vec![
            (
                "ok",
                Value::Bool(index >= reasons.len() && rng.below(7) == 0),
            ),
            ("reason", s(&reason)),
        ]);
        oracle.check(
            arr(vec![s("dispatch"), payload.clone()]),
            r::dispatch_reason(&payload).map(Value::string),
        );
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def windows_inference_probe()
fn probe_and_pipe() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &temp.0);
    let (mut rng, cases) = fuzz();
    let large = " ".repeat(4097);
    let fixtures = [
        "",
        "{}",
        "[]",
        "{",
        "true",
        r#"{"status":"success"}"#,
        r#"{"status":"error"}"#,
        r#"{"status":"not-run"}"#,
        r#"{"status":"unresolved"}"#,
        r#"{"status":"success","status":"error"}"#,
        r#"{"status":NaN}"#,
        &large,
    ];
    for n in 0..fixtures.len() * 2 + cases {
        let (code, content) = if n < fixtures.len() * 2 {
            (if n % 2 == 0 { 0 } else { 3 }, fixtures[n / 2])
        } else {
            (*rng.choice(&[0, 1, 3, -9]), *rng.choice(&fixtures))
        };
        let reply = r::CommandResult {
            returncode: code,
            stdout: content.as_bytes().to_vec(),
        };
        let limit = if n < fixtures.len() * 2 {
            4096
        } else {
            rng.below(32)
        };
        oracle.check(
            arr(vec![s("pipe"), s(content), i(limit as i128)]),
            r::pipe_json(&reply, limit),
        );
        oracle.check(
            arr(vec![s("probe"), i(code as i128), s(content)]),
            r::probe_outcome(Ok(reply)),
        );
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _entry_source()
fn entry_and_locks() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &temp.0);
    let bin = temp.0.join("bin");
    fs::create_dir(&bin).expect("bin");
    let entry = bin.join("online-code-entry");
    let source = b"#!/usr/bin/python3\npass\n";
    for n in 0..8 {
        if n > 0 {
            fs::write(&entry, source).expect("fixture entry");
            fs::set_permissions(&entry, fs::Permissions::from_mode(0o700)).expect("executable");
        }
        match n {
            2 => fs::set_permissions(&bin, fs::Permissions::from_mode(0o722)).expect("writable"),
            3 => {
                fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).expect("private");
                fs::write(&entry, b"pass").expect("wrong shebang");
            }
            4 => fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).expect("public"),
            5 => fs::write(&entry, vec![b'x'; 65537]).expect("oversize"),
            6 => fs::hard_link(&entry, bin.join("linked")).expect("linked"),
            7 => {
                fs::remove_file(&entry).expect("unlink");
                symlink("linked", &entry).expect("symlink");
            }
            _ => (),
        }
        oracle.check(
            arr(vec![s("entry")]),
            r::entry_source(&entry)
                .map(|bytes| Value::string(String::from_utf8(bytes).expect("fixture"))),
        );
    }
    let opened = temp.0.join("opened");
    let target = temp.0.join("lock");
    let file = fs::File::create(&opened).expect("open fixture");
    for n in 0..5 {
        match n {
            1 => symlink("opened", &target).expect("symlink"),
            2 => {
                fs::remove_file(&target).expect("remove symlink");
                fs::hard_link(&opened, &target).expect("hard link");
            }
            3 => {
                fs::remove_file(&target).expect("remove link");
                fs::write(&target, b"").expect("different inode");
            }
            4 => {
                fs::rename(&opened, &target).expect("rename");
                symlink("lock", &opened).expect("target alias");
            }
            _ => (),
        }
        let matched = r::lock_matches_path(&file, &target);
        let (held, lock) = r::hold_lock(&target);
        let released = lock.map(r::OwnerLock::release).transpose();
        oracle.check(
            arr(vec![s("lock")]),
            released.map(|_| arr(vec![Value::Bool(matched), Value::Bool(held)])),
        );
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _hold_lock(path)
fn owner_unlock_with_duplicate() {
    let temp = Temp::new();
    let path = temp.0.join("owner.lock");
    fs::write(&path, b"").unwrap();
    for explicit in [false, true] {
        let (held, guard) = r::hold_lock(&path);
        assert!(held);
        check_unlock(&path, guard.unwrap(), explicit);
    }
}

#[test]
// online_code_repair.py: def _hold_router_owner(path)
fn nisi_router_unlock_with_duplicate() {
    let temp = Temp::new();
    let path = temp.0.join("owner.lock");
    fs::write(&path, b"").unwrap();
    for explicit in [false, true] {
        let (status, guard) = r::hold_router_owner(Some(&path));
        assert_eq!(status, "held");
        check_unlock(&path, guard.unwrap(), explicit);
    }
}

// online_code_repair.py: def _hold_lock(path)
fn check_unlock(path: &Path, guard: r::OwnerLock, explicit: bool) {
    let duplicate = guard.as_ref().try_clone().unwrap();
    let open = || {
        fs::File::options()
            .read(true)
            .write(true)
            .open(path)
            .unwrap()
    };
    assert!(matches!(
        open().try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    if explicit {
        guard.release().unwrap();
    } else {
        drop(guard);
    }
    open().try_lock().expect("released with duplicate open");
    drop(duplicate);
}

#[test]
// online_code_repair.py: def hold_router(self)
fn share_owner_locks() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &temp.0);
    let share = r::ShareControl::new(&temp.0, "", "");
    let state = temp.0.join(".local/state");
    let router = state.join("codemode-router/owner.lock");
    let owner = state.join("codemode-windows/owner.lock");
    let mut held = Vec::new();
    for n in 0..4 {
        for file in [&router, &owner] {
            match n {
                1 => {
                    fs::create_dir_all(file.parent().expect("state")).expect("state");
                    fs::write(file, b"").expect("lock");
                }
                2 => {
                    let (free, lock) = r::hold_lock(file);
                    assert!(free);
                    held.push(lock.expect("fixture lock"));
                }
                3 => {
                    for lock in held.drain(..) {
                        lock.release().unwrap();
                    }
                    fs::hard_link(file, file.with_extension("linked")).expect("link");
                }
                _ => (),
            }
        }
        let (router_held, router_lock) = share.hold_router();
        let (owner_held, owner_lock) = share.hold_owner();
        let owner_result = owner_lock.map(r::OwnerLock::release).transpose();
        let router_result = router_lock.map(|guard| guard.release()).transpose();
        oracle.check(
            arr(vec![s("owners")]),
            router_result
                .and(owner_result)
                .map(|_| arr(vec![Value::Bool(router_held), Value::Bool(owner_held)])),
        );
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def open_jobs(self)
fn open_jobs_and_stuck_readers() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &temp.0);
    let path = temp.0.join("jobs");
    let enqueue = r#"{"v":1,"unix":760,"id":"mac-000000000001","event":"enqueued","timeout":10}"#;
    let result =
        r#"{"v":1,"unix":800,"id":"mac-000000000001","event":"result","status":"success"}"#;
    let both = format!("{enqueue}\r\n{result}\n");
    let old = enqueue.replace("760", "759");
    let future = enqueue.replace("760", "801");
    let cancelled = enqueue.replace("enqueued", "cancel-requested");
    let mixed = format!("{enqueue}\r{cancelled}");
    let too_many = "\n".repeat(2001);
    let unhashable = r#"{"v":1,"id":"mac-abcdefghijkl","unix":1,"event":[]}"#;
    for data in [
        None,
        Some(""),
        Some(enqueue),
        Some(both.as_str()),
        Some(&mixed),
        Some(&old),
        Some(&future),
        Some("bad"),
        Some(&too_many),
        Some(r#"{"v":1,"id":"mac-abcdefghijkl","unix":1,"event":7}"#),
        Some(r#"{"v":2,"id":"mac-abcdefghijkl","unix":1,"event":[]}"#),
        Some(r#"{"v":1,"id":"mac-abcdefghijkl","unix":1,"event":{}}"#),
        Some(unhashable),
        Some(&format!("bad\n{unhashable}")),
        Some(&format!("{unhashable}{too_many}")),
        Some(&format!("{too_many}{unhashable}")),
    ] {
        if let Some(bytes) = data {
            fs::write(&path, bytes).expect("journal");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("private");
        }
        let actual = r::unsettled_jobs(&path, 800.0);
        oracle.check(
            arr(vec![s("jobs")]),
            actual.map(|jobs| jobs.map_or(Value::Null, |count| i(count as i128))),
        );
    }
    let (mut rng, cases) = fuzz();
    let events = [
        enqueue,
        result,
        &old,
        &cancelled,
        &enqueue.replace("enqueued", "unresolved"),
        &enqueue.replace("enqueued", "invalid-result"),
        &enqueue.replace("enqueued", "publish-uncertain"),
        &result.replace("success", "cancelled"),
        &result.replace("success", "other"),
        &enqueue.replace("timeout\":10", "timeout\":true"),
    ];
    for _ in 0..cases {
        let lines: Vec<_> = (0..rng.below(12))
            .map(|_| {
                let event = *rng.choice(&events);
                event.replace("000000000001", &format!("{:012}", rng.below(3)))
            })
            .collect();
        fs::write(&path, lines.join(*rng.choice(&["\r", "\n", "\r\n"]))).expect("journal");
        let actual = r::unsettled_jobs(&path, 800.0);
        oracle.check(
            arr(vec![s("jobs")]),
            actual.map(|jobs| jobs.map_or(Value::Null, |count| i(count as i128))),
        );
    }
    let uid = agiw_posix_sys::getuid();
    let dispatch = temp.0.join("bin/chami-dispatch");
    let ensure = temp.0.join("bin/chami-ensure");
    let stuck = format!("{uid} U+ python {} _io-child", dispatch.display());
    let probe = format!("{uid}\tU   {} --probe-read-only", ensure.display());
    let listing = format!("uid state cmd\n{stuck}\n{probe}\n{uid} R other");
    let wide_uid: String = uid
        .to_string()
        .bytes()
        .map(|b| char::from_u32('０' as u32 + u32::from(b - b'0')).expect("fullwidth digit"))
        .collect();
    let wide_probe = format!("{wide_uid} U {} --probe", ensure.display());
    let samples = [
        "",
        "invalid",
        "0 S command",
        &stuck,
        &probe,
        &listing,
        "１２３ U x",
        "١٢٣ U x",
        "1۲３ U x",
        "² U x",
        "Ⅳ U x",
        "½ U x",
        &wide_probe,
        &format!("0{probe}"),
        &format!("{wide_probe}\n{stuck}"),
    ];
    let random = (0..cases).map(|_| {
        let digits: String = (0..rng.below(12))
            .map(|_| *rng.choice(&['1', '２', '٣', '𝟜', '²', '①', '⑩', 'Ⅳ', 'a']))
            .collect();
        format!("{digits} U {} --probe", ensure.display())
    });
    for sample in samples.into_iter().map(str::to_owned).chain(random) {
        let actual = r::count_stuck_readers(&sample, &temp.0, uid);
        oracle.check(
            arr(vec![s("readers"), s(&sample)]),
            Ok(actual.map_or(Value::Null, |count| i(count as i128))),
        );
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def launcher_runner(args, data, timeout)
fn launcher_refusals() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &temp.0);
    for (args, size) in [
        (&["invalid"][..], None),
        (&["--route", "work"][..], None),
        (r::ENTRY_READINESS, Some(0)),
        (r::JEV_STATUS, Some(0)),
        (r::NISI_RECOVER, Some(1)),
        (r::WINDOWS_STATUS, Some(4097)),
        (r::READINESS, Some(10000)),
    ] {
        let data = size.map(|count| vec![0; count]);
        let input = arr(vec![
            s("launcher"),
            arr(args.iter().map(|arg| s(arg)).collect()),
            size.map_or(Value::Null, |count| i(count as i128)),
        ]);
        oracle.check(
            input,
            r::launcher_runner(args, data.as_deref(), 2.0).map(|_| Value::Null),
        );
    }
    oracle.finish();
}

#[cfg(target_os = "macos")]
#[test]
// online_code_repair.py: def _kill_private_group(child)
fn reaped_leader_with_zombie() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &temp.0);
    let fixture = temp.0.join("command");
    let group = PrivateGroup::new(&fixture);
    let args = vec![
        "/usr/bin/env".into(),
        "-i".into(),
        fixture.with_extension("python").display().to_string(),
        "-IB".into(),
        fixture.with_extension("py").display().to_string(),
        "zombie".into(),
    ];
    let error = r::run_bounded(&args, None, 5.0).expect_err("unconfirmed group");
    group._release.unlock().expect("allow reap");
    group.assert_stopped();
    assert_eq!(error.code, "OSERROR");
    assert_eq!(
        error.message,
        "launcher process group could not be confirmed terminated"
    );
    group._release.lock().expect("hold fixture group");
    let command = arr(args.iter().map(|arg| s(arg)).collect());
    oracle.check(arr(vec![s("zombie"), command]), Err(error));
    group._release.unlock().expect("allow reap");
    group.assert_stopped();
    oracle.finish();
}

#[test]
// online_code_repair.py: def _run_bounded(command, data, timeout)
fn bounded_commands() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &temp.0);
    let fixture = temp.0.join("command");
    let group = PrivateGroup::new(&fixture);
    let cat = &["/bin/cat"][..];
    let sleep = &["/bin/sleep", "2"][..];
    for (program, size, seconds, cancel) in [
        (&["/usr/bin/false"][..], None, 5.0, ""),
        (cat, None, 5.0, ""),
        (cat, Some(0), 5.0, ""),
        (cat, Some(8193), 5.0, ""),
        (cat, Some(r::MAX_OUTPUT), 5.0, ""),
        (cat, Some(r::MAX_OUTPUT + 1), 5.0, ""),
        (
            &["/bin/sh", "-c", "printf 'ok'; printf 'hidden' >&2; exit 3"][..],
            None,
            5.0,
            "",
        ),
        (sleep, None, 0.05, ""),
        (sleep, None, 5.0, "before"),
        (sleep, None, 5.0, "during"),
    ] {
        let mut args = vec![
            "/usr/bin/env".into(),
            "-i".into(),
            format!("HOME={}", temp.0.display()),
            format!("TMPDIR={}", temp.0.display()),
            fixture.with_extension("python").display().to_string(),
            "-IB".into(),
            fixture.with_extension("py").display().to_string(),
        ];
        args.extend(program.iter().map(|arg| arg.to_string()));
        let input = arr(vec![
            s("run"),
            arr(args.iter().map(|arg| s(arg)).collect()),
            size.map_or(Value::Null, |count| i(count as i128)),
            Value::Float(seconds),
            s(cancel),
        ]);
        let data = size.map(|count| vec![b'x'; count]);
        let owner = Arc::new(r::OwnerChildren::default());
        let result = std::thread::scope(|scope| {
            match cancel {
                "before" => {
                    assert!(owner.cancel());
                }
                "during" => {
                    scope.spawn(|| {
                        std::thread::sleep(Duration::from_millis(100));
                        assert!(owner.cancel());
                    });
                }
                _ => (),
            }
            r::with_owner(Arc::clone(&owner), || {
                r::run_bounded(&args, data.as_deref(), seconds)
            })
        });
        assert!(r::current_owner().is_none());
        if program == sleep {
            let code = if cancel.is_empty() {
                "TIMEOUTEXPIRED"
            } else {
                "_CANCELLED"
            };
            assert_eq!(result.as_ref().expect_err("interrupted command").code, code);
        }
        if program != sleep || group.marker.try_exists().expect("group started") {
            group.assert_stopped();
        }
        oracle.check(
            input,
            result.map(|reply| {
                arr(vec![
                    i(i128::from(reply.returncode)),
                    Value::string(String::from_utf8(reply.stdout).expect("ASCII fixture")),
                ])
            }),
        );
        if program != sleep || group.marker.try_exists().expect("group started") {
            group.assert_stopped();
        }
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def launcher_runner(args, data, timeout)
fn launcher_exec_format_error() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &temp.0);
    let launcher = temp.0.join("bin/initiate-online-code-mode");
    fs::create_dir(temp.0.join("bin")).expect("bin");
    for script in ["echo ran\n", "#!/bin/sh\nprintf '%s' \"$HOME\"\n"] {
        private_file(&launcher, script.as_bytes(), 0o700);
        oracle.check(
            arr(vec![
                s("fixture"),
                arr(r::READINESS.iter().map(|arg| s(arg)).collect()),
                s(""),
            ]),
            r::launcher_runner_in(&temp.0, r::READINESS, None, 5.0).map(|reply| {
                arr(vec![
                    i(i128::from(reply.returncode)),
                    Value::string(String::from_utf8(reply.stdout).expect("fixture home")),
                ])
            }),
        );
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def launcher_runner(args, data, timeout)
fn owner_fixtures() {
    let temp = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &temp.0);
    let launcher = temp.0.join("bin/initiate-online-code-mode");
    fs::create_dir(temp.0.join("bin")).expect("bin");
    let group = PrivateGroup::new(&launcher);
    fs::write(
        &launcher,
        b"#!/bin/sh\n\"$0.python\" -IB \"$0.py\" || exit 99\nprintf '%s\\n' \"$*\"\nexec /bin/cat\n",
    )
    .expect("fixture launcher");
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).expect("executable");
    for (args, data) in [
        (r::ROUTE_STATUS, ""),
        (r::WINDOWS_STATUS, ""),
        (r::NISI_STATUS, ""),
        (r::READINESS, ""),
        (r::ROUTE_PREFLIGHT, "{}"),
        (r::WINDOWS_RECONCILE, "{}"),
        (r::NISI_RECOVER, ""),
        (r::JEV_STATUS, ""),
    ] {
        let input = arr(vec![
            s("fixture"),
            arr(args.iter().map(|arg| s(arg)).collect()),
            s(data),
        ]);
        let result = r::launcher_runner_in(
            &temp.0,
            args,
            (!data.is_empty()).then_some(data.as_bytes()),
            5.0,
        );
        group.assert_stopped();
        oracle.check(
            input,
            result.map(|reply| {
                arr(vec![
                    i(i128::from(reply.returncode)),
                    Value::string(String::from_utf8(reply.stdout).expect("ASCII fixture")),
                ])
            }),
        );
        group.assert_stopped();
    }
    let bin = temp.0.join(".lmstudio/bin");
    fs::create_dir_all(&bin).expect("fixture bin");
    let script = bin.join("lms");
    for code in [0, 1] {
        fs::write(
            &script,
            format!("#!/bin/sh\n[ \"$#\" -eq 6 ] || exit 9\nexit {code}\n"),
        )
        .expect("fixture script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).expect("owner executable");
        oracle.check(
            arr(vec![s("start")]),
            r::start_local_api_in(&temp.0).map(Value::Bool),
        );
    }
    oracle.finish();
}
