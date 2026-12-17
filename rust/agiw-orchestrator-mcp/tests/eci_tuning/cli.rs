use super::*;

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
