pub mod suite_oracle;

use agiw_orchestrator_mcp::inflate::{gzip_decompress, zlib_decompress};
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::peer_link::crypto::hex;
use suite_oracle::{corpus, Oracle, XorShift64Star};

const STRATEGIES: [&str; 4] = ["Z_DEFAULT_STRATEGY", "Z_FIXED", "Z_HUFFMAN_ONLY", "Z_RLE"];
const LIMIT: &str = "output limit exceeded";

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn unhex(value: &Value) -> Vec<u8> {
    let text = value.as_str().expect("hex string");
    assert!(text.len().is_multiple_of(2));
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex byte"))
        .collect()
}

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn decode(kind: &str, data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    match kind {
        "zlib" => zlib_decompress(data, limit),
        "gzip" => gzip_decompress(data, limit),
        _ => panic!("unknown format"),
    }
}

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn compare(kind: &str, data: &[u8], expected: &Value, name: &str) {
    let got = decode(kind, data, usize::MAX);
    if expected == &Value::Null {
        assert!(got.is_err(), "{kind} accepted {name}");
    } else {
        let bytes = got.unwrap_or_else(|err| panic!("{kind} rejected {name}: {err}"));
        assert_eq!(
            hex(&bytes),
            expected.as_str().expect("hex result"),
            "{kind} {name}"
        );
    }
}

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn check_raw(oracle: &mut Oracle, kind: &str, data: &[u8]) {
    let expected = oracle.ask(&Value::object(vec![
        ("kind", Value::string(kind)),
        ("data", Value::string(hex(data))),
    ]));
    compare(kind, data, &expected, &hex(data));
}

struct Encoding {
    level: i128,
    wbits: i128,
    strategy: &'static str,
    mem: i128,
    flags: u8,
    pair: bool,
}

impl Encoding {
    // CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
    fn generate(&self, oracle: &mut Oracle, kind: &str, plain: &[u8]) -> Vec<u8> {
        let answer = oracle.ask(&Value::object(vec![
            ("kind", Value::string(kind)),
            ("plain", Value::string(hex(plain))),
            ("level", Value::integer(self.level)),
            ("wbits", Value::integer(self.wbits)),
            ("strategy", Value::string(self.strategy)),
            ("mem", Value::integer(self.mem)),
            ("flags", Value::integer(self.flags.into())),
            ("pair", Value::Bool(self.pair)),
        ]));
        let data = unhex(answer.get("data").expect("compressed"));
        let expected = unhex(answer.get("out").expect("decompressed"));
        assert_eq!(expected, plain);
        let bytes = decode(kind, &data, plain.len()).expect("valid stream");
        assert_eq!(bytes, expected);
        assert!(bytes.capacity() <= plain.len());
        if !plain.is_empty() {
            assert_eq!(decode(kind, &data, plain.len() - 1).unwrap_err(), LIMIT);
        }
        data
    }
}

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn corrupt(oracle: &mut Oracle, kind: &str, data: &[u8], rng: &mut XorShift64Star) {
    let mut flipped = data.to_vec();
    flipped[rng.below(data.len())] ^= 1 << rng.below(8);
    check_raw(oracle, kind, &flipped);
    check_raw(oracle, kind, &data[..rng.below(data.len())]);
    let mut inserted = data.to_vec();
    inserted.insert(rng.below(data.len() + 1), rng.next_u64() as u8);
    check_raw(oracle, kind, &inserted);
    let mut deleted = data.to_vec();
    deleted.remove(rng.below(data.len()));
    check_raw(oracle, kind, &deleted);
}

#[test]
// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn compressed_and_corrupted_streams_match_cpython() {
    let mut oracle = Oracle::new(include_str!("inflate.pyfragment"));
    let (mut rng, cases) = corpus(64);
    let samples = [
        Vec::new(),
        vec![b'Z'; 4097],
        (0..1024).map(|_| rng.next_u64() as u8).collect(),
        b"The quick brown fox jumps over the lazy dog. 0123456789\n".repeat(1300),
    ];
    for kind in ["zlib", "gzip"] {
        for (level, wbits, strategy) in [
            (0, 15, 0),
            (1, 9, 0),
            (6, 15, 0),
            (9, 12, 1),
            (6, 15, 2),
            (6, 10, 3),
        ] {
            let encoding = Encoding {
                level,
                wbits,
                strategy: STRATEGIES[strategy],
                mem: 8,
                flags: 31,
                pair: level == 9,
            };
            for plain in &samples {
                let data = encoding.generate(&mut oracle, kind, plain);
                corrupt(&mut oracle, kind, &data, &mut rng);
            }
        }
        for _ in 0..cases {
            let encoding = Encoding {
                level: *rng.choice(&[0, 1, 6, 9]),
                wbits: 9 + rng.below(7) as i128,
                strategy: rng.choice(&STRATEGIES),
                mem: *rng.choice(&[1, 8, 9]),
                flags: rng.next_u64() as u8,
                pair: rng.below(2) == 0,
            };
            let alphabet = *rng.choice(&[2, 8, 256]);
            let plain: Vec<_> = (0..rng.below(1025))
                .map(|_| rng.below(alphabet) as u8)
                .collect();
            let data = encoding.generate(&mut oracle, kind, &plain);
            corrupt(&mut oracle, kind, &data, &mut rng);
        }
    }
}

#[test]
// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn deflate_boundaries_match_cpython() {
    let mut oracle = Oracle::new(include_str!("inflate.pyfragment"));
    let fixtures = oracle.ask(&Value::object(vec![("fixtures", Value::Bool(true))]));
    let Value::Array(rows) = &fixtures else {
        panic!("expected fixtures");
    };
    assert!(!rows.is_empty());
    for row in rows {
        compare(
            row.get("kind").and_then(Value::as_str).expect("format"),
            &unhex(row.get("data").expect("stream")),
            row.get("out").expect("answer"),
            row.get("name").and_then(Value::as_str).expect("name"),
        );
    }
}

#[test]
// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn zlib_header_trailer_and_unused_bytes() {
    let mut oracle = Oracle::new(include_str!("inflate.pyfragment"));
    let data = Encoding {
        level: 6,
        wbits: 15,
        strategy: STRATEGIES[0],
        mem: 8,
        flags: 0,
        pair: false,
    }
    .generate(&mut oracle, "zlib", b"example");
    for end in 0..data.len() {
        check_raw(&mut oracle, "zlib", &data[..end]);
    }
    for i in [1, data.len() - 1] {
        let mut broken = data.clone();
        broken[i] ^= 1;
        check_raw(&mut oracle, "zlib", &broken);
    }
    let mut trailing = data.repeat(2);
    trailing.extend_from_slice(b"\0\xff");
    check_raw(&mut oracle, "zlib", &trailing);
}

#[test]
// CPython 3.13, Lib/gzip.py: def decompress(data)
fn gzip_header_padding_and_trailers() {
    let mut oracle = Oracle::new(include_str!("inflate.pyfragment"));
    let mut encoding = Encoding {
        level: 6,
        wbits: 15,
        strategy: STRATEGIES[0],
        mem: 8,
        flags: 31,
        pair: false,
    };
    let data = encoding.generate(&mut oracle, "gzip", b"sample");
    for end in 0..data.len() {
        check_raw(&mut oracle, "gzip", &data[..end]);
    }
    for i in [0, 2, data.len() - 8, data.len() - 4] {
        let mut broken = data.clone();
        broken[i] ^= 1;
        check_raw(&mut oracle, "gzip", &broken);
    }
    encoding.flags = 2;
    let mut bad_crc = encoding.generate(&mut oracle, "gzip", b"header");
    bad_crc[10] ^= 1;
    check_raw(&mut oracle, "gzip", &bad_crc);
    bad_crc[3] |= 0xe0;
    check_raw(&mut oracle, "gzip", &bad_crc);
    check_raw(&mut oracle, "gzip", b"\0");
    let mut members = data.clone();
    members.extend_from_slice(&bad_crc);
    members.extend_from_slice(b"\0\0");
    check_raw(&mut oracle, "gzip", &members);
    members.push(0xff);
    check_raw(&mut oracle, "gzip", &members);
}

#[test]
// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn stored_output_limit_and_large_declaration() {
    let stream = b"\x78\x01\x01\x03\x00\xfc\xffabc\x02\x4d\x01\x27";
    assert_eq!(zlib_decompress(stream, 3).unwrap(), b"abc");
    assert_eq!(zlib_decompress(stream, 2).unwrap_err(), LIMIT);
    let declared = b"\x78\x01\x01\xff\xff\x00\x00";
    assert_eq!(zlib_decompress(declared, 1).unwrap_err(), LIMIT);
    assert!(zlib_decompress(declared, usize::MAX).is_err());
}

#[test]
// CPython 3.13, Lib/gzip.py: def decompress(data)
fn gzip_limit_is_cumulative_and_independent_of_isize() {
    let member = b"\x1f\x8b\x08\0\0\0\0\0\0\xff\x01\x03\0\xfc\xffabc\xc2\x41\x24\x35\x03\0\0\0";
    let mut data = member.repeat(2);
    assert_eq!(gzip_decompress(&data, 6).unwrap(), b"abcabc");
    assert_eq!(gzip_decompress(&data, 5).unwrap_err(), LIMIT);
    let end = data.len();
    data[end - 4..].fill(0xff);
    assert_eq!(gzip_decompress(&data, 5).unwrap_err(), LIMIT);
    assert!(gzip_decompress(&data, usize::MAX).is_err());
}
