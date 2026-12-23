pub mod child;
mod python;
use child::Process;
pub use python::{python, resolve};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{ChildStdout, Command};

pub struct Oracle {
    process: Process,
    output: BufReader<ChildStdout>,
}

impl Oracle {
    // CPython 3.13, Lib/subprocess.py: def __init__(self, args, ...)
    pub fn new(command: &mut Command) -> Self {
        let mut process = Process::spawn(command);
        let output = BufReader::new(process.child.0.stdout.take().expect("oracle stdout"));
        Self { process, output }
    }

    // CPython 3.13, Lib/subprocess.py: def _execute_child(self, args, ...)
    pub fn id(&self) -> u32 {
        self.process.child.0.id()
    }

    // CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
    pub fn ask(&mut self, request: &str) -> String {
        let input = self.process.child.0.stdin.as_mut().expect("oracle stdin");
        if let Err(error) = writeln!(input, "{request}").and_then(|()| input.flush()) {
            self.process.fail(format_args!("write request: {error:?}"));
        }
        self.read()
    }

    // CPython 3.13, Lib/subprocess.py: def _communicate(self, input, endtime, orig_timeout)
    pub fn read(&mut self) -> String {
        let mut line = String::new();
        match self.output.read_line(&mut line) {
            Ok(0) => self.process.fail("EOF before oracle reply"),
            Ok(_) if !line.ends_with('\n') => self.process.fail("incomplete oracle reply"),
            Ok(_) => line,
            Err(error) => self.process.fail(format_args!("read reply: {error:?}")),
        }
    }

    // CPython 3.13, Lib/subprocess.py: def __exit__(self, exc_type, value, traceback)
    pub fn finish(&mut self) {
        drop(self.process.child.0.stdin.take());
        let mut extra = String::new();
        if let Err(error) = self.output.read_to_string(&mut extra) {
            self.process
                .fail(format_args!("read remaining stdout: {error:?}"));
        }
        self.process.check();
        assert_eq!(extra, "");
    }
}
