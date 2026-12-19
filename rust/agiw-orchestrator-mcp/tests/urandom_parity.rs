pub mod fuzz_support;
mod oracle_batch;

use agiw_orchestrator_mcp::urandom;
use std::fs::File;
use std::process::Command;

// CPython 3.13, Modules/posixmodule.c: os_urandom_impl
fn check_exhausted() {
    let mut files = Vec::new();
    loop {
        match File::open("/dev/null") {
            Ok(file) => files.push(file),
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(24));
                break;
            }
        }
        assert!(files.len() < 64);
    }
    for line in std::io::stdin().lines() {
        let expected = line.expect("Python result");
        let count = expected.split_once(' ').unwrap().0.parse().unwrap();
        let data = urandom::bytes(count);
        let text = urandom::token_hex(count);
        assert!(text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(format!("{count} {} {}", data.len(), text.len()), expected);
    }
}

#[test]
// CPython 3.13, Python/bootstrap_hash.c: _PyOS_URandom
fn random_bytes_at_descriptor_limit() {
    const CHILD: &str = "AGIW_URANDOM_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return check_exhausted();
    }
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x1294, |v| v.parse().expect("seed"));
    let cases = std::env::var("AGIW_FUZZ_CASES").map_or(32_usize, |v| v.parse().expect("cases"));
    let mut rng = fuzz_support::XorShift64Star::new(seed);
    let sizes: String = [1, 0, 32, 255, 256, 257, 512, 65537]
        .into_iter()
        .chain((0..cases).map(|_| rng.below(4097)))
        .map(|size| format!("{size}\n"))
        .collect();
    let python = oracle_batch::python();
    let args = ["-I", "-B", "-c", include_str!("urandom.pyfragment")];
    let expected = oracle_batch::run(Command::new(&python).env_clear().args(args), &sizes);
    assert_eq!(expected.lines().count(), sizes.lines().count());
    let output = oracle_batch::run(
        Command::new(python)
            .env_clear()
            .args(args)
            .env(CHILD, "1")
            .arg(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ]),
        &expected,
    );
    assert!(output.contains("test result: ok. 1 passed;"), "{output}");
}
