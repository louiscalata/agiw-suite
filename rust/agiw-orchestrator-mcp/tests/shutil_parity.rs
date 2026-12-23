pub mod l18;

use agiw_orchestrator_mcp::{free_pool_lane::which, json::Value, urandom};
use std::{fs, os::unix::fs::PermissionsExt};

#[test]
// CPython 3.13, Lib/shutil.py: def which(cmd, mode=os.F_OK | os.X_OK, path=None)
fn executable_access() {
    let (seed, count) = l18::fuzz();
    let mut rng = l18::fuzz_support::XorShift64Star::new(seed);
    let tmp = l18::Temp(urandom::mkdtemp("which-").expect("mkdtemp"));
    let names = [
        "jev-task",
        "free_pool_call.py",
        "free_pool_call",
        "false",
        "node",
        "git",
        "nisi",
        "python3",
    ];
    let modes = [0o001, 0o010, 0o100, 0o000, 0o700];
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    for i in 0..names.len() * modes.len() + count {
        let (name, mode) = if i < names.len() * modes.len() {
            (names[i / modes.len()], modes[i % modes.len()])
        } else {
            (*rng.choice(&names), rng.below(0o1000) as u32)
        };
        let dir = tmp.0.join(i.to_string());
        fs::create_dir(&dir).unwrap();
        let file = dir.join(name);
        fs::File::create_new(&file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        let path = dir.to_str().unwrap();
        cases.push(Value::Array(vec![Value::string(name), Value::string(path)]));
        actual.push(which(name, Some(path)).map_or(Value::Null, Value::string));
    }
    let expected = l18::oracle(include_str!("shutil.pyfragment"), &cases);
    for (i, (got, want)) in actual.into_iter().zip(expected).enumerate() {
        assert_eq!(got, want, "seed {seed}, case {i}");
    }
}
