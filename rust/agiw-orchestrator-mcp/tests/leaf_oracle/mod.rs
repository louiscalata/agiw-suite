#[path = "../oracle_batch/mod.rs"]
mod oracle_batch;

pub use oracle_batch::run;
use std::process::Command;

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn compare(oracle: &str, input: &str, answers: Vec<String>) {
    let output = run(
        Command::new(oracle_batch::python())
            .args([
                "-I",
                "-B",
                "-c",
                oracle,
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            ])
            .env("HOME", std::env::var_os("HOME").expect("fixture HOME")),
        input,
    );
    assert_eq!(output.lines().count(), answers.len());
    for ((case, expected), actual) in input.lines().zip(output.lines()).zip(answers) {
        assert_eq!(actual, expected, "case {case:.2000}");
    }
}
