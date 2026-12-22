use crate::fleet_repo_patch_live::suite_oracle::{self, oracle_io};
use crate::peer_link::crypto::hex;
use crate::process::{run_inherited_bytes, run_os, Output};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::process::Command;
use std::time::Duration;

// agiw/windows_worker.py: def find_generic_password(service)
fn check_account(expected: &str) {
    let expected = match expected {
        "RUNTIMEERROR" => Err("RUNTIMEERROR"),
        hex => Ok(hex.to_owned()),
    };
    let account = super::find_generic_password("fixture", |argv, timeout| {
        assert!(expected.is_ok(), "unexpected runner for {:?}", argv[3]);
        run_inherited_bytes(
            &[
                OsStr::new("/usr/bin/printf"),
                OsStr::new("%s"),
                OsStr::new(&argv[3]),
            ],
            timeout,
        )
    });
    assert_eq!(account.map(|bytes| hex(&bytes)), expected);
}

// agiw/windows_worker.py: def find_generic_password(service)
pub(super) fn compare(name: &str, fixed: &[&[u8]]) {
    if let Ok(expected) = std::env::var("AGIW_EXPECTED_ACCOUNT_HEX") {
        return check_account(&expected);
    }
    let temp = suite_oracle::Cleanup(crate::urandom::mkdtemp("agiw-account-").unwrap());
    let argv = [
        std::env::current_exe().unwrap().into_os_string(),
        "--exact".into(),
        std::thread::current().name().unwrap().into(),
    ];
    let (mut rng, count) = suite_oracle::corpus(8);
    let generated: Vec<Vec<u8>> = (0..count)
        .map(|_| {
            (0..rng.below(24))
                .map(|_| *rng.choice(b"./ab /\x80\xc3\xa9\xff"))
                .collect()
        })
        .collect();
    let mut failures = Vec::new();
    for (locale, mode) in [("C", "utf8=0"), ("en_US.UTF-8", "utf8=1")] {
        let mut oracle = oracle_io::Oracle::new(
            Command::new(oracle_io::python())
                .env_clear()
                .env("LC_ALL", locale)
                .current_dir(&temp.0)
                .args([
                    "-I",
                    "-B",
                    "-X",
                    mode,
                    "-c",
                    include_str!("../fleet_account.pyfragment"),
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
                ]),
        );
        let values = fixed
            .iter()
            .copied()
            .chain(generated.iter().map(Vec::as_slice));
        let cases = values.map(|value| {
            if name == "USER" {
                (Some(value), Some(temp.0.as_os_str().as_bytes()))
            } else {
                (Some(b"".as_slice()), Some(value))
            }
        });
        let missing = if name == "USER" {
            (None, Some(b"relative/h\xffome".as_slice()))
        } else {
            (None, None)
        };
        for (user, home) in cases.chain([missing]) {
            let mut env = vec![
                ("LC_ALL".into(), OsString::from(locale)),
                ("TMPDIR".into(), temp.0.clone().into_os_string()),
            ];
            let mut request = Vec::new();
            for (key, bytes) in [("USER", user), ("HOME", home)] {
                if let Some(bytes) = bytes {
                    env.push((key.into(), OsStr::from_bytes(bytes).to_owned()));
                    request.push(format!("{key}={}", hex(bytes)));
                }
            }
            let expected = oracle.ask(&request.join(" "));
            env.push((
                "AGIW_EXPECTED_ACCOUNT_HEX".into(),
                expected.trim_end().into(),
            ));
            match run_os(&argv, Some(&temp.0), &env, Duration::from_secs(20)) {
                Output::Exited {
                    code: Some(0),
                    stdout,
                    ..
                } if stdout.contains("1 passed") => {}
                outcome => failures.push(format!("{locale} {name} {outcome:?}")),
            }
        }
        oracle.finish();
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
