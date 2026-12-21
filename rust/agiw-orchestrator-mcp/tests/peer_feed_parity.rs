mod checkout;
#[path = "peer_feed/control.rs"]
mod control;
#[path = "peer_feed/files.rs"]
mod files;
use suite_oracle::{fuzz_support, oracle_io as interpreter};
#[path = "peer_feed/presence.rs"]
mod presence;
#[path = "peer_feed/publisher.rs"]
mod publisher;
#[path = "peer_feed/readers.rs"]
mod readers;
pub mod suite_oracle;
#[path = "peer_feed/summary.rs"]
mod summary;

use agiw_orchestrator_mcp::json::{self, Parsed, PyStr, Value};
use agiw_orchestrator_mcp::peer_feed::*;
use agiw_orchestrator_mcp::process::{run, Outcome};
use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

struct TempDir(PathBuf);

impl TempDir {
    // CPython 3.13, Lib/tempfile.py: def __enter__(self)
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove fixture directory");
    }
}

// CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
fn temp() -> TempDir {
    TempDir(mkdtemp("agiw-feed-").expect("mkdtemp"))
}

// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
fn rng() -> fuzz_support::XorShift64Star {
    let seed =
        std::env::var("AGIW_FUZZ_SEED").map_or(0xb035_8e79_cea7_7d23, |s| s.parse().expect("seed"));
    fuzz_support::XorShift64Star::new(seed)
}

// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
fn cases() -> usize {
    std::env::var("AGIW_FUZZ_CASES").map_or(256, |s| s.parse().expect("case count"))
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
fn surrogate(code: usize) -> PyStr {
    let Parsed::Value(Value::String(s)) =
        &mut json::loads(&format!(r#""\u{code:04x}""#), json::LOADS)
    else {
        panic!("surrogate fixture")
    };
    std::mem::take(s)
}

// peer_feed.py: def failure_reason(exc)
fn outcome(result: FeedResult<Value>) -> Value {
    Value::Array(match result {
        Ok(v) => vec![v, Value::Null, Value::Null],
        Err(e) => vec![
            Value::Null,
            Value::string(e.code()),
            Value::String(e.message),
        ],
    })
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
fn oracle(fragment: &str, home: &Path, cases: &[Value]) -> Vec<Value> {
    let inputs = temp();
    let path = inputs.path().join("cases");
    fs::write(
        &path,
        json::dumps(&Value::Array(cases.to_vec()), json::DUMPS_COMPACT),
    )
    .expect("fixture inputs");
    let script = format!(
        "{}\n{fragment}\n{}",
        include_str!("peer_feed/start.pyfragment"),
        include_str!("peer_feed/run.pyfragment")
    );
    let home_str = home.to_str().expect("UTF-8").to_owned();
    let result = run(
        &[
            interpreter::python().to_str().expect("python3 path").into(),
            "-I".into(),
            "-B".into(),
            "-c".into(),
            script,
            concat!(env!("CARGO_MANIFEST_DIR"), "/../..").into(),
            path.to_str().expect("UTF-8").into(),
        ],
        Some(home),
        &[
            ("PATH".into(), std::env::var("PATH").expect("PATH")),
            ("HOME".into(), home_str.clone()),
            ("TMPDIR".into(), home_str),
        ],
        Duration::from_secs(60),
    );
    let Outcome::Exited {
        code,
        stdout,
        stderr,
    } = result
    else {
        panic!("{result:?}")
    };
    assert_eq!(code, Some(0), "oracle stderr: {stderr}");
    assert_eq!(stderr, "");
    let Parsed::Value(Value::Array(results)) = &mut json::loads(&stdout, json::LOADS) else {
        panic!("unexpected oracle output")
    };
    assert_eq!(results.len(), cases.len());
    std::mem::take(results)
}
