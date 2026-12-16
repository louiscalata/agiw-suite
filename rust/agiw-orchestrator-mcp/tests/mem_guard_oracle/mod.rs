use std::io::Read;
use std::process::Child;

pub struct Oracle(pub Child);

impl Drop for Oracle {
    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

impl Oracle {
    // CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
    pub fn output(mut self) -> String {
        let mut text = String::new();
        self.0
            .stdout
            .take()
            .expect("oracle stdout")
            .read_to_string(&mut text)
            .expect("read oracle");
        assert!(self.0.wait().expect("wait for Python oracle").success());
        text
    }
}
