use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

#[test]
// eci_tuning.py: def read_policy(path=None)
fn policies_and_routes() {
    let mut oracle = Oracle::new();
    let home = oracle.home.clone();
    let mut rng = rng(6);
    let paths = [
        None,
        Some("~/target.json"),
        Some(""),
        Some("./a//b"),
        Some("~"),
        Some(home.to_str().unwrap()),
    ];
    for value in paths {
        let result = e::policy_path_with(value, home.to_str()).map(|path| path_value(&path));
        oracle.check("policy_path", vec![value.map_or(Value::Null, s)], result);
    }
    let target = home.join("policy.json");
    let fixed = [
        "",
        "{",
        "[]",
        "null",
        r#"{"schema_version":true,"routes":{}}"#,
        r#"{"schema_version":1,"routes":{"general":null}}"#,
        r#"{"schema_version":1,"routes":[]}"#,
        r#"{"schema_version":1,"schema_version":1,"routes":{}}"#,
        r#"{"schema_version":1,"routes":{"coding":{"status":"NOT_APPLIED"}}}"#,
        r#"{"schema_version":1,"routes":{"other":123,"reasoning":{"status":"NOT_COMPUTED"},"coding":{"status":"UNKNOWN"}}}"#,
        r#"{"schema_version":1,"routes":{"general":{"machine":"pc","status":"PROVISIONAL","private":7}}}"#,
    ];
    let count = fixed.len() + cases() + 1;
    for i in 0..count {
        let task = if i <= fixed.len() {
            "general"
        } else {
            rng.choice(&["general", "coding", "reasoning", "other"])
        };
        if i > 0 && i <= fixed.len() {
            fs::write(&target, fixed[i - 1]).unwrap();
        }
        if i > fixed.len() {
            let status = s(rng.choice(&[
                "PROVISIONAL",
                "NOT_COMPUTED",
                "UNKNOWN",
                "NOT_RUN",
                "COMPUTED",
            ]));
            let route = Value::object(vec![
                ("machine", s(rng.choice(&["pc", "mac", "PC"]))),
                ("status", status),
                ("model", s(soup(&mut rng, 4))),
            ]);
            save(
                &target,
                &Value::object(vec![
                    ("schema_version", num(1)),
                    ("routes", Value::object(vec![(task, route)])),
                ]),
            );
        }
        let read = e::read_policy_from(Some(&target), &oracle.home);
        let policy = read.clone().unwrap_or_else(|_| parse(r#"{"routes":[]}"#));
        oracle.check("read_policy", vec![path_value(&target)], read);
        let machine = if i <= fixed.len() {
            s("PC")
        } else {
            rng.choice(&[s("pc"), s("PC"), s("mac"), Value::Null])
                .clone()
        };
        let selected = e::select_route(task, &machine, Some(&policy), &oracle.home);
        oracle.check("select_route", vec![s(task), machine, policy], selected);
    }
    oracle.finish(&[
        ("policy_path", paths.len()),
        ("read_policy", count),
        ("select_route", count),
    ]);
}

// eci_tuning.py: def apply_policy(data, target, write=False)
fn apply(oracle: &mut Oracle, path: &Path, write: bool, proposed: Option<&Value>) {
    let data = parse(r#"{"schema_version":1,"runs":[],"items":[]}"#);
    let before = fs::read(path).ok();
    let mut args = vec![data.clone(), path_value(path), Value::Bool(write)];
    let result = if let Some(policy) = proposed {
        args.push(policy.clone());
        e::apply_policy_with(&data, path, write, |_| Ok(policy.clone()))
    } else {
        e::apply_policy(&data, path, write)
    };
    let after = fs::read(path).ok();
    if after != before {
        assert!(write && proposed.is_some());
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        if let Some(bytes) = before {
            fs::write(path, bytes).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }
    oracle.check(
        "apply_policy",
        args,
        result.map(|diff| {
            Value::Array(vec![
                Value::string(diff),
                after.map_or(Value::Null, |bytes| {
                    Value::string(String::from_utf8(bytes).unwrap())
                }),
            ])
        }),
    );
}

#[test]
// eci_tuning.py: def apply_policy(data, target, write=False)
fn preview_and_atomic_write() {
    let mut oracle = Oracle::new();
    let target = oracle.home.join("policy.json");
    let proposed = oracle.fixture("proposed");
    apply(&mut oracle, &target, true, None);
    symlink(oracle.home.join("missing.json"), &target).unwrap();
    apply(&mut oracle, &target, true, None);
    fs::remove_file(&target).unwrap();
    for contents in ["[3]", "{", "{\"routes\":false}", "{}"] {
        fs::write(&target, contents).unwrap();
        apply(&mut oracle, &target, false, None);
    }
    apply(
        &mut oracle,
        &target.with_file_name("nested").join("policy.json"),
        true,
        Some(&proposed),
    );
    fs::write(&target, r#"{"routes":42}"#).unwrap();
    apply(&mut oracle, &target, true, Some(&proposed));
    let mut rng = rng(7);
    let n = cases() + 4;
    for i in 0..n {
        let mut value = parse(
            r#"{"schema_version":1,"note":"retained","routes":{"custom":{"model":"other"}},"nisi_mac":{"author":"resident-a","reviewer":"resident-b"}}"#,
        );
        if i > 0 {
            let lines = if i == 1 { 210 } else { rng.below(20) };
            for k in 0..lines {
                value.set(format!("user_{k}"), s(soup(&mut rng, 3)));
            }
            if i % 2 == 0 {
                value.set("runtime_activation", s("previous"));
            }
        }
        fs::write(
            &target,
            if i % 3 == 0 {
                json::dumps(&value, json::DUMPS_DEFAULT_SORTED)
            } else {
                json::dumps(
                    &value,
                    json::Dumps {
                        separators: json::INDENTED,
                        indent: Some(2),
                        sort_keys: false,
                    },
                ) + "\n"
            },
        )
        .unwrap();
        apply(&mut oracle, &target, false, Some(&proposed));
        apply(&mut oracle, &target, true, Some(&proposed));
        apply(&mut oracle, &target, true, Some(&proposed));
        let saved = e::load(&target).unwrap();
        for key in ["nisi_mac", "note"] {
            assert_eq!(at(&saved, key), at(&value, key));
        }
        assert!(at(&saved, "routes").contains_key("custom"));
    }
    assert!(fs::read_dir(&oracle.home).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".eci-policy-")));
    oracle.finish(&[("apply_policy", 8 + 3 * n)]);
}

#[test]
// eci_tuning.py: def policy_path()
fn named_user_policy_paths() {
    let mut oracle = Oracle::new();
    for config in [
        "~definitely_no_such_agiw_user_12345/x",
        "~root/x",
        "~root",
        "~root//./a/../b",
    ] {
        let result = e::policy_path_with(Some(config), oracle.home.to_str());
        oracle.check(
            "policy_path",
            vec![s(config)],
            result.map(|path| path_value(&path)),
        );
    }
    oracle.finish(&[("policy_path", 4)]);
}

#[test]
// eci_tuning.py: def policy_path()
fn passwd_home_fallback() {
    let mut oracle = Oracle::new();
    for config in [None, Some("~"), Some("~/x"), Some("~root/x")] {
        let result = e::policy_path_with(config, None);
        oracle.check(
            "policy_path",
            vec![config.map_or(Value::Null, s), Value::Null],
            result.map(|path| path_value(&path)),
        );
    }
    oracle.finish(&[("policy_path", 4)]);
}

#[test]
// eci_tuning.py: def read_policy(path=None)
fn read_policy_parent_loop() {
    let mut oracle = Oracle::new();
    symlink("loop", oracle.home.join("loop")).unwrap();
    for name in ["missing.json", "loop/policy.json"] {
        let path = oracle.home.join(name);
        let result = e::read_policy_from(Some(&path), &oracle.home);
        oracle.check("read_policy", vec![path_value(&path)], result);
    }
    oracle.finish(&[("read_policy", 2)]);
}

#[test]
// eci_tuning.py: def apply_policy(data, target, write=False)
fn apply_policy_parent_loop() {
    let mut oracle = Oracle::new();
    symlink("loop", oracle.home.join("loop")).unwrap();
    for name in ["missing.json", "loop/policy.json"] {
        let path = oracle.home.join(name);
        let data = Value::Object(vec![]);
        oracle.check(
            "apply_policy",
            vec![data.clone(), path_value(&path), Value::Bool(false)],
            e::apply_policy(&data, &path, false).map(s),
        );
    }
    oracle.finish(&[("apply_policy", 2)]);
}
