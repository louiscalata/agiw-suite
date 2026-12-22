mod fuzz_support;
mod l15;

use agiw_orchestrator_mcp::{
    json::{self, Value},
    posix_path::try_expanduser_with,
    python_str::fsencode,
};
use fuzz_support::{soup, XorShift64Star};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;

// CPython 3.13, Lib/os.py: def fsencode(filename)
fn bytes(raw: &[u8]) -> Value {
    Value::Array(raw.iter().map(|&b| Value::integer(b.into())).collect())
}

#[test]
// CPython 3.13, Lib/posixpath.py: def expanduser(path)
fn passwd_home_matches_python() {
    let mut cases = vec![
        ("~/x".to_owned(), b"/home/\xff//".to_vec()),
        ("~worker".to_owned(), b"/home/\xf0\x9f".to_vec()),
        ("~worker//x".to_owned(), b"/home/\xe2\x98\x83\x80".to_vec()),
        ("~".to_owned(), b"/".to_vec()),
    ];
    let (seed, count) = l15::fuzz();
    let mut rng = XorShift64Star::new(seed);
    for _ in 0..count {
        let path = format!("{}/{}", rng.choice(&["~", "~worker"]), soup(&mut rng, 4));
        let mut raw = b"/home/".to_vec();
        raw.extend((0..rng.below(16)).map(|_| 1 + rng.below(255) as u8));
        cases.push((path, raw));
    }
    let inputs = cases
        .iter()
        .map(|(path, raw)| Value::Array(vec![Value::string(path), bytes(raw)]))
        .collect();
    let answers = l15::oracle(
        include_str!("posix_path.pyfragment"),
        &json::dumps(&Value::Array(inputs), json::DUMPS_COMPACT),
    );
    assert_eq!(cases.len(), answers.lines().count());
    for ((path, raw), answer) in cases.into_iter().zip(answers.lines()) {
        let result = try_expanduser_with(&path, None, |name| {
            assert_eq!(name, path.starts_with("~worker").then_some("worker"));
            Some(OsString::from_vec(raw))
        });
        let row = match result {
            Ok(text) => {
                let encoded = fsencode(&text).unwrap();
                vec![
                    Value::string(text),
                    bytes(encoded.as_encoded_bytes()),
                    Value::Null,
                    Value::Null,
                ]
            }
            Err(message) => vec![
                Value::Null,
                Value::Null,
                Value::string("VALUEERROR"),
                Value::string(message),
            ],
        };
        assert_eq!(
            json::Parsed::Value(Value::Array(row)),
            json::loads(answer, json::LOADS),
            "{path:?}"
        );
    }
}

#[test]
// CPython 3.13, Lib/posixpath.py: def abspath(path)
fn absolute_anchors() {
    let paths = ["/a/../b", "//a/../b", "//a/..", "///a/b"];
    let inputs = paths.map(|p| Value::Array(vec![Value::string(p), Value::Null]));
    let answers = l15::oracle(
        include_str!("posix_path.pyfragment"),
        &json::dumps(&Value::Array(inputs.into()), json::DUMPS_COMPACT),
    );
    for (path, answer) in paths.iter().zip(answers.lines()) {
        let actual =
            agiw_orchestrator_mcp::posix_path::absolute_path(std::path::Path::new(path)).unwrap();
        assert_eq!(
            Value::string(actual.to_str().unwrap()),
            json::loads_with_message(answer).unwrap()
        );
    }
}
