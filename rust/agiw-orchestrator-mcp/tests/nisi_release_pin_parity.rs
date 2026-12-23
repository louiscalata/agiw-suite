mod checkout;
mod fuzz_support;
mod l15;
use agiw_orchestrator_mcp::{
    argparse::Parsed,
    bundle_nisi,
    json::{self, Value as V},
    nisi_release_pin::{self as pin, Error, NisiPin, ReleaseRedirects, Request, Response},
    sha256::hexdigest,
};
use fuzz_support::{soup, XorShift64Star};

const LATEST: &str = "https://github.com/example/nisi/releases/latest/download/manifest.json";
const TAG: &str = "https://github.com/example/nisi/releases/download/v1.2.3/manifest.json";
const BODY: &str =
    r#"{"version":"1.2.3","source_url":"https://github.com/example/nisi/releases/tag/v1.2.3"}"#;

// nisi_release_pin.py: def pin_from_manifest_bytes(data)
fn pair(pin: NisiPin) -> V {
    V::Array(vec![V::string(pin.version), V::string(pin.manifest_sha256)])
}

// nisi_release_pin.py: def _fetch_latest_release_pin(upstream)
fn download(op: &str, args: &[String]) -> Result<(V, String, String), Error> {
    let (mode, body, url, tag) = (&args[0], &args[1], &args[2], &args[3]);
    let mut step = 0;
    let asset = "https://objects.githubusercontent.com/file";
    let get = |req: &Request| {
        assert_eq!(req.method, "GET");
        assert_eq!(
            req.headers,
            [
                ("Accept", "application/octet-stream, application/json"),
                ("Accept-Encoding", "identity"),
                ("User-Agent", "agiw-suite-nisi-pin-check")
            ]
        );
        assert_eq!(req.timeout, 30);
        assert_eq!(req.read_limit, 65_537);
        assert_eq!(req.url, [url, tag, asset][step]);
        step += 1;
        match mode.as_str() {
            "network" => Response::UrlError,
            "404" | "500" => Response::HttpError(mode.parse().expect("status")),
            "host" => Response::Redirect {
                code: 302,
                url: "https://example.invalid/".into(),
            },
            "missing" => Response::Body {
                status: 200,
                body: body.as_bytes().to_vec(),
            },
            _ if step == 1 => Response::Redirect {
                code: 302,
                url: tag.clone(),
            },
            _ if step == 2 => Response::Redirect {
                code: 307,
                url: asset.into(),
            },
            _ => Response::Body {
                status: if mode == "status" { 201 } else { 200 },
                body: body.as_bytes()[..body.len().min(req.read_limit)].to_vec(),
            },
        }
    };
    if op == "main" {
        let Parsed::Exit {
            code,
            stdout,
            stderr,
        } = pin::main(&args[4..], Some("80"), checkout::root(), get)
        else {
            panic!("expected exit")
        };
        return Ok((V::integer(code.into()), stdout, stderr));
    }
    let latest = pin::fetch_latest_release_pin("example/nisi", get)?;
    Ok((pair(latest), String::new(), String::new()))
}

// nisi_release_pin.py: def main(argv=None)
fn run(op: &str, args: &[String]) -> Result<(V, String, String), Error> {
    let a = args;
    let result = match op {
        "error" => return Err(Error::nisi_pin_error(&a[0], &a[1])?),
        "new" => pair(NisiPin::new(&a[0], &a[1])?),
        "version" => V::Array(
            pin::version_key(&a[0])?
                .into_iter()
                .map(|n| V::Integer(n.lexeme()))
                .collect(),
        ),
        "repo" => V::string(pin::require_upstream(&a[0])?),
        "pairs" => pin::object_pairs(
            a.iter()
                .enumerate()
                .map(|(i, k)| (k.clone(), V::integer(i as i128)))
                .collect(),
        )?,
        "manifest" => {
            let bytes: Vec<_> = (0..a[0].len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&a[0][i..i + 2], 16).expect("hex"))
                .collect();
            pin::manifest_document(&bytes)?
        }
        "pin" => pair(pin::pin_from_manifest_bytes(a[0].as_bytes())?),
        "upstream" => V::string(pin::upstream_from_manifest(a[0].as_bytes())?),
        "vendored" => pair(pin::vendored_pin(&a[0], a[1].as_bytes())?),
        "compare" => {
            pin::compare_nisi_pin(
                &NisiPin::new(&a[0], &a[1])?,
                &NisiPin::new(&a[2], &a[3])?,
                &a[4],
            )?;
            V::Null
        }
        "tag" => V::string(pin::release_tag(&a[1..], &a[0])?),
        "redirect" => {
            let mut handler = ReleaseRedirects::new();
            let next = handler.redirect_request(
                &a[0],
                !a[1].is_empty(),
                a[2].parse().expect("redirect code"),
                &a[3],
            )?;
            V::Array(vec![
                V::string(next),
                V::Array(handler.urls.into_iter().map(V::string).collect()),
            ])
        }
        "fetch" | "main" => return download(op, args),
        _ => panic!("operation"),
    };
    Ok((result, String::new(), String::new()))
}

#[test]
// nisi_release_pin.py: def main(argv=None)
fn releases() {
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    let mut add = |op: &str, args: &[&str]| {
        let args: Vec<_> = args.iter().map(|s| s.to_string()).collect();
        let row = match run(op, &args) {
            Ok((value, out, err)) => vec![
                value,
                V::Null,
                V::Null,
                V::Null,
                V::string(out),
                V::string(err),
            ],
            Err(e) => vec![
                V::Null,
                V::string(e.code),
                V::string(e.message),
                e.relation.map_or(V::Null, V::string),
                V::string(""),
                V::string(""),
            ],
        };
        expected.push((op.to_string(), V::Array(row)));
        cases.push(V::Array(vec![
            V::string(op),
            V::Array(args.into_iter().map(V::string).collect()),
        ]));
    };
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    for relation in ["behind", "ahead", "mismatch", "other"] {
        add("error", &[relation, "message"]);
    }
    for version in [
        "0.0.0",
        "1.2.3",
        "0.02.0",
        "v1.0.0",
        "1.2.3\n",
        "1.2",
        "1٢.0.0",
        "０.0.0",
        "1.1.1-beta",
        "1.2.9999999999999999999999999999999999999999999999",
    ] {
        add("version", &[version]);
        add("new", &[version, &a]);
    }
    add("new", &["1.2.3", &a.to_uppercase()]);
    for upstream in [
        "a/nisi",
        "-example/nisi",
        "example-/nisi",
        "example/Nisi",
        "a--b/nisi",
        "a/b/nisi",
        &format!("{}/nisi", "x".repeat(39)),
        &format!("{}/nisi", "x".repeat(40)),
    ] {
        add("repo", &[upstream]);
    }
    for names in [vec![], vec!["x", "y"], vec!["x", "y", "x"]] {
        add("pairs", &names);
    }
    for bytes in [
        "ff",
        "feff00",
        "feff007b007d",
        "fffe0000000000",
        "0000feff00110000",
        "efbbbf7b7d",
        "7b2261223a22eda080227d",
        "7b225c7564383030223a312c22eda080223a327d",
        "feff007b0022dfff0022003a0031007d",
    ] {
        add("manifest", &[bytes]);
    }
    for text in [
        BODY,
        "[]",
        "{}",
        "broken",
        r#"{"version":null}"#,
        r#"{"version":"0.0.1","version":"2.3.4"}"#,
        r#"{"version":"1.2.3","owner":{"id":1,"id":2}}"#,
        &BODY.replace("example", "-bad"),
        &BODY.replace("tag/v1", "tag/v2"),
    ] {
        add("pin", &[text]);
        add("upstream", &[text]);
        add("vendored", &[&hexdigest(text.as_bytes()), text]);
    }
    add("vendored", &[&a, BODY]);
    add("vendored", &["x", BODY]);
    for (version, other, hash) in [
        ("1.2.3", "1.2.3", &a),
        ("1.2.3", "1.2.3", &b),
        ("1.2.9", "1.2.10", &b),
        ("4.0.0", "1.0.0", &a),
        ("1٢.1.1", "12.1.1", &a),
    ] {
        add("compare", &[version, &a, other, hash, "example/nisi"]);
    }
    for url in [
        TAG,
        &format!("{TAG}?q=extra#label"),
        "https://github.com:443/",
        "https://objects.githubusercontent.com/a b",
        "https://github.com:abc/",
        "https://github.com:65536/",
        "https://[127.0.0.1]/",
        "https://[bad]/",
        "https://[v3]/",
        "https://github.com:80/",
        "https://name@github.com/",
        "http://github.com/",
        "https://bad.invalid/",
        "relative",
        "https://github.com#x",
        "https://release-assets.githubusercontent.com/",
    ] {
        add("redirect", &["GET", "", "302", url]);
        add("tag", &["example", url]);
    }
    add("tag", &["example", TAG, TAG]);
    for (method, body, code) in [
        ("GET", "body", "301"),
        ("POST", "", "302"),
        ("GET", "", "200"),
        ("GET", "", "301"),
        ("GET", "", "303"),
        ("GET", "", "307"),
        ("GET", "", "308"),
    ] {
        add("redirect", &[method, body, code, TAG]);
    }
    for mode in ["ok", "network", "missing", "host", "404", "500", "status"] {
        add("fetch", &[mode, BODY, LATEST, TAG]);
    }
    for body in [
        "{}",
        &BODY.replace("1.2.3", "1.2.4"),
        &BODY.replace("example", "other"),
        &"x".repeat(65_537),
    ] {
        add("fetch", &["ok", body, LATEST, TAG]);
    }
    let body = fs_read();
    let upstream = pin::upstream_from_manifest(body.as_bytes()).expect("upstream");
    let latest = format!("https://github.com/{upstream}/releases/latest/download/manifest.json");
    let current = latest.replace("latest/download", "download/v0.3.3");
    add("main", &["ok", &body, &latest, &current]);
    add(
        "main",
        &[
            "ok",
            &body.replace("0.3.3", "0.3.4"),
            &latest,
            &current.replace("0.3.3", "0.3.4"),
        ],
    );
    add("main", &["404", "", &latest, &current]);
    add("main", &["ok", &body, &latest, &current, "--help"]);
    add("main", &["ok", &body, &latest, &current, "--unknown"]);
    let (seed, count) = l15::fuzz();
    let mut rng = XorShift64Star::new(seed);
    for _ in 0..count {
        let major = rng.below(100);
        let version = format!("{major}.{}.{}", rng.below(100), rng.below(100));
        let extra = soup(&mut rng, 4);
        let altered = format!("{version}{extra}");
        let changed = BODY.replace("1.2.3", &version);
        add("version", &[&altered]);
        add("new", &[&altered, &a]);
        add("compare", &[&version, &a, "52.4.10", &b, "example/nisi"]);
        add("repo", &[&format!("{extra}/nisi")]);
        add("pin", &[&changed]);
        add("upstream", &[&changed]);
        add("vendored", &[&hexdigest(changed.as_bytes()), &changed]);
        let tag = TAG.replace("1.2.3", &version);
        add("tag", &["example", &tag]);
        add(
            "redirect",
            &[
                "GET",
                "",
                rng.choice(&["301", "302", "303", "307", "308", "200"]),
                &tag,
            ],
        );
        add("fetch", &["ok", &changed, LATEST, &tag]);
    }
    let output = l15::oracle(
        include_str!("nisi_release_pin.pyfragment"),
        &json::dumps(&V::Array(cases), json::DUMPS_COMPACT),
    );
    assert_eq!(output.lines().count(), expected.len());
    for (i, ((op, result), line)) in expected.into_iter().zip(output.lines()).enumerate() {
        assert_eq!(
            json::loads(line, json::LOADS),
            json::Parsed::Value(result),
            "{op} case {i}"
        );
    }
}

// nisi_release_pin.py: def main(argv=None)
fn fs_read() -> String {
    std::fs::read_to_string(bundle_nisi::source(checkout::root()).join("manifest.json"))
        .expect("manifest")
}

#[test]
// nisi_release_pin.py: def main(argv=None)
fn deep_release_manifest() {
    let upstream = pin::upstream_from_manifest(fs_read().as_bytes()).unwrap();
    let latest = format!("https://github.com/{upstream}/releases/latest/download/manifest.json");
    let depth = 10010;
    for body in [
        "[".repeat(depth) + "0" + &"]".repeat(depth),
        r#"{"x":"#.repeat(depth) + "0" + &"}".repeat(depth),
    ] {
        let args = vec![
            "ok".to_owned(),
            body,
            latest.clone(),
            latest.replace("latest/download", "download/v0.3.3"),
        ];
        let input = V::Array(vec![V::Array(vec![
            V::string("main"),
            V::Array(args.iter().cloned().map(V::string).collect()),
        ])]);
        let output = l15::oracle(
            include_str!("nisi_release_pin.pyfragment"),
            &json::dumps(&input, json::DUMPS_COMPACT),
        );
        let error = pin::manifest_document(args[1].as_bytes()).unwrap_err();
        assert_eq!(
            json::loads_with_message(&output).unwrap(),
            V::Array(vec![
                V::Null,
                V::string(error.code),
                V::string(&error.message),
                V::Null,
                V::string(""),
                V::string(""),
            ])
        );
        assert_eq!(
            download("main", &args).unwrap(),
            (
                V::integer(1),
                String::new(),
                format!("RecursionError: {}\n", error.message)
            )
        );
    }
}
