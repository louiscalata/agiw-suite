use super::*;

const STUDIO: &str = "/Applications/LM Studio.app/Contents/MacOS/LM Studio";
const LISTENER: &str = "p41\nf5\nn127.0.0.1:1235\n";

// telemetry.py: def _inventory_listener(port: int) -> tuple[int, str, str] | None
fn check_listener(oracle: &mut Oracle, listing: &str, path: &str) {
    let roots = roots("/fixture".into(), "/fixture/router".into());
    let case = Value::object(vec![
        ("kind", Value::string("inventory_listener")),
        ("home", Value::string("/fixture")),
        ("port", Value::integer(1235)),
        ("outcome", Value::string("ok")),
        ("output", Value::string(listing)),
        ("executable", Value::string(path)),
        ("track", Value::Bool(true)),
    ]);
    let python = oracle.ask(&case);
    let mut call = Value::Null;
    let mut lookups = Vec::new();
    let value = inventory_listener(
        &mut |spec| {
            call = command_call(spec, false);
            fake_outcome("ok", listing)
        },
        &mut |pid| {
            lookups.push(Value::Integer(pid.lexeme()));
            Some(PathBuf::from(path))
        },
        &roots,
        1235,
    )
    .map_or(Value::Null, |(pid, kind, path)| {
        Value::Array(vec![
            Value::Integer(pid.lexeme()),
            Value::string(kind),
            Value::string(path),
        ])
    });
    let answer = Value::object(vec![
        ("call", call),
        ("value", value),
        ("lookups", Value::Array(lookups)),
    ]);
    assert_same(&case, &python, &wire_ok(answer));
}

#[test]
// telemetry.py: def _inventory_listener(port: int) -> tuple[int, str, str] | None
fn listener_exact_paths_match_python() {
    let mut oracle = Oracle::new();
    for path in [
        STUDIO.to_string(),
        format!("/fixture{STUDIO}"),
        STUDIO.replace("/LM Studio.app", "//LM Studio.app"),
        STUDIO.replace("/Contents", "/./Contents"),
        format!("{STUDIO}/"),
        format!("/fixture/{STUDIO}"),
    ] {
        check_listener(&mut oracle, LISTENER, &path);
    }
}

#[test]
// telemetry.py: def _inventory_listener(port: int) -> tuple[int, str, str] | None
fn listener_unicode_digits_match_python() {
    let mut oracle = Oracle::new();
    check_listener(&mut oracle, "p٠٤١\nn*:1235\np41\nn127.0.0.1:1235\n", STUDIO);
    for pid in ["x²", "²", "4①"] {
        check_listener(&mut oracle, &format!("p{pid}\n{LISTENER}"), STUDIO);
    }
}

#[test]
// telemetry.py: def _inventory_listener(port: int) -> tuple[int, str, str] | None
fn listener_digit_limit_matches_python() {
    let mut oracle = Oracle::new();
    for digit in ["1", "0"] {
        let listing = format!("p{}\n{LISTENER}", digit.repeat(4301));
        check_listener(&mut oracle, &listing, STUDIO);
    }
}

#[test]
// telemetry.py: def _inventory_listener(port: int) -> tuple[int, str, str] | None
fn listener_large_pids_match_python() {
    let mut oracle = Oracle::new();
    for zeros in [39, 4299] {
        let listing = format!("p1{}\nf5\nn127.0.0.1:1235\n", "0".repeat(zeros));
        check_listener(&mut oracle, &listing, STUDIO);
    }
}

#[test]
// telemetry.py: def _router_openers(root: Path) -> list[tuple[int, str, str]] | None
fn opener_large_pids_match_python() {
    let mut oracle = Oracle::new();
    let scratch = Scratch::new();
    for zeros in [39, 4299, 4300] {
        let listing = format!("p1{}\nf3\nau\nn/owner.lock\n", "0".repeat(zeros));
        let case = Value::object(vec![
            ("kind", Value::string("router_openers")),
            (
                "root",
                Value::string(scratch.path().to_str().expect("UTF-8 root")),
            ),
            ("outcome", Value::string("ok")),
            ("output", Value::string(&listing)),
        ]);
        let python = oracle.ask(&case);
        let mut call = Value::Null;
        let rows = router_openers(
            &mut |spec| {
                call = command_call(spec, false);
                fake_outcome("ok", &listing)
            },
            scratch.path(),
        )
        .expect("fixture root");
        let answer = Value::object(vec![("value", openers_value(rows)), ("call", call)]);
        assert_same(&case, &python, &wire_ok(answer));
    }
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn check_processes(oracle: &mut Oracle, pids: &[PyInt], listing: &str) {
    let case = Value::object(vec![
        ("kind", Value::string("process_table")),
        (
            "pids",
            Value::Array(
                pids.iter()
                    .map(|pid| Value::Integer(pid.lexeme()))
                    .collect(),
            ),
        ),
        ("outcome", Value::string("ok")),
        ("output", Value::string(listing)),
    ]);
    let python = oracle.ask(&case);
    let mut call = Value::Null;
    let table = process_table(
        &mut |spec| {
            call = command_call(spec, true);
            fake_outcome("ok", listing)
        },
        pids,
    )
    .expect("ps fixture");
    let answer = Value::object(vec![("value", process_value(table)), ("call", call)]);
    assert_same(&case, &python, &wire_ok(answer));
}

#[test]
// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn process_large_pids_match_python() {
    let mut oracle = Oracle::new();
    for zeros in [39, 4299, 4300] {
        let listing = format!(
            "1{} Tue Feb 29 12:34:56 2024 /bin/tool\n",
            "0".repeat(zeros)
        );
        let pid = PyInt::from_digits(false, &format!("1{}", "0".repeat(zeros.min(4299))));
        check_processes(&mut oracle, &[pid, PyInt::from_i128(2)], &listing);
    }
}

#[test]
// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn process_dates_quotes_and_pid_selection_match_python() {
    let mut oracle = Oracle::new();
    let listing = concat!(
        "1 Xxx Feb 30 25:99:99 2024 rollover\n",
        "2 Tue Feb 29 12:34:56 0000 invalid-year\n",
        "3 Tue Foo 29 12:34:56 2024 invalid-month\n",
        "4 Tue Feb 29 12:34:56 2024 tool 'unclosed\n",
        "5 Tue Feb 29 12:34:56 2024 tool \"unclosed\n",
        "6 Tue Feb 29 12:34:56 2024 tool trailing\\\n",
        "7 Tue Feb 29 12:34:56 2024 tool \"\" '' x\"\"y\n",
    );
    let pids: Vec<_> = (-1..=20).rev().chain([2, 1]).collect();
    for selection in [&[][..], &[0, -1], pids.as_slice()] {
        let wanted: Vec<_> = selection.iter().copied().map(PyInt::from_i128).collect();
        check_processes(&mut oracle, &wanted, listing);
    }
}

#[test]
// telemetry.py: def _listener_executable(pid: int) -> str | None
fn listener_wrapped_pid_matches_python() {
    let mut oracle = Oracle::new();
    let pid = PyInt::from_i128(i128::from(std::process::id()));
    let offset = PyInt::from_i128(2).pow(160);
    for wrapped in [pid.add(&offset), pid.sub(&offset)] {
        let case = Value::object(vec![
            ("kind", Value::string("listener_executable")),
            ("pid", Value::Integer(wrapped.lexeme())),
        ]);
        let python = oracle.ask(&case);
        let actual = listener_executable(wrapped).map_or(Value::Null, |path| {
            Value::string(path.to_str().expect("UTF-8 executable path"))
        });
        assert_same(&case, &python, &wire_ok(actual));
    }
}

#[test]
// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn oversized_wanted_pid_matches_python() {
    let mut oracle = Oracle::new();
    let case =
        value!(r#"{"kind":"process_table","pids":[],"huge":true,"outcome":"ok","output":""}"#);
    let python = oracle.ask(&case);
    let pids = [PyInt::from_digits(false, &format!("1{}", "0".repeat(4300)))];
    let rust =
        wire_result(process_table(&mut |_| fake_outcome("ok", ""), &pids).map(process_value));
    assert_same(&case, &python, &rust);
}
