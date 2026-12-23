#[path = "../oracle_batch/mod.rs"]
mod oracle_batch;

pub use oracle_batch::{python, run};
use std::process::Command;

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn compare(oracle: &str, input: &str, answers: Vec<String>) {
    let mut command = Command::new(python());
    command.args([
        "-I",
        "-B",
        "-c",
        oracle,
        concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
    ]);
    match std::env::var_os("HOME") {
        Some(home) => command.env("HOME", home),
        None => command.env_remove("HOME"),
    };
    let output = run(&mut command, input);
    assert_eq!(output.lines().count(), answers.len());
    for ((case, expected), actual) in input.lines().zip(output.lines()).zip(answers) {
        assert_eq!(actual, expected, "case {case:.2000}");
    }
}
