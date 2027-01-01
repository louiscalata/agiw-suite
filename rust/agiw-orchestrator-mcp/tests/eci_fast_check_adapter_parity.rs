mod eci_job_support;
mod fuzz_support;
mod sigint;

#[path = "eci_fast_check_adapter/scoring.rs"]
mod scoring;

use agiw_orchestrator_mcp::eci_fast_check::{self as fast, values::*};
use agiw_orchestrator_mcp::eci_fast_check_adapter::*;
use agiw_orchestrator_mcp::json::{self, Value};
use eci_job_support::{oracle, Temp};
use fuzz_support::{soup, XorShift64Star};
use std::cell::RefCell;
use std::fs;
use std::io::{Cursor, Read};
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};
use Value::{Array, Bool, Float, Null, Object};

const URL: &str = "http://127.0.0.1:1/v1";
const MODEL: &str = "fixture";

struct Fixture<'a> {
    replies: &'a [Value],
    requests: RefCell<Vec<Value>>,
}

struct InterruptedBody;

impl Read for InterruptedBody {
    // eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let pid = std::process::id();
        assert!(!agiw_posix_sys::interrupted());
        agiw_posix_sys::kill(pid.try_into().unwrap(), agiw_posix_sys::SIGINT)?;
        // kill is process-directed. Even an --exact child can deliver the
        // signal on the harness thread. Wait for the handler before returning
        // the final bytes so the adapter must check for a post-read interrupt.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !agiw_posix_sys::interrupted() {
            assert!(
                Instant::now() < deadline,
                "rust PID {pid} timed out waiting for SIGINT during the final body read"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        b"{}".as_slice().read(buf)
    }
}

impl Transport for Fixture<'_> {
    // eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
    fn send(&self, port: u16, _timeout: Duration, request: &[u8]) -> AdapterResult<Box<dyn Read>> {
        assert_eq!(port, 1);
        let mut calls = self.requests.borrow_mut();
        let reply = text(&self.replies[calls.len()]);
        calls.push(s(std::str::from_utf8(request).unwrap()));
        let bytes = match reply {
            "timeout" => return Err(AdapterError::new("TimeoutError", "HTTP deadline")),
            "interrupt" => return Err(AdapterError::new("KeyboardInterrupt", "")),
            "interrupt-body" => {
                let headers = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n";
                return Ok(Box::new(headers.as_slice().chain(InterruptedBody)));
            }
            "oversize" => format!(
                "HTTP/1.1 200 OK\r\n\r\n{}",
                " ".repeat(MAX_RESPONSE_BYTES + 1)
            )
            .into_bytes(),
            _ => reply.as_bytes().to_owned(),
        };
        Ok(Box::new(Cursor::new(bytes)))
    }

    // eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
    fn monotonic(&self) -> f64 {
        0.0
    }

    // eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
    fn created_at(&self) -> Value {
        s("2026-01-03T04:05:06+00:00")
    }
}

// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
fn fuzz() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xe51ad4, |v| v.parse().unwrap());
    let cases = std::env::var("AGIW_FUZZ_CASES").map_or(96, |v| v.parse().unwrap());
    (XorShift64Star::new(seed), cases)
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
fn invoke(
    x: &Value,
    fixture: &Fixture<'_>,
    out: &mut json::PyStr,
    err: &mut String,
) -> AdapterResult<Value> {
    let op = text(at(x, "op"));
    let options = get(x, "options");
    let root = Temp::new();
    let path = root.0.join("sample.json");
    let output = root.0.join("output");
    if let Some(input) = x.get("input") {
        fs::write(&path, text(input)).unwrap();
    }
    match op {
        "cli" => {
            if let Some(bytes) = x.get("checkpoint") {
                fs::create_dir(&output).unwrap();
                let path = output.join("checkpoint.jsonl");
                if bytes == &Null {
                    std::os::unix::fs::symlink("absent/checkpoint", path).unwrap();
                } else {
                    fs::write(
                        path,
                        array(bytes)
                            .iter()
                            .map(|v| count(v) as u8)
                            .collect::<Vec<_>>(),
                    )
                    .unwrap();
                }
            }
            let args: Vec<_> = array(at(x, "args"))
                .iter()
                .map(|arg| {
                    match text(arg) {
                        "@sample" => path.to_str().unwrap(),
                        "@output" => output.to_str().unwrap(),
                        arg => arg,
                    }
                    .to_owned()
                })
                .collect();
            let columns = x.get("columns").map_or("80", text);
            let (code, stdout, stderr) = main_with(&args, Some(columns), fixture);
            *out = stdout;
            *err = stderr;
            return Ok(num(code.into()));
        }
        "atomic_json" => {
            atomic_json(&path, at(x, "value"))?;
            let files = fs::read_dir(&root.0)
                .unwrap()
                .map(|f| s(f.unwrap().file_name().to_str().unwrap()))
                .collect();
            return Ok(Array(vec![
                s(fs::read_to_string(&path).unwrap()),
                num((fs::metadata(&path).unwrap().permissions().mode() & 0o777) as usize),
                Array(files),
            ]));
        }
        "output_lock" => {
            let lock = output_lock(&root.0)?;
            if at(x, "nested").truthy() {
                drop(output_lock(&root.0)?);
            }
            drop(lock);
            drop(output_lock(&root.0)?);
            return Ok(Null);
        }
        "run" => {
            let file = |value: &Value| {
                std::path::PathBuf::from(
                    agiw_orchestrator_mcp::python_str::fsencode(pytext(value)).unwrap(),
                )
            };
            let paths =
                vec![x.get("sample_path").map_or(path, file); x.get("files").map_or(1, count)];
            fs::create_dir(&output).unwrap();
            let output = x.get("output_path").map_or(output, file);
            if let Some(plan) = x.get("old_plan") {
                atomic_json(&output.join("plan.json"), plan)?;
            }
            let _lock = get(x, "locked")
                .truthy()
                .then(|| output_lock(&output).unwrap());
            let mut result = Null;
            for _ in 0..x.get("repeat").map_or(1, count) {
                result = run_with(&s(URL), &s(MODEL), &paths, &output, options, fixture)?;
            }
            return Ok(Array(vec![
                result,
                fast::load(&output.join("plan.json")).unwrap(),
                fast::load(&output.join("result.json")).unwrap(),
                s(fs::read_to_string(output.join("checkpoint.jsonl")).unwrap()),
            ]));
        }
        _ => (),
    }
    let mut adapter = OpenAIAdapter::with_transport(
        x.get("base_url").unwrap_or(&s(URL)),
        x.get("model").unwrap_or(&s(MODEL)),
        options,
        fixture,
    )?;
    match op {
        "new" => Ok(Array(vec![
            s(adapter.host),
            num(adapter.port().into()),
            s(adapter.prefix),
            adapter.model_id,
            adapter.model_label,
            adapter.max_tokens,
            adapter.timeout,
            Bool(adapter.disable_thinking),
        ])),
        "request" => adapter.request(
            x.get("method").map_or("GET", text),
            x.get("path").map_or("/props", text),
            None,
            at(x, "optional").truthy(),
            at(x, "array").truthy(),
        ),
        "answer" => {
            adapter.ctx = get(x, "ctx").clone();
            adapter.answer(at(x, "row"), pytext(at(x, "benchmark")), &Object(vec![]))
        }
        "loaded_evidence" => {
            adapter.discover()?;
            adapter.loaded_evidence()
        }
        "discover" => {
            let (model, hardware) = adapter.discover()?;
            Ok(Array(vec![
                model,
                hardware,
                adapter.facts,
                adapter.ctx,
                adapter.max_tokens,
                adapter.backend_version,
                adapter.available_memory_bytes,
                Bool(adapter.unrecognized_available_memory),
            ]))
        }
        _ => unreachable!(),
    }
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
fn parity(inputs: &[Value]) {
    let expected = oracle(include_str!("eci_fast_check_adapter.pyfragment"), inputs);
    for (index, (x, want)) in inputs.iter().zip(expected).enumerate() {
        let fixture = Fixture {
            replies: x.get("responses").map_or(&[][..], array),
            requests: RefCell::new(vec![]),
        };
        let (mut out, mut err) = (json::PyStr::new(), String::new());
        let result = match invoke(x, &fixture, &mut out, &mut err) {
            Ok(value) => Array(vec![s("ok"), value]),
            Err(error) => Array(vec![
                s(error.class),
                s(error.code()),
                s(error.message),
                num(error.attempts),
            ]),
        };
        let got = Array(vec![
            result,
            Array(fixture.requests.into_inner()),
            s(out),
            s(err),
        ]);
        assert_eq!(
            fast::canonical(&got),
            fast::canonical(&want),
            "case {index}: {x:?}"
        );
    }
}

// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
fn response(status: usize, body: &Value) -> Value {
    let data = json::dumps(body, json::DUMPS_COMPACT);
    s(format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\n\r\n{data}",
        data.len()
    ))
}

// eci_fast_check_adapter.py: def discover(self)
fn props() -> Value {
    Value::object(vec![
        (
            "model",
            Value::object(vec![
                ("id", s(MODEL)),
                ("file_sha256", s("a".repeat(64))),
                ("ftype", s("Q4_K - Medium")),
                ("size", num(128)),
            ]),
        ),
        (
            "default_generation_settings",
            Value::object(vec![("n_ctx", num(16384))]),
        ),
        (
            "hardware",
            Value::object(vec![("cpu", s("cpu")), ("memory_bytes", num(8192))]),
        ),
        (
            "build_info",
            Value::object(vec![("version", s("fixture build"))]),
        ),
        ("total_slots", num(1)),
    ])
}

// eci_fast_check_adapter.py: def discover(self)
fn models() -> Value {
    let meta = Value::object(vec![
        ("n_ctx", num(16384)),
        ("hardware", Value::object(vec![("gpu", s("gpu"))])),
    ]);
    Value::object(vec![(
        "data",
        Array(vec![Value::object(vec![("id", s(MODEL)), ("meta", meta)])]),
    )])
}

// eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
fn completion(answer: &str) -> Value {
    Value::object(vec![
        ("model", s(MODEL)),
        (
            "choices",
            Array(vec![Value::object(vec![
                ("message", Value::object(vec![("content", s(answer))])),
                ("finish_reason", s("stop")),
            ])]),
        ),
        (
            "usage",
            Value::object(vec![
                ("prompt_tokens", num(21)),
                ("completion_tokens", num(3)),
            ]),
        ),
    ])
}

// eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
fn row() -> Value {
    Value::object(vec![
        ("id", s("1")),
        ("question", s("Choose the first answer.")),
        ("choices", Array(vec![s("left"), s("right")])),
        ("answer", s("A")),
    ])
}

#[test]
// eci_fast_check_adapter.py: def __init__(self, base_url, model_id, **options)
fn initialization() {
    let (mut rng, n) = fuzz();
    let mut inputs = vec![];
    for prefix in [
        "http://127.0.0.1:1/",
        "http://127.0.0.1:1",
        "http://127.0.0.1:8081/",
    ] {
        let mut address = json::PyStr::from(prefix);
        address.push_codepoint(0xd800);
        inputs.push(Value::object(vec![
            ("op", s("new")),
            ("base_url", s(address)),
        ]));
    }
    for i in 0..n + 12 {
        let mut x = Value::object(vec![("op", s("new"))]);
        let mut options = Object(vec![]);
        match i {
            0 => (),
            1 => x.set("model", Null),
            2 => x.set("model", s("bad model")),
            3 => x.set("base_url", s("https://127.0.0.1:1")),
            4 => options.set("disable_thinking", num(1)),
            5 => options.set("max_tokens", num(8191)),
            6 => options.set("max_tokens", Float(9000.0)),
            7 => options.set("timeout", Float(0.0001)),
            8 => options.set("timeout", Float(0.001)),
            9 => options.set("model_label", s("public")),
            10 => options.set("max_tokens", num(8192)),
            11 => options.set("disable_thinking", Bool(true)),
            _ => {
                let key =
                    *rng.choice(&["max_tokens", "timeout", "model_label", "disable_thinking"]);
                let value = match rng.below(5) {
                    0 => Bool(false),
                    1 => Null,
                    2 => s(soup(&mut rng, 4)),
                    3 => Float(rng.below(500) as f64 / 1000.0),
                    _ => num(rng.below(16384)),
                };
                options.set(key, value);
            }
        }
        x.set("options", options);
        inputs.push(x);
    }
    parity(&inputs);
}

#[test]
// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
fn interrupted_final_body() {
    if std::env::var("AGIW_ECI_TEST_CHILD").as_deref() != Ok("body") {
        let child = std::process::Command::new(std::env::current_exe().unwrap());
        let output = sigint::command(child)
            .args(["--exact", "interrupted_final_body"])
            .env("AGIW_ECI_TEST_CHILD", "body")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        return;
    }
    agiw_posix_sys::record_sigint();
    parity(
        &[
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
            "interrupt-body",
        ]
        .map(|reply| {
            Value::object(vec![
                ("op", s("request")),
                ("optional", Bool(false)),
                ("array", Bool(false)),
                ("responses", Array(vec![s(reply)])),
            ])
        }),
    );
}

#[test]
// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
fn http_responses() {
    let (mut rng, n) = fuzz();
    let mut inputs = vec![];
    let deep = format!(
        "HTTP/1.1 200 OK\r\n\r\n{}{}",
        "[".repeat(1200),
        "]".repeat(1200)
    );
    let interim = [99, 100, 101]
        .map(|count| "HTTP/1.1 100 Continue\r\n\r\n".repeat(count) + "HTTP/1.1 200 OK\r\n\r\n{}");
    let fixed = [
        (deep.as_str(), false, true),
        ("HTTP/1.0 200 OK\r\n\r\n{}", false, false),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{}",
            false,
            false,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{",
            false,
            false,
        ),
        ("HTTP/1.1 200 OK\r\n\r\n[]", false, true),
        ("HTTP/1.1 200 OK\r\n\r\n[]", false, false),
        ("HTTP/1.1 200 OK\r\n\r\n{\"a\":1,\"a\":2}", false, false),
        ("HTTP/1.1 200 OK\r\n\r\n{\"x\":NaN}", false, false),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n",
            false,
            false,
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{",
            false,
            false,
        ),
        ("HTTP/1.1 404 Not Found\r\n\r\n", true, false),
        ("HTTP/1.1 405 Refused\r\n\r\n", true, false),
        ("HTTP/1.1 301 Redirect\r\n\r\n", true, false),
        ("HTTP/1.1 429 Slow\r\n\r\n", true, false),
        (
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n\r\n{}",
            false,
            false,
        ),
        (interim[0].as_str(), false, false),
        (interim[1].as_str(), false, false),
        (interim[2].as_str(), false, false),
        ("", false, false),
        ("garbage\r\n", false, false),
        ("HTTP/4 200 OK\r\n", false, false),
        ("timeout", false, false),
        ("oversize", false, false),
    ];
    for (method, path) in [
        ("GET", "/a b"),
        ("X\n", "/"),
        ("POST", "/λ"),
        ("HEAD", "/"),
        ("GET", "/é😀"),
        ("GET", ""),
    ] {
        inputs.push(Value::object(vec![
            ("op", s("request")),
            ("method", s(method)),
            ("path", s(path)),
            ("optional", Bool(false)),
            ("array", Bool(false)),
            ("responses", Array(vec![response(200, &Object(vec![]))])),
        ]));
    }
    for i in 0..fixed.len() + n {
        let (reply, optional, array) = if let Some(&(r, opt, a)) = fixed.get(i) {
            (s(r), opt, a)
        } else {
            let status = *rng.choice(&[
                200, 200, 200, 302, 404, 405, 408, 429, 500, 501, 502, 503, 504,
            ]);
            let body = rng
                .choice(&[Array(vec![]), Object(vec![]), Null, num(12)])
                .clone();
            (
                response(status, &body),
                rng.below(2) == 0,
                rng.below(2) == 0,
            )
        };
        inputs.push(Value::object(vec![
            ("op", s("request")),
            ("optional", Bool(optional)),
            ("array", Bool(array)),
            ("responses", Array(vec![reply])),
        ]));
    }
    parity(&inputs);
}

// eci_fast_check_adapter.py: def loaded_evidence(self)
fn slots() -> Value {
    Array(vec![Value::object(vec![
        ("id", num(0)),
        ("is_processing", Bool(false)),
    ])])
}

#[test]
fn idle_slot_ids() {
    let mut p = props();
    p.set("total_slots", num(2));
    let mut inputs = vec![];
    for id in [num(1), num(0), num(2), Bool(true), Float(1.0), Null] {
        let data = Array(
            [id.clone(), num(0)]
                .into_iter()
                .map(|id| Value::object(vec![("id", id), ("is_processing", Bool(false))]))
                .collect(),
        );
        let replies = vec![
            response(200, &p),
            response(200, &models()),
            response(200, &data),
        ];
        let case = Value::object(vec![
            ("op", s("loaded_evidence")),
            ("responses", Array(replies)),
        ]);
        let fixture = Fixture {
            replies: array(at(&case, "responses")),
            requests: RefCell::new(vec![]),
        };
        let result = invoke(&case, &fixture, &mut json::PyStr::new(), &mut String::new());
        assert_eq!(result.is_ok(), id == num(1), "{id:?}");
        inputs.push(case);
    }
    parity(&inputs);
}

#[test]
fn busy_slot_precedes_missing_id() {
    let mut p = props();
    p.set("total_slots", num(2));
    for (busy, reason) in [(true, "lane is busy"), (false, "slot IDs")] {
        let data = Array(vec![
            Value::object(vec![("is_processing", Bool(false))]),
            Value::object(vec![("id", num(1)), ("is_processing", Bool(busy))]),
        ]);
        let fixture = Fixture {
            replies: &[
                response(200, &p),
                response(200, &models()),
                response(200, &data),
            ],
            requests: RefCell::new(vec![]),
        };
        let mut adapter =
            OpenAIAdapter::with_transport(&s(URL), &s(MODEL), &Null, &fixture).unwrap();
        adapter.discover().unwrap();
        let error = adapter.loaded_evidence().unwrap_err();
        assert!(error.message.starts_with(reason), "{}", error.message);
    }
}

#[test]
fn gsm_explicit_units() {
    let mut inputs = vec![];
    for (gold, reply, outcome) in [
        ("5 hours", "5 minutes", "wrong"),
        ("5 kg", "5 g", "wrong"),
        ("1 cent", "$1", "wrong"),
        ("1 cent", "1 cents", "correct"),
        ("5 kg", "5 kilograms", "correct"),
        ("5 metres", "5 m", "correct"),
        ("5 hours", "5", "correct"),
        ("5", "5 cents", "unparsed"),
    ] {
        let case = Value::object(vec![
            ("op", s("answer")),
            ("benchmark", s("gsm8k")),
            (
                "row",
                Value::object(vec![("question", s("Calculate.")), ("answer", s(gold))]),
            ),
            ("responses", Array(vec![response(200, &completion(reply))])),
        ]);
        let fixture = Fixture {
            replies: array(at(&case, "responses")),
            requests: RefCell::new(vec![]),
        };
        let result = invoke(&case, &fixture, &mut json::PyStr::new(), &mut String::new()).unwrap();
        assert_eq!(at(&result, "outcome"), &s(outcome), "{gold} vs {reply}");
        inputs.push(case);
    }
    parity(&inputs);
}

#[test]
// eci_fast_check_adapter.py: def discover(self)
fn discovery() {
    let (mut rng, n) = fuzz();
    let mut inputs = vec![];
    for i in 0..n + 24 {
        let mut p = props();
        let mut m = models();
        let (mut ps, mut ms) = (200, 200);
        let mut meta = at(&array(at(&m, "data"))[0], "meta").clone();
        let mut hardware = at(&p, "hardware").clone();
        match i {
            0 => (),
            1 => ps = 404,
            2 => ms = 405,
            3 => {
                ps = 404;
                ms = 404;
            }
            4 => m.set("data", Null),
            5 => m.set("data", Array(vec![])),
            6 => m.set("data", Array(vec![array(at(&m, "data"))[0].clone(); 2])),
            7 => meta = Null,
            8 => p.set("model", Value::object(vec![("id", s("other"))])),
            9 => {
                p.set("model", Null);
                ms = 404;
            }
            10 => meta.set("file_size_bytes", num(129)),
            11 => meta.set("sha256", s("bad")),
            12 => meta.set("file_sha256", s("b".repeat(64))),
            13 => meta.set("quantization", s("Q8_0")),
            14 => meta.set("hardware", Null),
            15 => meta.set("hardware", Value::object(vec![("memory_bytes", num(8193))])),
            16 => hardware.set("available_memory_bytes", num(0)),
            17 => hardware.set("memory_bytes", num(0)),
            18 => p.set(
                "nested",
                Array(vec![Value::object(vec![(
                    "available_memory_bytes",
                    num(7),
                )])]),
            ),
            19 => p.set("build_info", s("fixture")),
            20 => p.set("default_generation_settings", Null),
            21 => p.set(
                "default_generation_settings",
                Value::object(vec![("n_ctx", num(1024))]),
            ),
            22 => hardware.set("cpu", s("unit.local")),
            23 => hardware.set("gpu", s("alternate")),
            _ => {
                let value = rng
                    .choice(&[num(0), num(128), num(8192), Null, Bool(true), s("fixture")])
                    .clone();
                match rng.below(4) {
                    0 => hardware.set(
                        rng.choice(&["cpu", "gpu", "memory_bytes", "available_memory_bytes"]),
                        value,
                    ),
                    1 => p.set(
                        rng.choice(&["build_info", "default_generation_settings", "model"]),
                        value,
                    ),
                    2 => meta.set(
                        rng.choice(&["sha256", "size", "ftype", "n_ctx", "hardware"]),
                        value,
                    ),
                    _ => meta.set(
                        "hardware",
                        Value::object(vec![(
                            *rng.choice(&["memory_bytes", "available_memory_bytes", "cpu"]),
                            value,
                        )]),
                    ),
                }
            }
        }
        p.set("hardware", hardware);
        if !(4..=6).contains(&i) {
            m.set(
                "data",
                Array(vec![Value::object(vec![("id", s(MODEL)), ("meta", meta)])]),
            );
        }
        inputs.push(Value::object(vec![
            ("op", s("discover")),
            ("responses", Array(vec![response(ps, &p), response(ms, &m)])),
        ]));
    }
    parity(&inputs);
}

#[test]
// eci_fast_check_adapter.py: def loaded_evidence(self)
fn evidence() {
    let (mut rng, n) = fuzz();
    let mut inputs = vec![];
    for i in 0..n + 19 {
        let mut p = props();
        let mut m = models();
        let mut data = slots();
        let (mut ms, mut ss) = (200, 200);
        match i {
            0 => (),
            1 => p.set("is_sleeping", Bool(false)),
            2 => p.set("is_sleeping", Bool(true)),
            3 => p.set("is_sleeping", Null),
            4 => p.set("model_alias", s("other")),
            5 => p.set("model_alias", s(MODEL)),
            6 => p.set("model", Null),
            7 => ms = 404,
            8 => m.set(
                "data",
                Array(vec![
                    array(at(&m, "data"))[0].clone(),
                    Value::object(vec![("id", s("other"))]),
                ]),
            ),
            9 => p.set("default_generation_settings", Null),
            10 => p.set(
                "default_generation_settings",
                Value::object(vec![("n_ctx", num(2048))]),
            ),
            11 => ss = 404,
            12 => data = Array(vec![]),
            13 => data = Array(vec![Null]),
            14 => data = Array(vec![Value::object(vec![("is_processing", num(0))])]),
            15 => p.set("total_slots", num(2)),
            16 => p.set("total_slots", Bool(true)),
            17 => {
                data = Array(vec![Value::object(vec![
                    ("id", num(0)),
                    ("is_processing", Bool(true)),
                ])])
            }
            18 => {
                data = Array(vec![Value::object(vec![
                    ("id", num(0)),
                    ("is_processing", Bool(false)),
                    ("available_memory_bytes", num(0)),
                ])])
            }
            _ => {
                let value = rng
                    .choice(&[
                        num(0),
                        num(1),
                        num(2),
                        Null,
                        Bool(false),
                        Bool(true),
                        s(MODEL),
                    ])
                    .clone();
                match rng.below(3) {
                    0 => p.set(
                        rng.choice(&["is_sleeping", "model_alias", "total_slots"]),
                        value,
                    ),
                    1 => p.set(
                        "default_generation_settings",
                        Value::object(vec![("n_ctx", value)]),
                    ),
                    _ => data = Array(vec![Value::object(vec![("is_processing", value)])]),
                }
            }
        }
        inputs.push(Value::object(vec![
            ("op", s("loaded_evidence")),
            (
                "responses",
                Array(vec![
                    response(200, &p),
                    response(ms, &m),
                    response(ss, &data),
                ]),
            ),
        ]));
    }
    parity(&inputs);
}

#[test]
// eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
fn answers() {
    let (mut rng, n) = fuzz();
    let mut inputs = vec![];
    for i in 0..n + 26 {
        let mut sample = row();
        let mut benchmark = "arc";
        let mut opts = Object(vec![]);
        let mut context = Null;
        let mut reply = completion("A");
        let mut choice = array(at(&reply, "choices"))[0].clone();
        let mut message = at(&choice, "message").clone();
        let mut replies = vec![];
        let mut status = 200;
        match i {
            0 => (),
            1 => context = num(1024),
            2 => context = num(1),
            3 => opts.set("disable_thinking", Bool(true)),
            4 => replies.push(response(503, &Null)),
            5 => {
                replies.push(response(408, &Null));
                status = 500;
            }
            6 => status = 401,
            7 => replies.push(s("timeout")),
            8 => reply.set("model", s("other")),
            9 => reply.set("choices", Array(vec![])),
            10 => reply.set("choices", Array(vec![Null])),
            11 => choice.set("message", Null),
            12 => message.set("content", num(12)),
            13 => message.set("reasoning_content", Bool(true)),
            14 => choice.set("finish_reason", s(" ")),
            15 => choice.set("sample", Null),
            16 => reply.set("sample", Array(vec![])),
            17 => {
                message.set("content", Null);
                message.set("reasoning_content", s("pending"));
            }
            18 => {
                choice.set("finish_reason", s("length"));
                message.set("content", s(""));
            }
            19 => choice.set("sample", Value::object(vec![("limit", num(0))])),
            20 => reply.set("usage", Null),
            21 => reply.set("usage", Bool(true)),
            22 => reply.set(
                "usage",
                Value::object(vec![("completion_tokens", Bool(false))]),
            ),
            23 => {
                benchmark = "gsm8k";
                sample = Value::object(vec![("question", s("Count.")), ("answer", s("#### 12"))]);
                message.set("content", s("#### 12 dollars"));
            }
            24 => sample.set("answer", Null),
            25 => replies.push(s("HTTP/4 200 OK\r\n")),
            _ => {
                let noise = soup(&mut rng, 4);
                let value = rng
                    .choice(&[
                        num(0),
                        Value::integer(-1),
                        Null,
                        Bool(true),
                        s(""),
                        s("B"),
                        s("A"),
                        s(noise),
                    ])
                    .clone();
                match rng.below(5) {
                    0 => message.set(rng.choice(&["content", "reasoning_content"]), value),
                    1 => choice.set("finish_reason", value),
                    2 => reply.set(
                        "usage",
                        Value::object(vec![(
                            *rng.choice(&["completion_tokens", "prompt_tokens"]),
                            value,
                        )]),
                    ),
                    3 => reply.set("sample", Value::object(vec![("limit", value)])),
                    _ => {
                        context = num(rng.below(10000));
                        message.set("content", value);
                    }
                }
            }
        }
        if i != 11 {
            choice.set("message", message);
        }
        if !(9..=10).contains(&i) {
            reply.set("choices", Array(vec![choice]));
        }
        replies.push(response(status, &reply));
        inputs.push(Value::object(vec![
            ("op", s("answer")),
            ("options", opts),
            ("ctx", context),
            ("row", sample),
            ("benchmark", s(benchmark)),
            ("responses", Array(replies)),
        ]));
    }
    parity(&inputs);
}

#[test]
// eci_fast_check_adapter.py: def atomic_json(path, value)
fn atomic_publication() {
    let (mut rng, n) = fuzz();
    let inputs: Vec<_> = (0..n + 4)
        .map(|i| {
            let value = match i {
                0 => Null,
                1 => Array(vec![]),
                2 => s("λ🦀"),
                3 => num(12),
                _ => Value::object(vec![
                    ("text", s(soup(&mut rng, 8))),
                    ("nested", Array(vec![Bool(true), num(rng.below(512))])),
                ]),
            };
            Value::object(vec![
                ("op", s("atomic_json")),
                ("input", s("old")),
                ("value", value),
            ])
        })
        .collect();
    parity(&inputs);
}

#[test]
// eci_fast_check_adapter.py: def output_lock(output)
fn writer_exclusion() {
    let inputs = [false, true]
        .map(|nested| Value::object(vec![("op", s("output_lock")), ("nested", Bool(nested))]));
    parity(&inputs);
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
fn samples(items: usize) -> Value {
    let rows = (0..items)
        .map(|i| {
            let mut r = row();
            r.set("id", s(i.to_string()));
            r
        })
        .collect();
    s(fast::canonical(&Value::object(vec![(
        "arc",
        Value::object(vec![("items", Array(rows))]),
    )])))
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
fn responses(loaded: bool) -> Vec<Value> {
    let mut replies = vec![response(200, &props()), response(200, &models())];
    if loaded {
        replies.push(response(200, &slots()));
    }
    replies.push(response(200, &completion("Answer: A")));
    replies
}

#[test]
// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
fn runs() {
    let (mut rng, n) = fuzz();
    let mut inputs = vec![];
    for i in 0..n + 28 {
        let mut x = Value::object(vec![("op", s("run")), ("input", samples(1))]);
        let mut options = Value::object(vec![
            ("file_size_bytes", num(128)),
            ("available_memory_bytes", num(4096)),
        ]);
        let mut replies = responses(false);
        match i {
            0 => (),
            1 => {
                x.set("repeat", num(2));
                replies.extend(responses(false));
            }
            2 => x.set("files", num(2)),
            3 => x.set("old_plan", Object(vec![])),
            4 => x.set("locked", Bool(true)),
            5 => x.set("input", s("{")),
            6 => x.set("input", s("{\"a\":1,\"a\":1}")),
            7 => x.set("input", s("[]")),
            8 => options.set("already_loaded", Null),
            9 => options.set("already_loaded", Bool(true)),
            10 => options.set("available_memory_bytes", num(0)),
            11 => options.set("quantization", s("invalid/device")),
            12 => options.set("quantization", s("Q8_0")),
            13 => options.set("model_sha256", s("b".repeat(64))),
            14 => options.set("cpu", s("conflict")),
            15 => options.set("machine_label", s("bad.local")),
            16 => options.set("memory_bytes", num(10)),
            17 => options.set("available_memory_bytes", num(16384)),
            18 => {
                options.set("quantization", s("q4-k-m"));
                options.set("memory_bytes", num(8192));
                options.set("disable_thinking", Bool(true));
                options.set("model_label", s("public"));
                options.set("machine_label", s("workstation"));
                options.set("runtime_build_id", s("fixture build"));
                options.set("wall_budget_s", s("12.0"));
            }
            19..=22 => {
                options.set("available_memory_bytes", Null);
                options.set("already_loaded", Bool(true));
                replies = responses(true);
                match i {
                    20 => options.set("file_size_bytes", Null),
                    21 => {
                        let mut p = props();
                        p.set("available_memory_bytes", num(0));
                        replies[0] = response(200, &p);
                    }
                    22 => replies[2] = response(404, &Null),
                    _ => (),
                }
            }
            23 => replies[0] = response(404, &Null),
            24 => replies[2] = response(403, &Null),
            25 => replies.insert(2, response(503, &Null)),
            26 => x.set("input", s("{\"arc\":{\"items\":[{\"id\":\"x\"}]}}")),
            27 => {
                let mut p = props();
                p.set(
                    "hardware",
                    Value::object(vec![("available_memory_bytes", num(2048))]),
                );
                replies[0] = response(200, &p);
                options.set("available_memory_bytes", Null);
            }
            _ => {
                let key = *rng.choice(&[
                    "available_memory_bytes",
                    "model_sha256",
                    "file_size_bytes",
                    "already_loaded",
                    "memory_bytes",
                    "quantization",
                    "max_tokens",
                    "count",
                    "cpu",
                    "gpu",
                    "wall_budget_s",
                    "timeout",
                ]);
                let noise = soup(&mut rng, 6);
                let value = rng
                    .choice(&[
                        num(0),
                        num(128),
                        num(8192),
                        Null,
                        Bool(false),
                        s("Q4_K_M"),
                        s(noise),
                    ])
                    .clone();
                options.set(key, value);
            }
        }
        x.set("options", options);
        x.set("responses", Array(replies));
        inputs.push(x);
    }
    parity(&inputs);
}

#[test]
// eci_fast_check_adapter.py: def main(argv=None)
fn cli() {
    let (mut rng, n) = fuzz();
    let mut inputs = vec![];
    for i in 0..n + 26 {
        let mut args = vec![
            "--base-url",
            URL,
            "--model",
            MODEL,
            "--samples",
            "@sample",
            "--output-dir",
            "@output",
            "--file-size-bytes",
            "128",
            "--available-memory-bytes",
            "4096",
        ];
        let mut replies = responses(false);
        let mut input = samples(1);
        let mut columns = "80";
        match i {
            0 => (),
            1 => args.clear(),
            2 => args = vec!["--help"],
            3 => args = vec!["--samples"],
            4 => args = vec!["--m", "nothing"],
            5 => args.insert(6, "@sample"),
            6 => args.extend(["--count", "invalid"]),
            7 => args.extend(["--max-tokens", "1"]),
            8 => args.extend(["--timeout", "0.0"]),
            9 => args.extend(["--timeout", "xxx"]),
            10 => args.push("--already-loaded"),
            11 => args.extend(["--disable-thinking", "--timeout", "20"]),
            12 => args.extend(["--wall-budget-s", "1e-5"]),
            13 => replies[0] = response(500, &Null),
            14 => replies[0] = s("interrupt"),
            15 => {
                input = samples(5);
                replies.truncate(2);
                replies.extend(vec![response(400, &Null); 3]);
            }
            16 => args[0] = "--ba",
            17 => input = s("bad JSON"),
            18 => args = vec!["--samples=one", "two"],
            19 => args = vec!["-h"],
            20 => replies[2] = s("interrupt"),
            21..=25 => {
                let (depth, leaf) =
                    [(990, ""), (991, ""), (993, ""), (989, "0"), (991, "0")][i - 21];
                let value = "[".repeat(depth) + leaf + &"]".repeat(depth);
                replies = vec![s(format!("HTTP/1.1 200 OK\r\n\r\n{{\"x\":{value}}}")); 2];
            }
            _ => {
                columns = rng.choice(&["25", "40", "64", "80", "90", "119", "128", "160"]);
                let flags = [
                    "--base-url",
                    "--model",
                    "--samples",
                    "--count",
                    "--max-tokens",
                    "--already-loaded",
                    "--output-dir",
                    "--timeout",
                    "--cpu",
                    "--m",
                    "--unknown",
                    "--help",
                    "-h",
                    "--",
                    "-1",
                    "42",
                    "s",
                    "x=y",
                ];
                args = (0..rng.below(10)).map(|_| *rng.choice(&flags)).collect();
            }
        }
        inputs.push(Value::object(vec![
            ("op", s("cli")),
            ("input", input),
            ("args", Array(args.into_iter().map(s).collect())),
            ("responses", Array(replies)),
            ("columns", s(columns)),
        ]));
    }
    parity(&inputs);
}

#[test]
// eci_fast_check_adapter.py: def main(argv=None)
fn checkpoint_input_errors() {
    let args = [
        "--base-url",
        URL,
        "--model",
        MODEL,
        "--samples",
        "@sample",
        "--output-dir",
        "@output",
        "--file-size-bytes",
        "128",
        "--available-memory-bytes",
        "4096",
    ];
    let mut late = b"[]\r\n".to_vec();
    late.resize(8192, b' ');
    late.push(0xff);
    for bytes in [
        Some(&b"\xff"[..]),
        Some(b"[]\n"),
        Some(b"null\n"),
        None,
        Some(b"[]\n\xff"),
        Some(&late),
    ] {
        let checkpoint = bytes.map_or(Null, |b| Array(b.iter().map(|&v| num(v.into())).collect()));
        parity(&[Value::object(vec![
            ("op", s("cli")),
            ("input", samples(1)),
            ("args", Array(args.iter().map(s).collect())),
            ("responses", Array(responses(false))),
            ("checkpoint", checkpoint),
        ])]);
    }
}

#[path = "eci_fast_check_adapter/surrogates.rs"]
mod surrogates;
