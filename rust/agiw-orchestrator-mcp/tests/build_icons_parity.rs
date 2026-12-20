pub mod suite_oracle;

use agiw_orchestrator_mcp::build_icons::{ico, letters, rgba, square, svg, Glyph, Number};
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::peer_link::crypto::hex;
use suite_oracle::{corpus, Oracle};

const ORACLE: &str = include_str!("build_icons.pyfragment");

// brand/build-icons.py: def svg(size, body, title)
fn number(n: Number) -> Value {
    match n {
        Number::Int(i) => Value::integer(i.into()),
        Number::Float(f) => Value::Float(f),
    }
}

// brand/build-icons.py: def square(g, size, ratio, tile=INK, letter=PAPER, frame=None)
fn check_drawings(
    oracle: &mut Oracle,
    glyph: &Glyph,
    size: (Number, Number),
    placement: [f64; 3],
    ratio: f64,
    inverted: bool,
) {
    let frames = [
        None,
        Some("solid"),
        Some("dashed"),
        Some("edge"),
        Some("other"),
    ];
    let (tile, letter) = if inverted {
        ("#ffffff", "#000000")
    } else {
        ("#000000", "#ffffff")
    };
    let title = "AG & IW <é>";
    let case = Value::object(vec![
        (
            "glyph",
            Value::object(vec![
                ("width", Value::Float(glyph.width)),
                ("height", Value::Float(glyph.height)),
                ("d", Value::string(&glyph.d)),
            ]),
        ),
        ("size", Value::Array(vec![number(size.0), number(size.1)])),
        (
            "placement",
            Value::Array(placement.map(Value::Float).to_vec()),
        ),
        ("ratio", Value::Float(ratio)),
        ("tile", Value::string(tile)),
        ("letter", Value::string(letter)),
        ("title", Value::string(title)),
        (
            "frames",
            Value::Array(
                frames
                    .map(|f| f.map_or(Value::Null, Value::string))
                    .to_vec(),
            ),
        ),
    ]);
    let [cx, cy, width] = placement;
    let path = letters(glyph, cx, cy, width, letter);
    let mut actual = vec![Value::string(&path), Value::string(svg(size, &path, title))];
    for frame in frames {
        actual.push(Value::string(square(
            glyph, size.0, ratio, tile, letter, frame,
        )));
    }
    assert_eq!(Value::Array(actual), oracle.ask(&case), "{case:?}");
}

#[test]
// brand/build-icons.py: def square(g, size, ratio, tile=INK, letter=PAPER, frame=None)
fn paths_view_boxes_and_frames_match_python() {
    use Number::{Float, Int};
    let mut oracle = Oracle::new(ORACLE);
    let mut glyph = Glyph {
        width: 128.0,
        height: 81.0,
        d: "M0 0L1 2Z".into(),
    };
    for size in [
        (Int(16), Int(32)),
        (Float(16.0), Int(32)),
        (Int(1024), Float(400.5)),
        (Float(0.000001), Float(1e18)),
        (Float(-0.0), Int(0)),
        (Int(i64::MAX), Int(i64::MIN)),
        (Float(31.125), Float(19.125)),
    ] {
        check_drawings(&mut oracle, &glyph, size, [0.5625, -0.0, 1.0], 0.66, false);
    }
    let (mut rng, cases) = corpus(64);
    for i in 0..cases {
        glyph.width = (1 + rng.below(40000)) as f64 / 17.0;
        glyph.height = rng.below(40000) as f64 / 23.0;
        let side = 1 + rng.below(2048);
        let size = if i % 2 == 0 {
            Int(side as i64)
        } else {
            Float(side as f64 / 7.0)
        };
        let placement = std::array::from_fn(|_| rng.below(80000) as f64 / 37.0 - 100.0);
        let ratio = rng.below(10001) as f64 / 10000.0;
        check_drawings(
            &mut oracle,
            &glyph,
            (size, Float(glyph.height)),
            placement,
            ratio,
            i % 3 == 0,
        );
    }
}

// brand/build-icons.py: def rgba(png)
fn bytes(value: &Value) -> Vec<u8> {
    let (pairs, tail) = value.as_str().unwrap().as_bytes().as_chunks::<2>();
    assert!(tail.is_empty());
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

// brand/build-icons.py: def ico(pngs, out)
fn bitmaps(oracle: &mut Oracle, seed: u64, images: &[[usize; 4]]) -> Value {
    let specs = images
        .iter()
        .map(|image| Value::Array(image.map(|n| Value::integer(n as i128)).to_vec()))
        .collect();
    oracle.ask(&Value::object(vec![
        ("seed", Value::integer(seed.into())),
        ("images", Value::Array(specs)),
    ]))
}

// brand/build-icons.py: def ico(pngs, out)
fn check_bitmaps(oracle: &mut Oracle, seed: u64, specs: &[[usize; 4]]) {
    let answer = bitmaps(oracle, seed, specs);
    let Value::Array(images) = answer.get("images").unwrap() else {
        panic!("missing images")
    };
    assert_eq!(images.len(), specs.len());
    let mut decoded = Vec::new();
    for image in images {
        let png = bytes(image.get("png").unwrap());
        let raw = bytes(image.get("raw").unwrap());
        let idat = bytes(image.get("idat").unwrap());
        let (width, height, rows) = rgba(&png, "image.png", &|compressed| {
            assert_eq!(compressed, idat);
            Ok(raw.clone())
        })
        .unwrap();
        let actual = Value::Array(vec![
            Value::integer(width.into()),
            Value::integer(height.into()),
            Value::Array(rows.iter().map(|row| Value::string(hex(row))).collect()),
        ]);
        assert_eq!(&actual, image.get("result").unwrap(), "{seed} {specs:?}");
        decoded.push((width, height, rows));
    }
    assert_eq!(
        ico(&decoded).unwrap(),
        bytes(answer.get("ico").unwrap()),
        "{seed} {specs:?}"
    );
}

#[test]
// brand/build-icons.py: def ico(pngs, out)
fn filters_alpha_masks_and_directory_match_python() {
    let mut oracle = Oracle::new(ORACLE);
    check_bitmaps(&mut oracle, 0, &[]);
    check_bitmaps(&mut oracle, 1, &[[16, 16, 2, 0], [32, 32, 6, 0]]);
    check_bitmaps(
        &mut oracle,
        2,
        &[[1, 5, 6, 4], [33, 6, 2, 3], [256, 1, 6, 1], [2, 256, 2, 2]],
    );
    let (mut rng, cases) = corpus(32);
    for _ in 0..cases {
        let specs =
            [2, 6].map(|colour| [1 + rng.below(65), 5 + rng.below(8), colour, rng.below(5)]);
        check_bitmaps(&mut oracle, rng.next_u64(), &specs);
    }
}

#[test]
// brand/build-icons.py: def rgba(png)
fn unsupported_formats_match_system_exit() {
    let mut oracle = Oracle::new(ORACLE);
    let answer = oracle.ask(&Value::string("refused"));
    let Value::Array(cases) = &answer else {
        panic!("missing refusals")
    };
    assert_eq!(cases.len(), 3);
    let path = oracle.home.join("refused.png");
    for case in cases {
        let data = bytes(case.get("png").unwrap());
        let error = rgba(&data, path.to_str().unwrap(), &|_| {
            panic!("unexpected inflate")
        })
        .unwrap_err();
        assert_eq!(Value::string(error), *case.get("error").unwrap());
    }
}

#[test]
// brand/build-icons.py: def rgba(png)
fn malformed_chunks_and_scanlines_are_errors() {
    let mut oracle = Oracle::new(ORACLE);
    let answer = oracle.ask(&Value::object(vec![("oversized", Value::Bool(true))]));
    let Value::Array(bad) = &answer else {
        panic!("missing invalid dimensions")
    };
    let unexpected = |_: &[u8]| -> Result<Vec<u8>, String> { panic!("unexpected inflate") };
    for data in bad {
        assert!(rgba(&bytes(data), "bad.png", &unexpected).is_err());
    }
    let answer = bitmaps(&mut oracle, 3, &[[2, 5, 6, 0]]);
    let Value::Array(images) = answer.get("images").unwrap() else {
        panic!("missing images")
    };
    let png = bytes(images[0].get("png").unwrap());
    let raw = bytes(images[0].get("raw").unwrap());
    for end in 0..png.len() {
        assert!(rgba(&png[..end], "short.png", &unexpected).is_err());
    }
    let mut corrupt = png.clone();
    corrupt[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(rgba(&corrupt, "length.png", &unexpected).is_err());
    let mut corrupt = png.clone();
    corrupt[32] ^= 1;
    assert!(rgba(&corrupt, "crc.png", &unexpected).is_err());
    assert_eq!(
        rgba(&png, "bad.png", &|_| Err("inflate failed".into())).unwrap_err(),
        "inflate failed"
    );
    for end in 0..raw.len() {
        assert!(rgba(&png, "short.png", &|_| Ok(raw[..end].to_vec())).is_err());
    }
    let mut invalid = raw.clone();
    invalid.push(0);
    assert!(rgba(&png, "long.png", &|_| Ok(invalid.clone())).is_err());
    let mut invalid = raw;
    invalid[0] = 5;
    assert!(rgba(&png, "filter.png", &|_| Ok(invalid.clone())).is_err());
}

#[test]
// brand/build-icons.py: def ico(pngs, out)
fn invalid_ico_inputs_are_errors() {
    for image in [
        (u32::MAX, u32::MAX, vec![]),
        (0, 1, vec![vec![]]),
        (1, 2, vec![vec![0; 4]]),
        (1, 1, vec![vec![0; 3]]),
        (1, 1, vec![vec![0; 5]]),
    ] {
        assert!(ico(&[image]).is_err());
    }
}
