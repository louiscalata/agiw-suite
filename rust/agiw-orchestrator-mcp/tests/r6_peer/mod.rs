use super::*;
use crate::fleet_repo_patch_live::suite_oracle::{corpus, Oracle};
use crate::peer_feed::control_response;
use crate::peer_link::client::response_head;
use std::cell::{Cell, RefCell};
use std::fs;

const SCRIPT: &str = include_str!("../r6_peer.pyfragment");

#[test]
// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn interim_responses() {
    let mut oracle = Oracle::new(include_str!("../peer_header_limit.pyfragment"));
    let (mut rng, cases) = corpus(24);
    for count in [0, 99, 100, 101]
        .into_iter()
        .chain((0..cases).map(|_| 96 + rng.below(9)))
    {
        for status in [200, 103] {
            let wire = format!(
                "{}HTTP/1.1 {status} OK\r\nContent-Length: 0\r\n\r\n",
                "HTTP/1.1 100 Continue\r\nX: v\r\n\r\n".repeat(count)
            );
            let want = oracle.ask(&Value::Array(vec![
                Value::string(&wire),
                Value::Bool(false),
            ]));
            let success =
                |code: u16| Value::Array(vec![Value::integer(code.into()), Value::string("")]);
            let client = match response_head(&mut wire.as_bytes()) {
                Ok((_, code, _, _)) => success(code),
                Err(e) => {
                    assert_eq!(e.code, "HTTPEXCEPTION");
                    Value::Array(vec![
                        Value::string("HTTPException"),
                        Value::String(e.message),
                    ])
                }
            };
            assert_eq!(client, want, "client {count}");
            let feed = match control_response(wire.as_bytes(), 64) {
                Ok((code, body)) => {
                    assert!(body.is_empty());
                    success(code)
                }
                Err(e) => Value::Array(vec![Value::string(e.class), Value::String(e.message)]),
            };
            assert_eq!(feed, want, "feed {count}");
        }
    }
}

thread_local! {
    static NAME: Cell<&'static str> = const { Cell::new("before") };
    static EVENTS: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

// peer_link.py: def lmstudio_status(base, host)
fn event(name: &str) {
    EVENTS.with_borrow_mut(|v| v.push(Value::string(name)));
}

// peer_link.py: def lmstudio_status(base, host)
fn name() -> String {
    event("host");
    NAME.get().into()
}

// peer_link.py: def lmstudio_status(base, host)
fn provider(case: &'static str, oracle: &mut Oracle) {
    let expected = oracle.ask(&Value::string(case));
    NAME.set("before");
    EVENTS.take();
    let linux = case.starts_with("linux");
    let path = oracle.home.join("agiw/linux-status.json");
    if case == "linux-file" {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"host":"file"}"#).unwrap();
    } else if path.exists() {
        fs::remove_file(path).unwrap();
    }
    let runtime = LocalRuntime {
        get: Arc::new(move |path, _, _| {
            event(path);
            NAME.set("after");
            Ok(match case {
                "fallback" if path == "/api/v0/models" => b"{}".to_vec(),
                "bad" => br#"{"data":[{}]}"#.to_vec(),
                _ => br#"{"data":[]}"#.to_vec(),
            })
        }),
        prompt: &mut |_| unreachable!(),
        wait_for_interrupt: &mut || unreachable!(),
        resolve: &mut |_| unreachable!(),
    };
    let args = RunArgs {
        state_dir: oracle.home.clone(),
        host: "mac".into(),
        name: String::new(),
        provider: if linux {
            Provider::Linux
        } else {
            Provider::LmStudio(String::new())
        },
        status_port: PyInt::from_i128(0),
        beacon_port: PyInt::from_i128(0),
    };
    let read = runtime
        .provider_with(
            &args,
            || Ok(name()),
            || {
                event("clock");
                1000.
            },
            || Some(oracle.home.clone()),
        )
        .unwrap();
    let observed = match read() {
        Ok(doc) => doc.get("host").unwrap().clone(),
        Err(e) => Value::String(e.message),
    };
    assert_eq!(
        Value::Array(vec![observed, Value::Array(EVENTS.take())]),
        expected,
        "{case}"
    );
}

#[test]
// peer_link.py: def lmstudio_status(base, host)
fn inventory_hostname() {
    let mut oracle = Oracle::new(SCRIPT);
    for case in ["direct", "fallback", "bad"] {
        provider(case, &mut oracle);
    }
}

#[test]
// peer_link.py: def linux_status(path=None)
fn observer_hostname() {
    let mut oracle = Oracle::new(SCRIPT);
    for case in ["linux-file", "linux-missing"] {
        provider(case, &mut oracle);
    }
}

#[test]
// peer_link.py: def _write_private(path, text)
fn private_close() {
    let mut oracle = Oracle::new(SCRIPT);
    let dir = oracle.home.join("private");
    fs::create_dir(&dir).unwrap();
    let path = dir.join(storage::IDENTITY_BACKUP);
    for fail in [false, true] {
        let want = oracle.ask(&Value::Bool(fail));
        fs::write(&path, "old").unwrap();
        let mut checks = 0;
        let result = storage::write_private_with(
            &path,
            "new",
            |file| {
                agiw_posix_sys::peer_feed::finish_write(file)?;
                if fail {
                    return Err(std::io::Error::from_raw_os_error(5));
                }
                Ok(())
            },
            |_, _| {
                checks += 1;
                Ok(())
            },
        );
        let error = result.err().map_or(Value::Null, |e| {
            Value::Array(vec![Value::string(e.code), Value::String(e.message)])
        });
        let actual = Value::Array(vec![
            error,
            Value::Bool(fs::read(&path).unwrap() == b"old"),
            Value::integer(fs::read_dir(&dir).unwrap().count() as i128 - 1),
            Value::integer(checks),
        ]);
        assert_eq!(actual, want);
    }
}
