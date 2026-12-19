#[path = "../oracle_io/child.rs"]
pub mod child;
#[path = "../oracle_io/python.rs"]
mod python;
use child::Process;
pub use python::python;
use std::io::Write;
use std::process::Command;

// CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
pub fn run(command: &mut Command, input: &str) -> String {
    let mut process = Process::spawn(command);
    let mut stdin = process.child.0.stdin.take().expect("oracle stdin");
    let stdout = process.child.0.stdout.take().expect("oracle stdout");
    let (write, read) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input.as_bytes()));
        let output = std::io::read_to_string(stdout);
        (writer.join().expect("oracle writer panicked"), output)
    });
    if let Err(error) = write {
        process.fail(format_args!("write request: {error:?}"));
    }
    let output = read.unwrap_or_else(|error| process.fail(format_args!("read reply: {error:?}")));
    process.check();
    output
}
