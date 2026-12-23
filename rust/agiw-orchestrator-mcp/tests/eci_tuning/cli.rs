use super::*;

#[test]
// eci_tuning.py: def main(argv=None)
fn help_closed_pipe() {
    let binary = checkout_bin::binary("eci-tuning");
    let home = tool_checkout::FixtureDir::new("eci-pipe-");
    for closed in [false, true] {
        let run = |command: &mut Command| {
            if closed {
                let (reader, writer) = std::io::pipe().unwrap();
                drop(reader);
                command.stdout(writer);
            }
            command.arg("--help").env("COLUMNS", "80").output().unwrap()
        };
        let expected = run(python(&home.0, "0").args([
            "-c",
            include_str!("../non_utf8/oracle.pyfragment"),
            ROOT,
            "eci_tuning",
        ]));
        let actual = run(Command::new(binary.path())
            .env_clear()
            .env("HOME", &home.0)
            .env("AGIW_ECI_TUNING_CONFIG", home.0.join("policy.json"))
            .current_dir(&home.0));
        assert_eq!(expected.status.code(), Some(if closed { 120 } else { 0 }));
        assert_eq!(actual, expected);
    }
}

// eci_tuning.py: def main(argv=None)
fn depth_cli(oracle: &mut Oracle, command: &str, row: &str) {
    let source = oracle.home.join("row.json");
    fs::write(&source, row).unwrap();
    let program = oracle
        .program
        .get_or_insert_with(|| tool_checkout::program(env!("CARGO_BIN_EXE_eci-tuning"), &INPUTS));
    let output = Command::new(&program.path)
        .arg(command)
        .arg(&source)
        .env_clear()
        .env("HOME", &oracle.home)
        .env("AGIW_ECI_TUNING_CONFIG", oracle.home.join("policy.json"))
        .current_dir(&oracle.home)
        .output()
        .unwrap();
    let Some(code) = output.status.code() else {
        panic!("{command}: {output:?}");
    };
    oracle.compare(
        "main_depth",
        vec![s(command), path_value(&source)],
        Ok(num(code as usize)),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    );
}

// eci_tuning.py: def validate_eci_provenance(value, inherited_protocol=None, dedicated_fast_checks=False)
pub(super) fn nested_values(limits: [usize; 3]) -> impl Iterator<Item = String> {
    limits.into_iter().enumerate().flat_map(|(kind, last)| {
        (last - 1..=last + 1).map(move |depth| {
            let object = |i| kind == 1 || (kind == 2 && i % 2 == 1);
            let mut nested = String::new();
            for i in 0..depth {
                nested.push_str(if !object(i) {
                    "["
                } else if i + 1 == depth {
                    "{"
                } else {
                    r#"{"x":"#
                });
            }
            for i in (0..depth).rev() {
                nested.push(if object(i) { '}' } else { ']' });
            }
            nested
        })
    })
}

#[test]
// eci_tuning.py: def validate_eci_provenance(value, inherited_protocol=None, dedicated_fast_checks=False)
fn provenance_recursion_boundaries() {
    let mut oracle = Oracle::new();
    let commands = ["validate", "ingest", "rank", "recommend", "apply", "status"];
    let deep = [994, 2000].map(|depth| "[".repeat(depth) + &"]".repeat(depth));
    for nested in nested_values([992, 990, 991]).chain(deep) {
        let row = format!(r#"{{"run_id":"r","model":"m","ingested_at":"then","x":{nested}}}"#);
        for command in commands {
            depth_cli(&mut oracle, command, &row);
        }
    }
    oracle.finish(&[("main_depth", 66)]);
}

#[test]
// eci_tuning.py: def validate_eci_provenance(value, inherited_protocol=None, dedicated_fast_checks=False)
fn provenance_recursion_leaves_and_order() {
    let mut oracle = Oracle::new();
    for (leaf, last) in [
        ("0", 990),
        (r#""text""#, 989),
        ("{}", 989),
        (r#"{"protocol":"p"}"#, 988),
    ] {
        for depth in [last - 1, last, last + 1] {
            let nested = "[".repeat(depth) + leaf + &"]".repeat(depth);
            let row = format!(r#"{{"run_id":"r","model":"m","x":{nested}}}"#);
            depth_cli(&mut oracle, "validate", &row);
        }
    }
    for depth in [993, 994, 995] {
        let nested = "[".repeat(depth) + &"]".repeat(depth);
        let data = format!(r#"{{"schema_version":1,"runs":[],"items":[],"x":{nested}}}"#);
        depth_cli(&mut oracle, "validate", &data);
    }
    let deep = "[".repeat(2000) + &"]".repeat(2000);
    for row in [
        format!(r#"{{"bad":"agiw_fast_check","x":{deep}}}"#),
        format!(r#"{{"x":{deep},"bad":"agiw_fast_check"}}"#),
    ] {
        depth_cli(&mut oracle, "validate", &row);
    }
    oracle.finish(&[("main_depth", 17)]);
}

#[test]
// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn provenance_recursion_after_normalization() {
    let mut oracle = Oracle::new();
    for (command, normalized, limits) in [
        ("validate", false, [992, 990, 991]),
        ("ingest", false, [992, 990, 991]),
        ("validate", true, [991, 989, 989]),
        ("ingest", true, [991, 989, 989]),
        ("rank", false, [991, 989, 989]),
        ("recommend", false, [991, 989, 989]),
        ("apply", false, [991, 989, 989]),
        ("status", false, [989, 987, 987]),
    ] {
        for gold in nested_values(limits) {
            let mut row = format!(
                r#"{{"run_id":"r","model":"m","ingested_at":"then","item_id":"i","benchmark":"b","scorer_id":"strict_choice","gold":{gold}}}"#
            );
            if normalized {
                row = format!(
                    r#"{{"schema_version":1,"runs":[],"items":[{row}],"ingested_at":"then"}}"#
                );
            }
            depth_cli(&mut oracle, command, &row);
        }
    }
    oracle.finish(&[("main_depth", 72)]);
}

#[test]
// eci_tuning.py: def load(path)
fn provenance_recursion_at_decoder_limit() {
    let mut oracle = Oracle::new();
    let nested =
        r#"{"x":"#.repeat(json::DEPTH_LIMIT - 1) + "0" + &"}".repeat(json::DEPTH_LIMIT - 1);
    let row = format!(r#"{{"run_id":"r","model":"m","x":{nested}}}"#);
    depth_cli(&mut oracle, "validate", &row);
    oracle.finish(&[("main_depth", 1)]);
}

#[test]
// eci_tuning.py: def main(argv=None)
fn status_source_and_comparability() {
    let binary = checkout_bin::binary("eci-tuning");
    let home = tool_checkout::FixtureDir::new("eci-status-");
    fs::write(
        home.0.join("dataset.json"),
        r#"{"runs":[],"items":[],"schema_version":1,"ingested_at":"then"}"#,
    )
    .unwrap();
    for directory in [&home.0, &home.0.join("absent")] {
        for class in [
            None,
            Some("baseline_protocol"),
            Some("pipeline_configured"),
            Some("published_reference"),
            Some("unclassified"),
        ] {
            let mut arguments = vec!["status"];
            if let Some(class) = class {
                arguments.extend(["--comparability", class]);
            }
            let expected = python(&home.0, "0")
                .env("AGIW_ECI_TUNING_DATASET_DIR", directory)
                .args([
                    "-c",
                    include_str!("../non_utf8/oracle.pyfragment"),
                    ROOT,
                    "eci_tuning",
                ])
                .args(&arguments)
                .output()
                .unwrap();
            let actual = Command::new(binary.path())
                .args(&arguments)
                .env_clear()
                .env("HOME", &home.0)
                .env("AGIW_ECI_TUNING_CONFIG", home.0.join("policy.json"))
                .env("AGIW_ECI_TUNING_DATASET_DIR", directory)
                .current_dir(&home.0)
                .output()
                .unwrap();
            assert_eq!(actual.status.code(), expected.status.code());
            assert_eq!(actual.stderr, expected.stderr);
            if class.is_none() {
                assert_eq!(actual.stdout, expected.stdout);
            }
        }
    }
}

#[test]
// eci_tuning.py: def main(argv=None)
fn subcommands_and_abbreviations() {
    let mut oracle = Oracle::new();
    let mut rng = rng(8);
    let file = oracle.home.join("dataset.json");
    fs::write(
        &file,
        r#"{"runs":[],"items":[],"schema_version":1,"ingested_at":"then"}"#,
    )
    .unwrap();
    let input = file.to_str().unwrap();
    let missing = oracle.home.join("absent.json");
    let other = missing.to_str().unwrap();
    let fixed: &[&[&str]] = &[
        &[],
        &["--help"],
        &["--unknown"],
        &["unknown"],
        &["--", "validate", input],
        &["--help", "ingest"],
        &["ingest", "--help"],
        &["validate", "-h"],
        &["rank", "--help"],
        &["recommend", "-h"],
        &["apply", "--help"],
        &["status", "-h"],
        &["ingest"],
        &["validate"],
        &["rank"],
        &["recommend"],
        &["apply"],
        &["status"],
        &["validate", other],
        &["apply", input, "--write"],
        &["apply", "--config", other, "--write", input],
        &["ingest", input, "--c", "baseline_protocol"],
        &["ingest", input, "--comparability=bad"],
        &["apply", "--c", other, input],
        &["apply", "--co", input],
        &["validate", "--manifest"],
        &["rank", "--output", other],
        &["status", "--", input],
        &["validate", input, "--comparability", "unclassified", input],
        &["validate", "--comparability", "unclassified", input, input],
        &["ingest", "--output"],
        &["validate", input, "--", input],
        &["validate", "--m", other, input],
        &["ingest", "--comparability=", input],
        &["apply", "--write=false", input],
        &["ingest", "--comp", "bad", input],
    ];
    for argv in fixed {
        cli(&mut oracle, argv, 80);
    }
    let commands = ["ingest", "validate", "rank", "recommend", "apply", "status"];
    for _ in 0..cases() {
        let command = *rng.choice(&commands);
        let mut args = vec![command];
        let width = 20 + rng.below(129);
        let hint = *rng.choice(&e::CLASSES);
        match rng.below(10) {
            0 => args.push("--help"),
            1 => args.extend(["--comparability", hint, input]),
            2 => args.extend([input, input, "--comp", hint]),
            3 => args.extend([input, "--comp", hint, other]),
            4 => args.extend(["--comparability", "unknown", input]),
            5 => args.extend(["--", input, other]),
            6 => args.extend(["--com", hint, input, input]),
            7 => args.extend([input, "--invalid", input]),
            8 => args.extend([
                "--comparability=unclassified",
                input,
                "--comparability",
                hint,
            ]),
            _ => args.extend([input, "--help"]),
        }
        cli(&mut oracle, &args, width);
    }
    assert!(!missing.exists());
    assert!(!oracle.home.join("policy.json").exists());
    oracle.finish(&[("main", fixed.len() + cases())]);
}

#[test]
// eci_tuning.py: def main(argv=None)
fn manifest_and_private_errors() {
    let mut oracle = Oracle::new();
    let home = oracle.home.clone();
    let results = home.join("results.json");
    let manifest = home.join("run_manifest.json");
    let source = results.to_str().unwrap();
    let attached = manifest.to_str().unwrap();
    let dir = home.join("different");
    fs::create_dir(&dir).unwrap();
    let different = dir.join("run_manifest.json");
    let raw = r#"{"results":[{"model_id":"model","run_id":"run","status":"COMPUTED","diagnostic_status":"PASS"}]}"#;
    fs::write(&results, raw).unwrap();
    let manifests = [
        r#"{"status":"COMPUTED"}"#,
        r#"{"status":"COMPUTED","run_id":"other"}"#,
        r#"{"status":"COMPUTED","local_identity_map":{"other":"M"}}"#,
        r#"{"status":"COMPUTED","local_identity_map":{"model":"M"}}"#,
        r#"{"status":"COMPUTED","diagnostic_status":"FAIL"}"#,
        r#"{"status":"COMPUTED","sampling":{"ci_level":0.95}}"#,
        r#"{"status":"NOT_COMPUTED"}"#,
        r#"{"status":"INVALID"}"#,
        r#"{"status":"COMPUTED","diagnostic_status":"PASS"}"#,
    ];
    for content in manifests {
        fs::write(&manifest, content).unwrap();
        cli(&mut oracle, &["ingest", source, "--manifest", attached], 80);
    }
    fs::copy(&manifest, &different).unwrap();
    cli(
        &mut oracle,
        &[
            "validate",
            source,
            "--manifest",
            different.to_str().unwrap(),
        ],
        80,
    );
    cli(
        &mut oracle,
        &["validate", source, source, "--manifest", attached],
        80,
    );
    cli(&mut oracle, &["validate", "--manifest", attached], 80);
    let inputs = &[
        r#"{"results":[{"model_id":"model","run_id":"run"}]}"#,
        r#"{"run_id":"run","model":"model"}"#,
        r#"{"results":[]}"#,
        r#"{"results":[{"model_id":"one"},{"model_id":"two"}]}"#,
        r#"{"model":"private payload","run_id":"x","status":"FAILED","eci_p95":3}"#,
        r#"{"model":"hidden","model":"duplicate"}"#,
        r#"{"model":"private","#,
    ];
    for content in inputs {
        fs::write(&results, content).unwrap();
        cli(&mut oracle, &["ingest", source, "--manifest", attached], 80);
    }
    fs::write(
        &results,
        r#"{"model":"M","run_id":"r","reasoning_budget":NaN}"#,
    )
    .unwrap();
    cli(&mut oracle, &["ingest", source], 80);
    fs::write(&results, raw).unwrap();
    cli(
        &mut oracle,
        &["ingest", source, "--output", dir.to_str().unwrap()],
        80,
    );
    oracle.finish(&[("main", manifests.len() + inputs.len() + 5)]);
}

#[test]
// eci_tuning.py: def main(argv=None)
fn invalid_default_precedes_argument_parsing() {
    const SCRIPT: &str = r#"
import sys
sys.tracebacklimit = 0
sys.path.insert(0, sys.argv[1])
import eci_tuning
sys.exit(eci_tuning.main(sys.argv[2:]))
"#;
    let bad = "~definitely_no_such_agiw_user_12345/x";
    if std::env::var("AGIW_ECI_TEST_CHILD").as_deref() == Ok("invalid-default") {
        assert_eq!(std::env::var("AGIW_ECI_TUNING_CONFIG").as_deref(), Ok(bad));
        let args = [
            "validate".to_owned(),
            "test_support/eci_tuning/results.json".to_owned(),
        ];
        assert_eq!(
            e::main(&args, Some("80"), &std::env::current_dir().unwrap()),
            (
                1,
                String::new(),
                "RuntimeError: Could not determine home directory.\n".to_owned()
            )
        );
        return;
    }
    let mut oracle = Oracle::new();
    let source = oracle.copy("test_support/eci_tuning/results.json");
    let input = source.to_str().unwrap();
    let policy = oracle.home.join("explicit.json");
    for argv in [
        vec!["validate", input],
        vec!["--help"],
        vec!["apply", input, "--config", policy.to_str().unwrap()],
    ] {
        let args = argv.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        let actual = e::main_with(
            &args,
            Some("80"),
            frozen,
            Some(Path::new(bad)),
            &oracle.home,
        );
        let checked = e::try_main_with(
            &args,
            Some("80"),
            frozen,
            Some(Path::new(bad)),
            &oracle.home,
        );
        oracle.check(
            "main",
            vec![Value::Array(argv.iter().map(s).collect()), s("80"), s(bad)],
            checked.map(|(code, _, _)| num(code as usize)),
        );
        for seed in SEEDS {
            let mut child = ChildGuard(
                python(&oracle.home, seed)
                    .args(["-c", SCRIPT, ROOT])
                    .args(&argv)
                    .env("AGIW_ECI_TUNING_CONFIG", bad)
                    .stdin(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            let code = child.0.wait().unwrap().code().unwrap();
            let out = std::io::read_to_string(child.0.stdout.take().unwrap()).unwrap();
            let err = std::io::read_to_string(child.0.stderr.take().unwrap()).unwrap();
            assert_eq!(code, 1);
            assert_eq!(err, "RuntimeError: Could not determine home directory.\n");
            assert_eq!(actual, (code as u8, out, err));
        }
    }
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli_tests::invalid_default_precedes_argument_parsing",
            ])
            .env_clear()
            .env("HOME", &oracle.home)
            .env("TMPDIR", &oracle.home)
            .env("AGIW_ECI_TUNING_CONFIG", bad)
            .env("AGIW_ECI_TEST_CHILD", "invalid-default")
            .current_dir(&oracle.home)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    assert!(child.0.wait().unwrap().success());
    oracle.finish(&[("main", 3)]);
}

#[test]
// eci_tuning.py: def main(argv=None)
fn surrogate_policy_and_manifest() {
    use agiw_orchestrator_mcp::python_str::{fsdecode, fsencode};
    let mut oracle = Oracle::new();
    let mut name = fsdecode(oracle.home.as_os_str()) + "/policy";
    name.push_codepoint(0xdcff);
    let policy = PathBuf::from(fsencode(&name).unwrap());
    let (code, out, err) = e::try_main_with(
        &["apply".to_owned()],
        Some("80"),
        frozen,
        Some(&policy),
        &oracle.home,
    )
    .unwrap();
    oracle.compare(
        "main",
        vec![Value::Array(vec![s("apply")]), s("80"), s(name)],
        Ok(Value::Array(vec![num(usize::from(code)), Value::Null])),
        out,
        err,
    );
    let results = oracle.home.join("results.json");
    let manifest = oracle.home.join("run_manifest.json");
    fs::write(
        &results,
        r#"{"results":[{"model_id":"model\ud800","status":"OK"}]}"#,
    )
    .unwrap();
    for ids in [r#"{"model\ud800":1}"#, r#""prefix model\ud800 suffix""#] {
        fs::write(
            &manifest,
            format!(r#"{{"status":"NOT_COMPUTED","local_identity_map":{ids}}}"#),
        )
        .unwrap();
        cli(
            &mut oracle,
            &[
                "validate",
                results.to_str().unwrap(),
                "--manifest",
                manifest.to_str().unwrap(),
            ],
            80,
        );
    }
    oracle.finish(&[("main", 3)]);
}

#[test]
// eci_tuning.py: def main(argv=None)
fn uncaught_input_errors() {
    let home = tool_checkout::FixtureDir::new("eci-input-");
    let binary = checkout_bin::binary("eci-tuning");
    fs::write(home.0.join("input.csv"), "x".repeat(131073)).unwrap();
    fs::write(home.0.join("input.json"), "[]").unwrap();
    fs::write(
        home.0.join("manifest.json"),
        r#"{"status":"COMPUTED","sampling":1}"#,
    )
    .unwrap();
    for args in [
        &["validate", "input.csv"][..],
        &["validate", "input.json", "--manifest", "manifest.json"],
    ] {
        let expected = python(&home.0, "0")
            .args([
                "-c",
                include_str!("../non_utf8/oracle.pyfragment"),
                ROOT,
                "eci_tuning",
            ])
            .args(args)
            .output()
            .unwrap();
        let actual = Command::new(binary.path())
            .args(args)
            .env_clear()
            .env("HOME", &home.0)
            .current_dir(&home.0)
            .output()
            .unwrap();
        assert_eq!(expected.status.code(), Some(1));
        assert_eq!(actual, expected);
    }
}

#[test]
// eci_tuning.py: def add_fast(row)
fn fast_record_copy_depth() {
    let mut oracle = Oracle::new();
    for depth in [496, 497, 550] {
        for (open, close) in [("[", "]"), (r#"{"x":"#, "}")] {
            let nested = open.repeat(depth) + "0" + &close.repeat(depth);
            let row =
                format!(r#"{{"schema_version":1,"runs":[],"items":[],"fast_checks":[{nested}]}}"#);
            depth_cli(&mut oracle, "validate", &row);
        }
    }
    oracle.finish(&[("main_depth", 6)]);
}
