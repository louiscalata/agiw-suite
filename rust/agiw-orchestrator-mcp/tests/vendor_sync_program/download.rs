use super::{compare_tree, native_rename, Oracle};
use crate::suite_oracle::{corpus, oracle_io::python, soup};
use agiw_orchestrator_mcp::{
    https_curl::Curl,
    json::{PyStr, Value},
    python_str::fsdecode,
    vendor_sync::{asset_url, digest},
    vendor_sync_program,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;

type Answer<'a> = (u16, &'a str, &'a str, &'a str);
const OK: Answer<'_> = (200, "payload", "", "");
const ASSET: &str = "https://release-assets.githubusercontent.com/file?sig=fixture";

impl Oracle {
    // vendor-sync.py: def download(url, limit)
    fn with_curl() -> Self {
        let oracle = Self::new();
        let script = oracle.home.0.join("curl-fixture");
        let source = include_str!("../https_curl_fake.pyfragment");
        fs::write(&script, format!("#!{} -IS\n{source}", python().display())).unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
        oracle
    }

    // vendor-sync.py: def download(url, limit)
    fn download(&mut self, limit: u64, replies: &[Answer<'_>]) {
        let responses = replies
            .iter()
            .map(|&(code, body, location, mode)| {
                Value::Array(vec![
                    Value::integer(code.into()),
                    Value::string(body),
                    Value::string(location),
                    Value::string(mode),
                ])
            })
            .collect();
        let (_, expected) = self.prepare(
            "download",
            "",
            vec![Value::integer(limit.into()), Value::Array(responses)],
        );
        let curl = match replies[0].3 {
            "missing" => Curl::new(self.home.0.join("absent")),
            "relative" => Curl::new("./curl-fixture"),
            _ => Curl::new(self.home.0.join("curl-fixture")),
        };
        let url = asset_url("v1.2.3", "manifest.json");
        let (class, message) = match curl.download(&url, limit) {
            Ok(bytes) => ("ok", digest(&bytes)),
            Err(error) => (error.class, error.message),
        };
        let actual = Value::Array(vec![Value::string(class), Value::string(message)]);
        assert_eq!(actual, expected, "{limit} {replies:?}");
        assert_eq!(self.prepare("verify", "", vec![]).1, Value::Bool(true));
    }
}

#[test]
// vendor-sync.py: def main()
fn online_vendor_sync() {
    let mut oracle = Oracle::with_curl();
    let curl = Curl::new(oracle.home.0.join("curl-fixture"));
    for case in [
        "first",
        "installed",
        "success",
        "manifest-extra",
        "manifest-size",
        "manifest-cap",
        "archive-extra",
        "archive-size",
    ] {
        let (root, expected) = oracle.prepare("online", case, vec![]);
        let mut argv = ["sync", "--tag", "v1.2.3", "--dest"]
            .map(PyStr::from)
            .to_vec();
        argv.push(fsdecode(root.join("sub/bundle").as_os_str()));
        let (code, stdout, stderr) = vendor_sync_program::main(
            &argv,
            Some("80"),
            &|url, limit| curl.download(url, limit),
            &native_rename,
        );
        let actual = Value::Array(vec![
            Value::integer(code.into()),
            Value::string(stdout),
            Value::string(stderr),
        ]);
        assert_eq!(actual, expected, "{case}");
        assert_eq!(oracle.prepare("verify", "", vec![]).1, Value::Bool(true));
        compare_tree(&root, &oracle.home.0.join("python"));
    }
}

#[test]
// vendor-sync.py: def redirect_request(self, req, fp, code, msg, headers, newurl)
fn validate_each_redirect_before_get() {
    let mut oracle = Oracle::with_curl();
    oracle.download(
        16,
        &[
            (301, "ignored", "../other/file name", ""),
            (302, "", "//objects.githubusercontent.com/object", ""),
            (303, "", ASSET, ""),
            (307, "", "https://GITHUB.com:444/path#section", ""),
            (308, "", "https://user@github.com/", ""),
            OK,
        ],
    );
    for location in [
        "HTTPS://github.com",
        "https://github.com:bad/asset",
        "https://github.com:70000/asset",
        "https://user:fixture@github.com/file",
    ] {
        oracle.download(16, &[(302, "", location, ""), OK]);
    }
    for location in [
        "https://example.invalid/path",
        "https://github.com.example.invalid/path",
        "https://github.com@example.invalid/file",
        "//example.invalid/file",
        "http://github.com/",
        "ftp://github.com/",
        "file:///unsafe",
        "https://[invalid/",
        "https://[127.0.0.1]/",
    ] {
        oracle.download(16, &[(302, "", ASSET, ""), (307, "", location, "")]);
    }
    let hop = (302, "", ASSET, "");
    oracle.download(16, &[hop, hop, hop, hop, OK]);
    oracle.download(16, &[hop; 5]);
    let urls: Vec<_> = (0..11).map(|i| format!("https://github.com/{i}")).collect();
    let mut hops: Vec<_> = urls.iter().map(|url| (302, "", url.as_str(), "")).collect();
    oracle.download(16, &hops);
    hops.pop();
    hops.push(OK);
    oracle.download(16, &hops);
}

#[test]
// vendor-sync.py: def download(url, limit)
fn status_read_limits_and_failures() {
    let mut oracle = Oracle::with_curl();
    for limit in [0, 1, 254, 255, 256, 257] {
        oracle.download(limit, &[(200, "", "", "binary")]);
    }
    for status in [201, 204, 206, 299, 300, 302, 304, 403, 404, 429, 503] {
        oracle.download(16, &[(status, "", "", "")]);
    }
    for mode in ["timeout", "network", "missing", "relative", "broken"] {
        oracle.download(16, &[(0, "", "", mode)]);
    }
    oracle.download(16, &[(302, "", ASSET, ""), (404, "", "", "")]);
    for status in [200, 206] {
        oracle.download(16, &[(status, "partial", "", "read_timeout")]);
    }
    oracle.download(16, &[(302, "oversized redirect body", ASSET, "size"), OK]);
}

#[test]
// vendor-sync.py: def download(url, limit)
fn seeded_response_prefixes() {
    let mut oracle = Oracle::with_curl();
    let (mut rng, count) = corpus(16);
    for _ in 0..count {
        let body = soup(&mut rng, 20);
        let limit = rng.below(body.len() + 2);
        let status = *rng.choice(&[200, 201, 206, 404, 500]);
        oracle.download(limit as u64, &[(status, &body, "", "")]);
    }
}

#[test]
// vendor-sync.py: def redirect_request(self, req, fp, code, msg, headers, newurl)
fn redirect_header_bytes_and_uri_fallback() {
    let mut oracle = Oracle::with_curl();
    for (location, mode) in [
        ("https://github.com/café", ""),
        ("https://github.com/demo", "uri"),
        ("../café", "uri"),
        ("//example.invalid/path", "uri"),
    ] {
        let mut replies = vec![(302, "", location, mode)];
        if !location.contains("invalid") {
            replies.push(OK);
        }
        oracle.download(16, &replies);
    }
}
