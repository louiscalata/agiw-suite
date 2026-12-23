pub mod suite_oracle;

use agiw_orchestrator_mcp::{json::Value, peer_feed::app_version};
use suite_oracle::{corpus, Oracle};

// peer_feed.py: def app_version(here=None)
fn compare(oracle: &mut Oracle, prefix: &str, extra: &str, codec: &str) {
    let case = Value::Array([prefix, extra, codec].map(Value::string).to_vec());
    let expected = oracle.ask(&case);
    let actual = app_version(&oracle.home.join("app")).map_or(Value::Null, Value::string);
    assert_eq!(actual, expected, "{case:?}");
}

#[test]
// peer_feed.py: def app_version(here=None)
fn declarations() {
    let mut oracle = Oracle::new(include_str!("peer_feed_xml.pyfragment"));
    for (encoding, codec, extra) in [
        ("UTF-16", "ascii", ""),
        ("ISO-8859-1", "ascii", ""),
        ("ISO-8859-1", "latin1", "<!--é-->"),
        ("US-ASCII", "utf-8", "<!--é-->"),
        ("UTF-16", "utf-16", ""),
        ("UTF-8", "utf-16", ""),
        ("UTF-8", "utf-8-sig", "<!--é-->"),
        ("UTF-16", "utf-8-sig", ""),
        ("unknown", "ascii", ""),
    ] {
        let prefix = format!(r#"<?xml version="1.0" encoding="{encoding}"?>"#);
        compare(&mut oracle, &prefix, extra, codec);
    }
}

#[test]
// peer_feed.py: def app_version(here=None)
fn doctypes() {
    let mut oracle = Oracle::new(include_str!("peer_feed_xml.pyfragment"));
    for decl in [
        "<!DOCTYPEplist>",
        "<!DOCTYPE plist []>",
        "<!DOCTYPE plist><!DOCTYPE plist>",
        "<!DOCTYPE plist><!DOCTYPEplist>",
        "<!DOCTYPE plist [ ] >",
        "<!DOCTYPE plist [>",
        "<!DOCTYPE plist SYSTEM 's' []>",
        "<!DOCTYPE plist SYSTEM's'>",
        "<!DOCTYPE plist PUBLIC 'p''s'>",
    ] {
        compare(
            &mut oracle,
            &format!("<?xml version='1.0'?>{decl}"),
            "",
            "ascii",
        );
    }
}

#[test]
// peer_feed.py: def app_version(here=None)
fn integers() {
    let mut oracle = Oracle::new(include_str!("peer_feed_xml.pyfragment"));
    let mut check = |number: &str| {
        let extra = format!("<key>d</key><integer>{number}</integer>");
        compare(&mut oracle, "", &extra, "utf-8");
    };
    for number in ["0x１", "0X_١Ｆ", "0x١_f", "0x１\u{a0}", "0x_１_", "１"] {
        check(number);
    }
    let (mut rng, count) = corpus(32);
    for _ in 0..count {
        let mut number = String::from(*rng.choice(&["0x", "0X", ""]));
        for _ in 0..rng.below(8) {
            number.push_str(rng.choice(&["f", "Ｆ", "٢", "４", "9", "_", " ", "\u{a0}"]));
        }
        check(&number);
    }
}
