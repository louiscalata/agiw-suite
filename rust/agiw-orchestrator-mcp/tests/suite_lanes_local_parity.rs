pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, num, s};
use agiw_orchestrator_mcp::inference_collect::ProbeError;
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::suite_lanes_local as local;
use std::cell::{Cell, RefCell};
use std::io::{self, Cursor, Read, Write};
use std::net::Shutdown;
use std::sync::{Arc, Mutex};
use suite_oracle::{corpus, soup, Oracle};
use Value::{Array, Bool, Float, Null, String as Text};

const SCRIPT: &str = include_str!("suite_lanes_local.pyfragment");

struct Fixture<'a> {
    wire: Cursor<Vec<u8>>,
    trace: &'a RefCell<Vec<Value>>,
    failure: Option<io::Error>,
    expire: Option<(usize, Shutdown, &'a Cell<bool>)>,
}

impl Read for Fixture<'_> {
    // suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Split the read at the chosen byte, even when BufReader asks for the whole reply.
        let mut end = buf.len();
        if let Some((offset, how, fired)) = self.expire {
            let remaining = offset - self.wire.position() as usize;
            if remaining == 0 {
                assert_eq!(how, Shutdown::Both);
                self.trace.borrow_mut().extend([s("shutdown"), num(2)]);
                fired.set(true);
                self.expire = None;
            } else {
                end = end.min(remaining);
            }
        }
        let count = self.wire.read(&mut buf[..end])?;
        if count == 0 && !buf.is_empty() {
            if let Some(error) = self.failure.take() {
                return Err(error);
            }
        }
        Ok(count)
    }
}

impl Write for Fixture<'_> {
    // suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.trace
            .borrow_mut()
            .push(s(std::str::from_utf8(buf).unwrap()));
        Ok(buf.len())
    }
    // suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
// suite_lanes_local.py: def _number(value)
fn number_extremes() {
    let mut oracle = Oracle::new(SCRIPT);
    for value in [
        Value::Integer(format!("1{}", "0".repeat(308))),
        Value::Integer(format!("-1{}", "0".repeat(308))),
        Float(f64::INFINITY),
        Float(f64::NAN),
    ] {
        assert_eq!(
            Array(vec![
                Array(vec![s("ok"), local::number(&value).unwrap()]),
                Array(vec![]),
                s(""),
                s("")
            ]),
            oracle.ask(&Array(vec![s("number"), value]))
        );
    }
}

#[test]
// suite_lanes_local.py: def collect_local_lanes(now, config)
fn overflowing_number() {
    let mut oracle = Oracle::new(SCRIPT);
    let huge = Value::Integer(format!("1{}", "0".repeat(400)));
    let stats = Value::object(vec![("macpro", Value::object(vec![("requests", huge)]))]);
    let expected = oracle.ask(&Array(vec![s("stats"), stats.clone()]));
    let error = local::collect_local_lanes_with(
        "now",
        &Null,
        Arc::new(move |url| {
            if url.ends_with("/stats") {
                Ok((stats.clone(), 200))
            } else {
                Ok((Null, 501))
            }
        }),
    )
    .unwrap_err();
    assert_eq!(
        Array(vec![
            Array(vec![s(error.code), Value::string(error.message)]),
            Array(vec![]),
            s(""),
            s("")
        ]),
        expected
    );
}

#[test]
fn contradictory_slots_withdraw_rates_and_counts() {
    let slot = Value::object(vec![
        ("id", num(0)),
        ("is_processing", Bool(false)),
        ("predicted_per_second", num(17)),
    ]);
    for slots in [
        Array(vec![slot.clone(), slot.clone()]),
        Value::object(vec![("busy", num(3)), ("total", num(2))]),
        Value::object(vec![("busy", num(0)), ("total", num(0))]),
        Value::object(vec![
            ("complete", Bool(false)),
            ("slots", Array(vec![slot])),
        ]),
    ] {
        let lane = local::llama("mbp-muse", "fixture", "now", None, &move |url| {
            if url.ends_with("/metrics") {
                Ok((Null, 501))
            } else {
                Ok((slots.clone(), 200))
            }
        })
        .unwrap();
        for key in ["slots_busy", "slots_total", "tok_s"] {
            assert_eq!(lane.get("metrics").unwrap().get(key), Some(&Null));
        }
    }
}

#[test]
// suite_lanes_local.py: def _llama(lane_id, base, now, model)
fn slot_division() {
    let mut oracle = Oracle::new(SCRIPT);
    for seconds in [num(3), Float(3.)] {
        let slots = Array(vec![Value::object(vec![
            ("is_processing", Bool(true)),
            ("n_decoded", Value::integer(9007199254740993)),
            ("t_token_generation", seconds),
        ])]);
        let expected = oracle.ask(&Array(vec![s("slots"), slots.clone()]));
        let lane = local::llama("linux-5080", "fixture", "now", None, &move |url| {
            if url.ends_with("/slots") {
                Ok((slots.clone(), 200))
            } else if url.ends_with("/metrics") {
                Ok((Null, 501))
            } else {
                Ok((Value::object(vec![]), 200))
            }
        })
        .unwrap();
        assert_eq!(Array(vec![s("ok"), lane]), array(&expected)[0]);
    }
}

#[test]
// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn suite_response_limits() {
    let mut oracle = Oracle::new(SCRIPT);
    let url = "http://127.0.0.1:0/stats";
    let mut check = |wire: String| {
        let expected = oracle.ask(&Array(vec![s("get"), s(url), Float(1.), s(&wire)]));
        let trace = RefCell::new(Vec::new());
        let reply = local::get_with(url, 1., |_, _| {
            Ok(Fixture {
                wire: Cursor::new(wire.into_bytes()),
                trace: &trace,
                failure: None,
                expire: None,
            })
        });
        assert_eq!(encoded(reply), array(&expected)[0]);
    };
    for (interim, headers) in [(99, 99), (100, 0), (0, 100)] {
        check(
            "HTTP/1.1 100 Continue\r\n\r\n".repeat(interim)
                + "HTTP/1.1 200 OK\r\n"
                + &"X: y\r\n".repeat(headers)
                + "\r\n{}",
        );
    }
    let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    check("HTTP/1.1 099 Bad\r\n\r\n".into());
    check("HTTP/2.0 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n\r\n{}".into());
    check(format!("{chunked}?\r\n"));
    check(format!("{chunked}2\r\n{{}}"));
    for count in [100, 101] {
        check(format!(
            "{chunked}2\r\n{{}}\r\n0\r\n{}\r\n",
            "X: y\r\n".repeat(count)
        ));
    }
    let long = "x".repeat(65536);
    check(format!("HTTP/1.1 200 OK{long}\r\n\r\n"));
    check(format!("HTTP/1.1 200 OK\r\nX: {long}\r\n\r\n"));
    check(format!("{chunked}1;{long}\r\nx\r\n0\r\n\r\n"));
    check(format!("{chunked}0\r\nX: {long}\r\n\r\n"));
}

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn encoded(reply: local::Reply) -> Value {
    match reply {
        Ok((value, code)) => Array(vec![s("ok"), Array(vec![value, num(code as usize)])]),
        Err(e) => Array(vec![s(e.code), Value::string(e.message)]),
    }
}

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn wire_bytes(wire: &Value) -> Vec<u8> {
    if let Text(raw) = wire {
        raw.codepoints().map(|c| c as u8).collect()
    } else {
        let mut buf = b"HTTP/1.0 200 OK\r\n\r\n".to_vec();
        buf.extend(std::iter::repeat_n(b'x', 1024 * 1024 + 1));
        buf
    }
}

#[test]
// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn get() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = corpus(128);
    let urls = [
        "http://127.0.0.1:0/metrics",
        "http://127.0.0.1",
        "http://127.0.0.1:99999/",
        "http://127.0.0.1:abc",
        "http://127.0.0.1/path?query",
        "http://127.0.0.1/p#a",
        "https://127.0.0.1/",
        "invalid",
        "http://[::1]/",
        "http://[bad]/",
        "http://x@127.0.0.1/",
        "http://127.0.0.1/x x",
        "http://127.0.0.1/é",
    ];
    let replies = [
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}junk",
        "HTTP/1.1 201 OK\r\n\r\n[1,2]",
        "HTTP/1.0 204 Empty\r\n\r\nbody",
        "HTTP/1.1 501 Missing\r\n\r\n",
        "HTTP/1.1 302 Found\r\nLocation: /target\r\n\r\n",
        "HTTP/1.1 503 Error\r\n\r\n",
        "HTTP/1.1 200 OK\r\n\r\n\u{ff}",
        "HTTP/1.0 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ntrue\r\n0\r\n\r\n",
        "HTTP/1.0 200 OK\r\n\r\nllamacpp:requests_processing 1",
        "broken\r\n",
        "",
    ];
    for i in 0..urls.len() + replies.len() + 1 + count {
        let url = if i < urls.len() {
            urls[i]
        } else if i <= urls.len() + replies.len() || rng.below(2) == 0 {
            urls[0]
        } else {
            *rng.choice(&urls)
        };
        let timeout = *rng.choice(&[0.1, 1.5, 2., 5.]);
        let wire = if i == urls.len() + replies.len() {
            Null
        } else if (urls.len()..urls.len() + replies.len()).contains(&i) {
            s(replies[i - urls.len()])
        } else {
            s(rng.choice(&replies))
        };
        let trace = RefCell::new(Vec::new());
        let reply = local::get_with(url, timeout, |port, duration| {
            trace
                .borrow_mut()
                .extend([num(port as usize), Float(duration.as_secs_f64())]);
            Ok(Fixture {
                trace: &trace,
                wire: Cursor::new(wire_bytes(&wire)),
                failure: None,
                expire: None,
            })
        });
        let case = Array(vec![s("get"), s(url), Float(timeout), wire]);
        assert_eq!(
            Array(vec![
                encoded(reply),
                Array(trace.into_inner()),
                s(""),
                s("")
            ]),
            oracle.ask(&case),
            "{case:?}"
        );
    }
}

#[test]
fn stalled_read_reports_whichever_timeout_fired_first() {
    for shutdown_first in [true, false] {
        let trace = RefCell::new(Vec::new());
        let expired = Cell::new(false);
        let reply = local::get_with_timer(
            "http://127.0.0.1/stats",
            1.,
            local::ProbeContext::DIRECT,
            |_, _| {
                Ok(Fixture {
                    trace: &trace,
                    wire: Cursor::new(Vec::new()),
                    failure: (!shutdown_first).then(|| io::ErrorKind::TimedOut.into()),
                    expire: None,
                })
            },
            |stream, _, how| {
                stream.expire = shutdown_first.then_some((0, how, &expired));
                Ok(|| expired.get())
            },
        );
        assert_eq!(expired.get(), shutdown_first);
        let message = if shutdown_first {
            "probe_timeout"
        } else {
            "timed out"
        };
        assert_eq!(encoded(reply), Array(vec![s("TIMEOUTERROR"), s(message)]));
    }
}

#[test]
// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn probe_deadline_and_error_precedence() {
    let mut oracle = Oracle::new(SCRIPT);
    let ok = "HTTP/1.1 200 OK\r\n\r\n{}";
    let short = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntr";
    let incomplete = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ntr";
    let headers = format!("HTTP/1.1 200 OK\r\n{}", "X: y\r\n".repeat(100));
    let oversized_chunk = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n100001\r\n{}",
        "x".repeat(1024 * 1024 + 1)
    );
    let deep = format!(
        "HTTP/1.1 200 OK\r\n\r\n{}0{}",
        "[".repeat(20000),
        "]".repeat(20000)
    );
    for (path, wire, fire, reset) in [
        ("/stats", s(ok), "body", false),
        ("/stats", s(ok), "response", false),
        ("/stats", s("HTTP/1.1 204 OK\r\n\r\n"), "response", false),
        ("/stats", s("HTTP/1.1 200 OK\r\n\r\n\u{ff}"), "body", false),
        ("/stats", Null, "body", false),
        ("/stats", s(oversized_chunk), "response", false),
        ("/stats", Null, "never", false),
        ("/stats", s(ok.replace("200", "501")), "response", false),
        ("/stats", s(ok.replace("200", "503")), "response", false),
        ("/stats", s(""), "response", false),
        ("/stats", s("HTTP/1."), "response", false),
        ("/stats", s(""), "response", true),
        ("/stats", s(""), "never", false),
        ("/stats", s("HTTP/1."), "never", false),
        ("/stats", s(""), "never", true),
        ("/stats", s("broken\r\n"), "response", false),
        ("/stats", s(incomplete), "response", false),
        ("/stats", s(incomplete), "response", true),
        ("/stats", s(incomplete), "never", false),
        ("/stats", s("HTTP/2.0 200 OK\r\n"), "never", true),
        ("/stats", s(headers), "never", true),
        ("/stats", s("HTTP/1.1 501 OK\r\n"), "response", true),
        ("/stats", s(short), "body", false),
        ("/stats", s(short), "never", false),
        ("/stats", s(deep), "body", false),
        ("/stats", s(ok), "never", false),
        ("/x x", s(ok), "never", false),
        ("/é", s(ok), "never", false),
        ("/x?y", s(ok), "never", false),
    ] {
        let url = format!("http://127.0.0.1{path}");
        let trace = RefCell::new(Vec::new());
        let expired = Cell::new(false);
        let reply = local::get_with_timer(
            &url,
            5.,
            local::ProbeContext::DIRECT,
            |port, duration| {
                trace
                    .borrow_mut()
                    .extend([num(port as usize), Float(duration.as_secs_f64())]);
                Ok(Fixture {
                    trace: &trace,
                    wire: Cursor::new(wire_bytes(&wire)),
                    failure: reset
                        .then(|| io::Error::new(io::ErrorKind::ConnectionReset, "fixture reset")),
                    expire: None,
                })
            },
            |stream, duration, how| {
                trace
                    .borrow_mut()
                    .extend([s("arm"), Float(duration.as_secs_f64())]);
                let offset = match fire {
                    "response" => Some(0),
                    "body" => {
                        let bytes = stream.wire.get_ref();
                        Some(bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 5)
                    }
                    _ => None,
                };
                stream.expire = offset.map(|at| (at, how, &expired));
                Ok(|| {
                    trace.borrow_mut().push(s("cancel"));
                    expired.get()
                })
            },
        );
        let case = Array(vec![
            s("timed"),
            s(url),
            Float(5.),
            wire,
            s(fire),
            if reset { s("reset") } else { Null },
        ]);
        assert_eq!(
            Array(vec![
                encoded(reply),
                Array(trace.into_inner()),
                s(""),
                s("")
            ]),
            oracle.ask(&case),
            "{case:?}"
        );
    }
}

#[test]
// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn socket_connect_errors() {
    let mut oracle = Oracle::new(SCRIPT);
    let url = "http://127.0.0.1/stats";
    for (kind, error) in [
        (
            "refused",
            io::Error::new(io::ErrorKind::ConnectionRefused, "fixture refused"),
        ),
        ("timeout", io::ErrorKind::TimedOut.into()),
    ] {
        let mut trace = Vec::new();
        let reply = local::get_with::<Cursor<Vec<u8>>>(url, 5., |port, duration| {
            trace.extend([num(port as usize), Float(duration.as_secs_f64())]);
            Err(error)
        });
        let case = Array(vec![
            s("timed"),
            s(url),
            Float(5.),
            s(""),
            s("never"),
            s(kind),
        ]);
        assert_eq!(
            Array(vec![encoded(reply), Array(trace), s(""), s("")]),
            oracle.ask(&case),
            "{case:?}"
        );
    }
}

#[test]
// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn socket_read_errors() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = corpus(64);
    let url = "http://127.0.0.1:0/metrics";
    let reply = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntrue";
    let offsets = [0, 17, reply.len() - 1];
    for i in 0..2 * offsets.len() + count {
        let wire = &reply[..offsets
            .get(i / 2)
            .copied()
            .unwrap_or_else(|| rng.below(reply.len()))];
        let (kind, failure) = if i % 2 == 0 {
            (
                "reset",
                io::Error::new(io::ErrorKind::ConnectionReset, "fixture reset"),
            )
        } else {
            ("io", io::Error::from_raw_os_error(5))
        };
        let trace = RefCell::new(Vec::new());
        let error = local::get_with(url, 1., |port, duration| {
            trace
                .borrow_mut()
                .extend([num(port as usize), Float(duration.as_secs_f64())]);
            Ok(Fixture {
                trace: &trace,
                wire: Cursor::new(wire.as_bytes().to_vec()),
                failure: Some(failure),
                expire: None,
            })
        })
        .unwrap_err();
        let case = Array(vec![s("read_error"), s(url), s(wire), s(kind)]);
        let result = Array(vec![s(error.code), Value::string(error.message)]);
        assert_eq!(
            Array(vec![result, Array(trace.into_inner()), s(""), s("")]),
            oracle.ask(&case),
            "{case:?}"
        );
    }
}

// suite_lanes_local.py: def collect_local_lanes(now, config)
fn response(value: Value) -> Value {
    Array(vec![value, num(200)])
}

#[test]
fn regression_router_unusable_stats_are_unknown() {
    for (body, status, mac_state) in [
        (
            r#"{"winpc":{"up":false,"coherent":false,"gen_tok_s":42}}"#,
            200,
            "up",
        ),
        (
            r#"{"winpc":{"up":true,"coherent":false,"gen_tok_s":42}}"#,
            200,
            "up",
        ),
        (r#"{"macpro":{"up":false,"gen_tok_s":42}}"#, 200, "unknown"),
        ("null", 501, "unknown"),
        ("[]", 200, "unknown"),
        (r#"{"error":"stats unavailable"}"#, 200, "unknown"),
        (r#"{"macpro":{}}"#, 200, "unknown"),
        (
            r#"{"macpro":{"up":true},"winpc":{"up":null,"gen_tok_s":42}}"#,
            200,
            "up",
        ),
        (
            r#"{"macpro":{"up":true},"winpc":{"coherent":"false","gen_tok_s":42}}"#,
            200,
            "up",
        ),
    ] {
        let stats = json::loads_with_message(body).unwrap();
        let rows = local::collect_local_lanes_with(
            "now",
            &Null,
            Arc::new(move |url| {
                Ok(if url.ends_with("/stats") {
                    (stats.clone(), status)
                } else {
                    (Null, 501)
                })
            }),
        )
        .unwrap();
        for (row, expected) in [(&rows[3], mac_state), (&rows[4], "unknown")] {
            assert_eq!(row.get("state"), Some(&s(expected)), "{body} ({status})");
            assert_eq!(row.get("metrics").and_then(|m| m.get("tok_s")), Some(&Null));
        }
    }
}

#[test]
// suite_lanes_local.py: def collect_local_lanes(now, config)
fn observations() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = corpus(128);
    let samples = [
        "Bearer x",
        "abc@example.invalid",
        "192.0.2.1",
        "1:2:3:4",
        "key=value",
        "PASSWORD: abc",
        "unknown",
        "2026-01-02T10:20:30Z",
        "a.b+tag@example.invalid",
        "⚙",
        "1.2.٣.4",
        "f:12:9",
        "abc::1",
    ];
    let missing = Array(vec![Null, num(501)]);
    let config = Value::object(vec![(
        "local_urls",
        Value::object(
            ["linux-5080", "mbp-muse", "mini-ollama", "macpro-router"]
                .map(|id| (id, s("fixture")))
                .into(),
        ),
    )]);
    let boundary = count + samples.len();
    for i in 0..=boundary + 1 {
        let config = if i > boundary {
            json::loads_with_message(r#"{"local_urls":{"linux-5080":"fixture\ud800","mbp-muse":"fixture\\ud800","mini-ollama":"fixture\udcff","macpro-router":"fixture\ud800"}}"#).unwrap()
        } else {
            config.clone()
        };
        let text = if i == boundary {
            json::loads_with_message(&format!(r#""{}\udfffz""#, "x".repeat(159))).unwrap()
        } else if i < samples.len() {
            s(samples[i])
        } else {
            Value::string(format!(
                "{} {} {}",
                soup(&mut rng, 20),
                rng.choice(&samples),
                soup(&mut rng, 16)
            ))
        };
        let number = rng
            .choice(&[
                num(0),
                num(9),
                Float(1.25),
                Float(-1.),
                Bool(false),
                Null,
                s("1"),
                text.clone(),
            ])
            .clone();
        let slot = Value::object(vec![
            ("is_processing", Bool(i % 2 == 0)),
            ("n_decoded", num(rng.below(1000))),
            ("t_token_generation", Float(rng.below(50) as f64)),
        ]);
        let slots = Array(vec![
            slot,
            Value::object(vec![("predicted_per_second", number.clone())]),
            Null,
        ]);
        let stats = Value::object(vec![
            ("gen_tok_s", number.clone()),
            ("requests", num(i)),
            ("p95_latency_s", Float(1.25)),
        ]);
        let metric = rng
            .choice(&[
                "llamacpp:tokens_predicted_total 123\nllamacpp:tokens_predicted_seconds_total 5",
                "llamacpp:requests_processing 0.3\rllamacpp:requests_processing 1.4",
                "llamacpp:requests_processing .e",
                "llamacpp:tokens_predicted_seconds_total 0",
                "",
            ])
            .to_string();
        let fixtures = Value::object(vec![
            ("health", if i % 11 == 4 { Null } else { response(Null) }),
            (
                "props",
                response(Value::object(vec![
                    ("model_alias", if i % 2 == 1 { text.clone() } else { Null }),
                    ("model", number.clone()),
                ])),
            ),
            (
                "slots",
                rng.choice(&[
                    missing.clone(),
                    response(slots.clone()),
                    response(Array(vec![])),
                    response(Value::object(vec![
                        ("complete", Bool(false)),
                        ("busy", num(0)),
                        ("total", num(2)),
                    ])),
                    response(Value::object(vec![
                        ("truncated", Bool(true)),
                        ("busy", num(0)),
                        ("total", num(2)),
                    ])),
                    response(Value::object(vec![
                        ("busy", number.clone()),
                        ("total", num(3)),
                        ("slots", slots),
                    ])),
                ])
                .clone(),
            ),
            (
                "metrics",
                rng.choice(&[missing.clone(), Null, response(Value::string(metric))])
                    .clone(),
            ),
            (
                "ps",
                response(Value::object(vec![(
                    "models",
                    rng.choice(&[
                        Null,
                        Array(vec![]),
                        Array(vec![Value::object(vec![("name", text.clone())]), Null]),
                        Array(vec![Value::object(vec![
                            ("name", s(" ")),
                            ("model", s("m")),
                        ])]),
                        Array(vec![Value::object(vec![("model", s("m"))])]),
                        Array(vec![Null]),
                    ])
                    .clone(),
                )])),
            ),
            ("version", if i % 7 == 0 { Null } else { response(Null) }),
            (
                "stats",
                rng.choice(&[
                    Null,
                    response(Null),
                    response(Value::object(vec![
                        ("macpro", stats.clone()),
                        ("winpc", stats.clone()),
                    ])),
                    response(Value::object(vec![("winpc", stats)])),
                ])
                .clone(),
            ),
        ]);
        let case = Array(vec![
            s("lanes"),
            text.clone(),
            number.clone(),
            fixtures.clone(),
            config.clone(),
        ]);
        let expected = oracle.ask(&case);
        let urls = Arc::new(Mutex::new(Vec::new()));
        let capture = Arc::clone(&urls);
        let fetch: Arc<local::Fetch> = Arc::new(move |url| {
            capture.lock().unwrap().push(url.to_owned());
            let data = fixtures
                .get(&url.split('/').next_back().unwrap())
                .expect("known endpoint");
            if data == &Null {
                return Err(ProbeError {
                    code: "OSERROR",
                    message: "fixture unavailable".into(),
                });
            }
            let row = array(data);
            Ok((row[0].clone(), if row[1] == num(501) { 501 } else { 200 }))
        });
        let Text(reason) = &text else { unreachable!() };
        let rows = Array(vec![
            local::clean_value(&text),
            local::number(&number).unwrap(),
            local::lane("linux-5080", "now", "unknown", reason, None, None),
            local::llama("mbp-muse", "fixture", "now", Some("fallback"), &*fetch).unwrap(),
            local::ollama("fixture", "now", &*fetch).unwrap(),
            Array(local::collect_local_lanes_with("now", &config, fetch).unwrap()),
        ]);
        let mut trace = urls.lock().unwrap().clone();
        trace.sort();
        let actual = Array(vec![
            Array(vec![s("ok"), rows]),
            Array(trace.into_iter().map(Value::string).collect()),
            s(""),
            s(""),
        ]);
        assert_eq!(actual, expected, "{case:?}");
    }
}

#[test]
// suite_lanes_local.py: def collect_local_lanes(now, config)
fn malformed_probe_lanes() {
    let mut oracle = Oracle::new(SCRIPT);
    let lanes = local::collect_local_lanes_with(
        "now",
        &Null,
        Arc::new(|url| deep_reply(url.as_str().unwrap(), b"broken\r\n")),
    )
    .unwrap();
    let expected = oracle.ask(&Array(vec![s("broken_lanes")]));
    assert_eq!(Array(vec![s("ok"), Array(lanes)]), array(&expected)[0]);

    let lane = local::llama("linux-5080", "http://127.0.0.1", "now", None, &|url| {
        if url.ends_with("/metrics") {
            return deep_reply(url.as_str().unwrap(), b"broken\r\n");
        }
        if url.ends_with("/slots") {
            return Ok((
                Array(vec![Value::object(vec![
                    ("is_processing", Bool(true)),
                    ("n_decoded", num(120)),
                    ("t_token_generation", Float(6.)),
                ])]),
                200,
            ));
        }
        Ok((Value::object(vec![]), 200))
    })
    .unwrap();
    let expected = oracle.ask(&Array(vec![s("broken_metrics")]));
    assert_eq!(Array(vec![s("ok"), lane]), array(&expected)[0]);
}

#[test]
// suite_lanes_local.py: def _llama(lane_id, base, now, model)
fn llama_queue_and_health_evidence() {
    let mut oracle = Oracle::new(SCRIPT);
    let lane = local::llama("linux-5080", "http://127.0.0.1", "now", None, &|url| {
        if url.ends_with("/health") {
            return Ok((Value::object(vec![("status", s("ok"))]), 200));
        }
        if url.ends_with("/props") {
            return Ok((Value::object(vec![("model", s("x"))]), 200));
        }
        if url.ends_with("/slots") {
            return Ok((
                Array(vec![
                    Value::object(vec![("is_processing", Bool(true))]),
                    Value::object(vec![("is_processing", Bool(true))]),
                ]),
                200,
            ));
        }
        Ok((
            s("llamacpp:requests_processing 2\nllamacpp:requests_deferred 5"),
            200,
        ))
    })
    .unwrap();
    let expected = oracle.ask(&Array(vec![s("queue_deferred")]));
    assert_eq!(Array(vec![s("ok"), lane]), array(&expected)[0]);

    let unknown = local::llama("linux-5080", "http://127.0.0.1", "now", None, &|url| {
        if url.ends_with("/health") {
            return Ok((Null, 501));
        }
        if url.ends_with("/slots") {
            return Ok((
                Array(vec![Value::object(vec![]), Value::object(vec![])]),
                200,
            ));
        }
        Ok((Value::object(vec![]), 200))
    })
    .unwrap();
    assert_eq!(unknown.get("state"), Some(&s("unknown")));
    let expected = oracle.ask(&Array(vec![s("health_501")]));
    assert_eq!(Array(vec![s("ok"), unknown]), array(&expected)[0]);
}

#[test]
// suite_lanes_local.py: def collect_local_lanes(now, config)
fn rejected_inputs() {
    let mut oracle = Oracle::new(SCRIPT);
    let failed = |e: ProbeError| {
        Array(vec![
            Array(vec![s(e.code), Value::string(e.message)]),
            Array(vec![]),
            s(""),
            s(""),
        ])
    };
    for urls in [
        vec![("linux-5080", num(3)), ("mbp-muse", Null)],
        vec![("linux-5080", Array(vec![]))],
        vec![("linux-5080", Null)],
        vec![("linux-5080", Bool(false))],
        vec![("linux-5080", Float(1.2))],
        vec![("linux-5080", Value::Object(vec![]))],
        vec![("mbp-muse", Null), ("mini-ollama", num(3))],
        vec![("mini-ollama", Bool(false))],
        vec![("macpro-router", Array(vec![])), ("linux-5080", Null)],
    ] {
        let config = Value::object(vec![("local_urls", Value::object(urls))]);
        let error = local::collect_local_lanes_with(
            "now",
            &config,
            Arc::new(|_| panic!("invalid config must be refused before probing")),
        )
        .unwrap_err();
        assert_eq!(
            failed(error),
            oracle.ask(&Array(vec![s("invalid"), config]))
        );
    }
    let error = local::llama("mbp-muse", "fixture", "now", None, &|url| {
        if url.ends_with("/metrics") {
            Err(ProbeError {
                code: "BADSTATUSLINE",
                message: "malformed".into(),
            })
        } else {
            Ok((Null, 501))
        }
    })
    .unwrap_err();
    assert_eq!(failed(error), oracle.ask(&Array(vec![s("malformed")])));
}

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn deep_reply(url: &str, wire: &[u8]) -> local::Reply {
    deep_reply_in(url, wire, local::ProbeContext::DIRECT)
}

// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn deep_reply_in(url: &str, wire: &[u8], context: local::ProbeContext) -> local::Reply {
    let trace = RefCell::new(Vec::new());
    local::get_with_context(url, local::TIMEOUT, context, |_, _| {
        Ok(Fixture {
            trace: &trace,
            wire: Cursor::new(wire.to_vec()),
            failure: None,
            expire: None,
        })
    })
}

// suite_lanes_local.py: def collect_local_lanes(now, config)
fn check_depth(target: &'static str, depths: &[usize]) {
    let mut oracle = Oracle::new(SCRIPT);
    for (start, end) in [("[", "]"), (r#"{"a":"#, "}")] {
        for &depth in depths {
            let case = Array(vec![s("depth"), s(target), s(start), s(end), num(depth)]);
            let expected = oracle.ask(&case);
            let wire = format!(
                "HTTP/1.0 200 OK\r\n\r\n{}0{}",
                start.repeat(depth),
                end.repeat(depth)
            );
            let result = std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .stack_size(2 * 1024 * 1024)
                    .spawn_scoped(scope, move || {
                        if target == "get" {
                            return deep_reply("http://127.0.0.1:0/", wire.as_bytes()).map(
                                |(value, code)| {
                                    Array(vec![
                                        s(json::dumps(&value, json::DUMPS_COMPACT)),
                                        num(code.into()),
                                    ])
                                },
                            );
                        }
                        local::collect_local_lanes_with(
                            "now",
                            &Null,
                            Arc::new(move |url| {
                                let url = url.as_str().unwrap();
                                if url.ends_with(target) {
                                    deep_reply(url, wire.as_bytes())
                                } else {
                                    Ok((Null, 501))
                                }
                            }),
                        )
                        .map(Array)
                    })
                    .unwrap()
                    .join()
                    .unwrap()
            });
            let actual = match result {
                Ok(value) => Array(vec![s("ok"), value]),
                Err(e) => Array(vec![s(e.code), Value::string(e.message)]),
            };
            assert_eq!(actual, array(&expected)[0], "{case:?}");
        }
    }
}

#[test]
// suite_lanes_local.py: def collect_local_lanes(now, config)
fn collect_local_lanes_depth() {
    for target in ["/stats", "18888/metrics", "/api/ps"] {
        check_depth(target, &[3000, 9000, json::DEPTH_LIMIT]);
    }
}

#[test]
// suite_lanes_local.py: def collect_local_lanes(now, config)
fn collect_local_lanes_over_depth() {
    for target in ["/stats", "18888/metrics", "/api/ps"] {
        check_depth(target, &[json::DEPTH_LIMIT + 1, 20000]);
    }
}

#[test]
// suite_lanes_local.py: def _get(url, timeout=TIMEOUT)
fn get_depth() {
    check_depth(
        "get",
        &[
            9000,
            json::DEPTH_LIMIT - 1,
            json::DEPTH_LIMIT,
            json::DEPTH_LIMIT + 1,
            20000,
            200000,
        ],
    );
}

#[test]
// server.py: def do_GET(self)
fn suite_depth_after_warmup_first_request_after_start_fails_from_9994() {
    use agiw_orchestrator_mcp::server::{
        handler::{Handler, Options},
        SnapshotStore,
    };
    use agiw_orchestrator_mcp::suite_monitor as suite;
    let mut oracle = Oracle::new(include_str!("suite_depth.pyfragment"));
    for (handler, target, limit) in [
        (false, "/stats", 9999),
        (true, "/stats", 9997),
        (true, "/health", 9999),
        (true, "/props", 9999),
        (true, "/slots", 9999),
        (true, "/metrics", 9999),
        (true, "/api/ps", 9999),
        (true, "/api/version", 9999),
    ] {
        for (open, leaf, close, edge) in [
            ("[", "0", "]", limit),
            (r#"{"a":"#, "0", "}", limit),
            ("[", "NaN", "]", limit - 1),
        ] {
            for depth in [9000, edge - 1, edge, edge + 1, 20000] {
                let raw = format!("{}{leaf}{}", open.repeat(depth), close.repeat(depth));
                let expected = oracle.ask(&Array(vec![Bool(handler), s(target), s(&raw)]));
                let wire = format!("HTTP/1.0 200 OK\r\n\r\n{raw}");
                let collect = move |router| {
                    let wire = wire.clone();
                    local::collect_local_lanes_in("now", &Null, router, move |url, context| {
                        let url = url.as_str().unwrap();
                        if url.ends_with(target) {
                            deep_reply_in(url, wire.as_bytes(), context)
                        } else {
                            Ok((Null, 501))
                        }
                    })
                };
                let actual = if handler {
                    let mut options = Options::new(&oracle.home);
                    let home = oracle.home.clone();
                    options.suite = Arc::new(move |router| {
                        let empty: suite::Collector = Arc::new(|_, _| Ok(Default::default()));
                        suite::collect_suite_with(
                            0.,
                            &Value::object(vec![]),
                            &home,
                            |_, _| collect(router),
                            [empty.clone(), empty],
                            std::time::Duration::from_secs(2),
                        )
                        .map(Some)
                    });
                    let server = Handler::new(18950, Arc::new(SnapshotStore::new()), options);
                    let headers = [("Host".into(), "127.0.0.1:18950".into())];
                    server
                        .dispatch("GET", "/api/suite", &headers, |_| None)
                        .map_or_else(
                            || s("RECURSIONERROR"),
                            |response| num(response.status.into()),
                        )
                } else {
                    collect(local::ProbeContext::DIRECT).map_or_else(|e| s(e.code), |_| num(200))
                };
                assert_eq!(actual, expected, "{handler} {target} {open}{leaf} {depth}");
            }
        }
    }
}
