include!("../oracle_io/python.rs");
use std::process::Command;

pub const REQUIRED: &str = "3.13.18";

// CPython 3.13, Lib/platform.py: def python_version()
pub fn require_python() {
    let output = Command::new(python())
        .args([
            "-I",
            "-c",
            "import platform; print(platform.python_version())",
        ])
        .output()
        .expect("python3 is installed");
    assert!(
        output.status.success(),
        "python3 version probe: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let version = String::from_utf8(output.stdout).expect("ASCII");
    assert_eq!(
        version.trim(),
        REQUIRED,
        "the parity suites compare against CPython {REQUIRED}; put that python3 first on PATH"
    );
}
