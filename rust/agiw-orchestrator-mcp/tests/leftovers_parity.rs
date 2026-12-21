pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Float, Null};
use agiw_orchestrator_mcp::mem_guard_probes::{ProbeOptions, Probes};
use agiw_orchestrator_mcp::{
    agiw_status, fleet, fleet_local_pilot as pilot, fleet_repo_patch as repo, free_pool_call,
    mem_guard_common, mem_guard_events, process,
};
use std::cell::Cell;
use std::fs;
use std::io::{self, Read, Write};
use std::time::Duration;
use suite_oracle::{corpus, soup, Oracle};

const ORACLE: &str = include_str!("leftovers.pyfragment");

#[test]
// agiw/fleet_repo_patch.py: def _last_patch(patcher), def _clean_edit_text(text), def _parse_diff_limits(diff_text, max_changed_lines, diff_bytes=None)
fn patch_diagnostics() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, cases) = corpus(64);
    let values = [
        Null,
        Bool(false),
        num(1),
        s("bad"),
        Array(vec![num(1)]),
        Value::object(vec![]),
        Value::object(vec![("changed", Bool(true))]),
    ];
    let blanks = ["", "\t", "\u{1c}", "\u{a0}", " \n\t\n"];
    for index in 0..values.len() + cases {
        let last = values.get(index).unwrap_or_else(|| rng.choice(&values));
        let diagnostics = repo::Diagnostics {
            last: Some(last.clone()),
            ..Default::default()
        };
        let pad = rng.choice(&blanks);
        let tail = rng.choice(&["", "```", "text", "\t```\n"]);
        let text = s(format!("{pad}\n```diff\n{pad}\n{tail}\n{pad}"));
        let diff = format!(
            "--- a\n+++ b\n@@ x\n-λ\n{}",
            "+added\n".repeat(rng.below(6))
        );
        let maximum = if index < values.len() {
            0
        } else {
            rng.below(8)
        };
        let size = (index % 2 == 0).then(|| rng.below(256));
        let refusal = match repo::parse_diff_limits(&diff.as_str().into(), Some(maximum), size) {
            Ok(()) => Null,
            Err(e) => Array(vec![
                s(e.code),
                num(e.diff_bytes),
                num(e.changed_lines),
                e.excerpt.map_or(Null, s),
            ]),
        };
        let actual = Array(vec![
            diagnostics.last_patch().cloned().unwrap_or(Null),
            s(repo::clean_edit_text(&text).unwrap()),
            refusal,
        ]);
        let request = Array(vec![
            s("patch"),
            last.clone(),
            text,
            s(diff),
            num(maximum),
            size.map_or(Null, num),
        ]);
        assert_eq!(actual, oracle.ask(&request), "{request:?}");
    }
}

#[test]
// agiw/fleet_router_client.py: def _response_format(name, value), def _request_mode(name, value)
fn router_choices() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, cases) = corpus(48);
    let config = oracle.home.join(fleet::ROUTER_CONFIG);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let values = [
        Null,
        s("json-object"),
        s("json-schema"),
        s("chat"),
        s("completion-grammar"),
        Bool(false),
        num(1),
        Array(vec![]),
    ];
    let result = |v: Result<Value, pilot::PilotError>| {
        v.unwrap_or_else(|e| Array(vec![s(e.code), s(e.message)]))
    };
    for lane in [
        "{}",
        r#"{"response_format":"json-schema","request_mode":"completion-grammar"}"#,
        "false",
    ] {
        fs::write(&config, format!(r#"{{"lanes":{{"lane":{lane}}}}}"#)).unwrap();
        for index in 0..values.len() + cases {
            let format = values.get(index).unwrap_or_else(|| rng.choice(&values));
            let mode = values.get(index).unwrap_or_else(|| rng.choice(&values));
            let actual = Array(vec![
                result(pilot::response_format(&oracle.home, "lane", Some(format))),
                result(pilot::request_mode(&oracle.home, "lane", Some(mode))),
            ]);
            let request = Array(vec![s("choices"), format.clone(), mode.clone()]);
            assert_eq!(actual, oracle.ask(&request), "{lane} {request:?}");
        }
    }
}

#[test]
// agiw/free_pool_call.py: def _is_log_line(line)
fn log_lines() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, cases) = corpus(64);
    let lines = [
        "<13>1 [WARN]",
        "INFOx",
        "Feb  7 04:00:00",
        r#"{"ts":null}"#,
        r#"{"nested":{"time":1}}"#,
        r#"{"severity":"#,
    ];
    for line in lines
        .into_iter()
        .map(str::to_owned)
        .chain((0..cases).map(|_| soup(&mut rng, 14)))
    {
        let actual = Bool(free_pool_call::is_log_line(&line));
        assert_eq!(
            actual,
            oracle.ask(&Array(vec![s("log"), s(&line)])),
            "{line:?}"
        );
    }
}

struct Writer {
    saved: Vec<u8>,
    step: usize,
    limit: usize,
    fail: bool,
}

impl Write for Writer {
    // mem_guard_common.py: def _write_all(fd, data)
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let count = self.step.min(data.len()).min(self.limit - self.saved.len());
        if count == 0 && self.fail {
            return Err(io::Error::from_raw_os_error(5));
        }
        self.saved.extend_from_slice(&data[..count]);
        Ok(count)
    }

    // mem_guard_common.py: def _write_all(fd, data)
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
// mem_guard_common.py: def _write_all(fd, data)
fn partial_writes() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, cases) = corpus(64);
    let fixed = [
        (0, 1, 0, false),
        (8, 1, 8, false),
        (8, 3, 0, false),
        (8, 2, 5, false),
        (8, 3, 4, true),
    ];
    let bytes = |data: &[u8]| Array(data.iter().map(|&b| num(b.into())).collect());
    for index in 0..fixed.len() + cases {
        let (len, step, limit, fail) = fixed.get(index).copied().unwrap_or_else(|| {
            (
                rng.below(48),
                rng.below(9),
                rng.below(48),
                rng.below(2) == 1,
            )
        });
        let data: Vec<u8> = (0..len).map(|_| rng.next_u64() as u8).collect();
        let mut writer = Writer {
            saved: Vec::new(),
            step,
            limit,
            fail,
        };
        let error = match mem_guard_common::write_all(&mut writer, &data) {
            Ok(()) => Null,
            Err(mem_guard_common::Error::OSError {
                errno, strerror, ..
            }) => Array(vec![
                Value::integer(errno.into()),
                if errno == 28 { s(strerror) } else { Null },
            ]),
            Err(error) => panic!("{error:?}"),
        };
        let request = Array(vec![
            s("write"),
            bytes(&data),
            num(step),
            num(limit),
            Bool(fail),
        ]);
        assert_eq!(
            Array(vec![bytes(&writer.saved), error]),
            oracle.ask(&request),
            "{request:?}"
        );
    }
}

#[test]
// mem_guard_events.py: def __init__(self, path, clock=None, max_bytes=JOURNAL_MAX)
fn journal_options() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, cases) = corpus(12);
    let empty = Value::object(vec![]);
    let maximum = mem_guard_events::JOURNAL_MAX;
    let result = mem_guard_events::journal_write(std::path::Path::new(""), &empty, 1.0, maximum);
    let request = Array(vec![s("journal"), Null, num(maximum), Float(1.0), empty]);
    assert_eq!(Bool(result.unwrap()), oracle.ask(&request));
    for index in 0..cases + 2 {
        let maximum = match index {
            0 => 0,
            1 => mem_guard_events::JOURNAL_MAX,
            _ => rng.below(65),
        };
        let now = rng.below(65536) as f64 / 1024.0;
        let event = Value::object(vec![("value", s(soup(&mut rng, 5)))]);
        let path = oracle
            .home
            .join("rust")
            .join(index.to_string())
            .join("events.jsonl");
        let write =
            |e: &Value| Bool(mem_guard_events::journal_write(&path, e, now, maximum).unwrap());
        let results = Array(vec![
            write(&Value::object(vec![("first", Bool(true))])),
            write(&event),
        ]);
        let rotated = path.with_extension("jsonl.1");
        let actual = Array(vec![
            results,
            s(fs::read_to_string(path).unwrap()),
            if rotated.exists() {
                s(fs::read_to_string(rotated).unwrap())
            } else {
                Null
            },
        ]);
        let request = Array(vec![
            s("journal"),
            num(index),
            num(maximum),
            Float(now),
            event,
        ]);
        assert_eq!(actual, oracle.ask(&request), "{request:?}");
    }
}

#[test]
// mem_guard_probes.py: class Probes, def __init__(self, *, sysctl=None, runner=None, **options)
fn injected_probes() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, cases) = corpus(32);
    for _ in 0..cases {
        let pressure = rng.below(6) as i32;
        let percent = rng.below(121) as i32 - 10;
        let probes = Probes::new(ProbeOptions {
            sysctl: Box::new(move |name, size| {
                assert_eq!(size, 8);
                let value = match name {
                    "kern.memorystatus_vm_pressure_level" => pressure,
                    "kern.memorystatus_level" => percent,
                    _ => panic!("unexpected probe"),
                };
                Some(value.to_ne_bytes().to_vec())
            }),
            runner: Box::new(|_, _, _| process::Outcome::TimedOut),
            ..Default::default()
        });
        let actual = Array(vec![
            probes.pressure().map_or(Null, Value::integer),
            probes.available_percent().map_or(Null, Value::integer),
        ]);
        let request = Array(vec![
            s("probes"),
            Value::integer(pressure.into()),
            Value::integer(percent.into()),
        ]);
        assert_eq!(actual, oracle.ask(&request), "{request:?}");
    }
}

struct Socket<'a> {
    data: &'a [u8],
    closed: &'a Cell<bool>,
}

impl Drop for Socket<'_> {
    // agiw_status.py: def close(self)
    fn drop(&mut self) {
        self.closed.set(true);
    }
}

impl Read for Socket<'_> {
    // agiw_status.py: def readinto(self, buffer)
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.data.read(buf)
    }
}

impl Write for Socket<'_> {
    // agiw_status.py: def _snapshot(port, timeout)
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    // agiw_status.py: def _snapshot(port, timeout)
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl agiw_status::Socket for Socket<'_> {
    // agiw_status.py: def readinto(self, buffer)
    fn timeout(&self, duration: Duration) -> io::Result<()> {
        assert!(!duration.is_zero());
        Ok(())
    }
}

#[test]
// agiw_status.py: def makefile(self, mode), def close(self)
fn deadline_reader_lifetime() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, cases) = corpus(16);
    let bodies = ["{}", "null", "bad", "[1]", ""];
    for index in 0..bodies.len() + cases {
        let body = bodies.get(index).unwrap_or_else(|| rng.choice(&bodies));
        let code = if index < bodies.len() || rng.below(2) == 1 {
            200
        } else {
            503
        };
        let response = format!(
            "HTTP/1.1 {code} reply\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let closed = Cell::new(false);
        let result = agiw_status::snapshot_with(0, 5.0, |_, _| {
            Ok(Socket {
                data: response.as_bytes(),
                closed: &closed,
            })
        })
        .unwrap_or_else(|e| s(e.message.as_ref()));
        let request = Array(vec![s("snapshot"), s(response)]);
        assert_eq!(
            Array(vec![result, Bool(closed.get())]),
            oracle.ask(&request),
            "{request:?}"
        );
    }
}
