mod checkout;
pub mod suite_oracle;

use agiw_orchestrator_mcp::{
    argparse::Parsed,
    fleet_jev::{self as jev, JevJudge},
    free_pool_call::{self as pool, Credentials, Post, Reply, Runtime},
    https_curl::Curl,
    json::Value as V,
    nisi_release_pin as pin,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};
use suite_oracle::{corpus, oracle_io::python, soup, Oracle};

const SAMPLE: &str = "fixture-only\\\"end";
const ANSWER: &str =
    r#"{"model":"jev-1.16.0","answers":{"plan":{"choice":"direct"},"underspecified":{"noul":0}}}"#;
const MANIFEST: &str =
    r#"{"version":"1.2.3","source_url":"https://github.com/example/nisi/releases/tag/v1.2.3"}"#;
const TAG: &str = "https://github.com/example/nisi/releases/download/v1.2.3/manifest.json";
const ASSET: &str = "https://release-assets.githubusercontent.com/file?sig=signed-fixture";
const OBJECT: &str = "https://objects.githubusercontent.com/data";
type Answer<'a> = (u16, &'a str, &'a str, &'a str);

struct Pool(Curl);

impl Runtime for Pool {
    // free_pool_call.py: def _free_pool_key(machine)
    fn credentials(&self, _: &V) -> Credentials<'_> {
        Credentials {
            free_key: SAMPLE,
            ..Credentials::default()
        }
    }

    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    fn send(&mut self, request: Post<'_>) -> Reply {
        self.0.pool(request)
    }
}

// fleet_jev.py: def __call__(self, state, questions)
fn fixture() -> Oracle {
    let oracle = Oracle::new(include_str!("https_curl.pyfragment"));
    let script = oracle.home.join("curl-fixture");
    let source = include_str!("https_curl_fake.pyfragment");
    fs::write(&script, format!("#!{} -IS\n{source}", python().display())).unwrap();
    fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
    oracle
}

// nisi_release_pin.py: def _fetch_latest_release_pin(upstream)
fn compare(oracle: &mut Oracle, program: &str, replies: &[Answer<'_>]) {
    let answers = replies
        .iter()
        .map(|&(code, data, location, mode)| {
            V::Array(vec![
                V::integer(code.into()),
                V::string(data),
                V::string(location),
                V::string(mode),
            ])
        })
        .collect();
    let expected = oracle.ask(&V::Array(vec![V::string(program), V::Array(answers)]));
    let mode = replies[0].3;
    let curl = Curl::new(oracle.home.join(if mode == "missing" {
        "absent"
    } else {
        "curl-fixture"
    }));
    let actual = match program {
        "jev" => {
            let credential = if mode == "echo" {
                "fixture-only"
            } else {
                SAMPLE
            };
            let judge = JevJudge::new(credential, jev::JEV_MODEL, 60.0);
            let state = V::object(vec![("task", V::string("quote \" and \\ and \u{2603}"))]);
            judge
                .call(&state, &jev::plan_questions(), curl.jev_opener())
                .unwrap_or_else(|e| V::string(e.message))
        }
        "pool" => {
            let timeout = if mode == "hang" { 1.0 } else { 2.5 };
            let start = Instant::now();
            let null = V::Null;
            let result = pool::post(
                &V::object(vec![]),
                "a",
                "sample",
                500,
                timeout,
                &null,
                &mut Pool(curl),
            );
            if mode == "hang" {
                assert!(start.elapsed() < Duration::from_secs(6));
            }
            result.unwrap_or_else(|e| {
                V::Array(vec![
                    V::string(e.code),
                    V::integer(e.exit_code.into()),
                    e.detail,
                ])
            })
        }
        "main" => match pin::main(&[], Some("80"), checkout::root(), |r| curl.release(r)) {
            Parsed::Exit {
                code,
                stdout,
                stderr,
            } => V::Array(vec![
                V::integer(code.into()),
                V::string(stdout),
                V::string(stderr),
            ]),
            _ => panic!("expected exit"),
        },
        "pin" => match pin::fetch_latest_release_pin("example/nisi", |r| curl.release(r)) {
            Ok(latest) => V::Array(vec![
                V::string(latest.version),
                V::string(latest.manifest_sha256),
            ]),
            Err(error) => V::string(error.message),
        },
        _ => panic!("unknown fixture"),
    };
    assert_eq!(actual, expected, "{program} {mode}");
    assert_eq!(oracle.ask(&V::string("check")), V::Bool(true));
}

#[test]
// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
fn pool_preserves_bytes_errors_and_deadline() {
    let mut oracle = fixture();
    for answer in [
        (200, "{\"id\":\"200\"}\n", "", ""),
        (201, "{}", "", ""),
        (302, "", ASSET, ""),
        (402, "{}", "", ""),
        (429, r#"{"error":{"code":"limited"}}"#, "", ""),
        (500, "bad", "", ""),
        (600, "{}", "", ""),
        (999, "{}", "", ""),
        (0, "", "", "network"),
        (0, "", "", "broken"),
        (0, "", "", "missing"),
        (0, "", "", "killed"),
        (0, "", "", "timeout"),
        (0, "", "", "hang"),
    ] {
        compare(&mut oracle, "pool", &[answer]);
    }
}

#[test]
// fleet_jev.py: def __call__(self, state, questions)
fn judge_accepts_only_a_valid_bounded_200() {
    let mut oracle = fixture();
    for code in [200, 201, 204, 301, 302, 303, 307, 308, 401, 503] {
        compare(&mut oracle, "jev", &[(code, ANSWER, ASSET, "")]);
    }
    let echo = ANSWER.replacen('{', r#"{"extra":"fixture-only","#, 1);
    compare(&mut oracle, "jev", &[(200, &echo, "", "echo")]);
    compare(&mut oracle, "jev", &[(503, "", "", "large")]);
    for body in [
        "{",
        "null",
        r#"{"a":1,"a":2}"#,
        &ANSWER.replace(jev::JEV_MODEL, "different"),
    ] {
        compare(&mut oracle, "jev", &[(200, body, "", "")]);
    }
    for mode in [
        "binary",
        "limit",
        "large",
        "cap",
        "overflow",
        "read_timeout",
    ] {
        compare(&mut oracle, "jev", &[(200, ANSWER, "", mode)]);
    }
    for mode in ["timeout", "network", "missing", "broken", "killed", "zero"] {
        compare(&mut oracle, "jev", &[(0, "", "", mode)]);
    }
}

#[test]
// nisi_release_pin.py: def redirect_request(self, req, fp, code, msg, headers, newurl)
fn release_history_checks_each_hop_before_sending() {
    let mut oracle = fixture();
    let tag = (302, "discard", TAG, "");
    let asset = (307, "", ASSET, "");
    let object = (308, "", OBJECT, "");
    let ok = (200, MANIFEST, "", "");
    compare(&mut oracle, "pin", &[tag, asset, object, ok]);
    compare(&mut oracle, "pin", &[(302, "", TAG, "large"), ok]);
    compare(
        &mut oracle,
        "pin",
        &[
            (301, "", "../../download/v1.2.3/manifest.json", ""),
            (303, "", ASSET, ""),
            ok,
        ],
    );
    compare(&mut oracle, "pin", &[ok]);
    compare(&mut oracle, "pin", &[tag, tag, ok]);
    compare(&mut oracle, "pin", &[tag, asset, object, tag]);
    compare(&mut oracle, "pin", &[asset; 5]);
    for target in [
        "https://example.invalid/manifest.json",
        "http://github.com/",
        "https://github.com:444/",
        "https://github.com:bad/",
        "https://github.com:70000/",
        "https://github.com/#fragment",
        "https://user@github.com/",
        "https://github.com.example.invalid/",
        "file:///untrusted",
    ] {
        compare(&mut oracle, "pin", &[tag, (302, "", target, "")]);
    }
}

#[test]
// nisi_release_pin.py: def _fetch_latest_release_pin(upstream)
fn release_status_size_decode_and_transport_errors() {
    let mut oracle = fixture();
    let tag = (302, "", TAG, "");
    for code in [201, 204, 300, 302, 304, 404, 429, 500, 600] {
        compare(&mut oracle, "pin", &[(code, "", "", "")]);
    }
    compare(&mut oracle, "pin", &[(404, "", "", "large")]);
    for mode in ["timeout", "network", "missing", "broken", "killed", "zero"] {
        compare(&mut oracle, "pin", &[(0, "", "", mode)]);
    }
    for mode in [
        "binary",
        "limit",
        "large",
        "cap",
        "overflow",
        "read_timeout",
    ] {
        compare(&mut oracle, "pin", &[tag, (200, MANIFEST, "", mode)]);
    }
    for body in [
        "{",
        "[]",
        "{}",
        r#"{"version":"bad"}"#,
        r#"{"version":1,"version":2}"#,
        &MANIFEST.replace("1.2.3", "1.2.4"),
        &MANIFEST.replace("example", "other"),
    ] {
        compare(&mut oracle, "pin", &[tag, (200, body, "", "")]);
    }
}

#[test]
// nisi_release_pin.py: def main(argv=None)
fn release_program_reports_missing_asset() {
    let mut oracle = fixture();
    compare(&mut oracle, "main", &[(404, "", "", "")]);
}

#[test]
// nisi_release_pin.py: def _fetch_latest_release_pin(upstream)
fn canned_response_corpus() {
    let mut oracle = fixture();
    let (mut rng, count) = corpus(16);
    for _ in 0..count {
        let body = soup(&mut rng, 20);
        let code = if rng.below(2) == 0 {
            200
        } else {
            100 + rng.below(500) as u16
        };
        let answer = (code, body.as_str(), "", "");
        compare(&mut oracle, "jev", &[answer]);
        compare(&mut oracle, "pin", &[(302, "", TAG, ""), answer]);
    }
}

#[test]
// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
fn pool_reads_only_response_prefix() {
    let mut oracle = fixture();
    for answer in [
        (200, r#"{"id":"ok"}"#, "", "large"),
        (
            429,
            r#"{"error":{"code":"insufficient_quota"}}"#,
            "",
            "large",
        ),
        (201, r#"{"id":"ok"}"#, "", "continue"),
    ] {
        compare(&mut oracle, "pool", &[answer]);
    }
}

#[test]
fn pool_skips_bounded_interim_responses() {
    let oracle = fixture();
    let stub = oracle.home.join("curl-fixture");
    let run = |prefix: &str| {
        fs::write(
            &stub,
            format!(
                "#!/bin/sh\n/bin/cat >/dev/null\nprintf '{prefix}HTTP/2 200 OK\\r\\n\\r\\n{{}}'\n"
            ),
        )
        .unwrap();
        Curl::new(&stub).pool(Post {
            endpoint: pool::ENDPOINT,
            headers: V::Object(vec![]),
            source: pool::Source::Free,
            body: "{}",
            timeout: 2.,
            follow_redirects: false,
        })
    };
    let hints = "HTTP/2 103 Early Hints\r\nLink: /example\r\n\r\n";
    assert!(matches!(run(&hints.repeat(2)),Reply::Success(body) if body == b"{}"));
    assert!(matches!(run(&hints.repeat(100)), Reply::Network));
    assert!(matches!(
        run("HTTP/1.1 101 Switching Protocols\r\n\r\n"),
        Reply::Http(101, _)
    ));
}
