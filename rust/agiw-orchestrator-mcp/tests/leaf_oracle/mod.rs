use agiw_orchestrator_mcp::process::ChildGuard;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn run(command: &mut Command, input: &str) -> String {
    let mut child = ChildGuard(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start oracle"),
    );
    let mut stdin = child.0.stdin.take().expect("oracle stdin");
    let mut stdout = child.0.stdout.take().expect("oracle stdout");
    let mut output = String::new();
    std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(input.as_bytes()).expect("feed oracle"));
        stdout.read_to_string(&mut output).expect("oracle output");
    });
    assert!(
        child.0.wait().expect("wait for oracle").success(),
        "oracle failed"
    );
    output
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn compare(oracle: &str, input: &str, answers: Vec<String>) {
    let output = run(
        Command::new("python3").args([
            "-I",
            "-B",
            "-c",
            oracle,
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        ]),
        input,
    );
    assert_eq!(output.lines().count(), answers.len());
    for ((case, expected), actual) in input.lines().zip(output.lines()).zip(answers) {
        assert_eq!(actual, expected, "case {case:.2000}");
    }
}
