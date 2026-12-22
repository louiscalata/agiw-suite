mod eci_support;
mod fuzz_support;

use agiw_orchestrator_mcp::eci_fast_check::{values::*, *};
use agiw_orchestrator_mcp::fraction::Fraction;
use agiw_orchestrator_mcp::json::{self, Value};
use eci_support::oracle;
use fuzz_support::{soup, sweep_seed, XorShift64Star};

#[path = "eci_support/assessment.rs"]
mod assessment;
#[path = "eci_support/runner.rs"]
mod runner;

// eci_fast_check.py: def canonical(value)
fn parity_with(script: &str, inputs: &[Value], rust: impl Fn(&[Value]) -> EciResult<Value>) {
    let script = format!(
        r#"
{script}
def check(args):
    try:
        result = invoke(*args)
    except (e.ValidationError, OverflowError) as error:
        return [type(error).__name__.upper(), str(error)]
    def encode(value):
        if isinstance(value, e.Fraction):
            return [str(value.numerator), str(value.denominator)]
        raise TypeError(type(value).__name__)
    return ["ok", json.loads(json.dumps(result, default=encode))]
"#
    );
    let expected = oracle(&script, inputs);
    for (idx, (args, want)) in inputs.iter().zip(expected).enumerate() {
        let actual = match rust(array(args)) {
            Ok(value) => Value::Array(vec![s("ok"), value]),
            Err(err) => Value::Array(vec![s(err.code()), s(err.to_string())]),
        };
        assert_eq!(
            json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
            json::dumps(&want, json::DUMPS_COMPACT_SORTED),
            "case {idx}: {args:?} in {script}"
        );
    }
}

// eci_fast_check.py: def canonical(value)
fn parity(name: &str, inputs: &[Value], rust: impl Fn(&[Value]) -> EciResult<Value>) {
    parity_with(&format!("invoke = e.{name}"), inputs, rust);
}

#[path = "eci_support/records.rs"]
mod records;

const CASES: usize = 640;
const FLOAT_BOUNDARIES: &[f64] = &[1e16, 1e-5, 5e-324, f64::MAX, -0.0];

// eci_fast_check.py: def json_value(value)
fn random_json(rng: &mut XorShift64Star, depth: usize) -> Value {
    match rng.below(if depth == 0 { 6 } else { 9 }) {
        0 => Value::Null,
        1 => Value::Bool(rng.below(2) == 0),
        2 => Value::integer(i128::from(rng.next_u64() as i64)),
        3 => Value::string(soup(rng, 9)),
        4 => {
            let x = f64::from_bits(rng.next_u64());
            if !x.is_finite() || rng.below(5) == 0 {
                Value::Float(*rng.choice(FLOAT_BOUNDARIES))
            } else {
                Value::Float(x)
            }
        }
        5 => Value::Integer(format!("1{}", "0".repeat(rng.below(380)))),
        6 => Value::Array(
            (0..rng.below(6))
                .map(|_| random_json(rng, depth - 1))
                .collect(),
        ),
        _ => {
            let mut value = Value::Object(Vec::new());
            for _ in 0..rng.below(6) {
                value.set(soup(rng, 4), random_json(rng, depth - 1));
            }
            value
        }
    }
}

#[test]
// eci_fast_check.py: def canonical(value)
fn hashing_and_json_validation() {
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_hashing_and_json(XorShift64Star::new(0x600b_588c_0db4_14f1 ^ sweep));
    }
}

// eci_fast_check.py: def canonical(value)
fn check_hashing_and_json(mut rng: XorShift64Star) {
    let mut cases: Vec<_> = (0..CASES)
        .map(|_| Value::Array(vec![random_json(&mut rng, 4)]))
        .collect();
    cases[0] = Value::Array(vec![Value::Array(vec![
        s("Infinity"),
        Value::Integer("1".repeat(400)),
    ])]);
    cases.extend(
        FLOAT_BOUNDARIES
            .iter()
            .map(|&x| Value::Array(vec![Value::Float(x)])),
    );
    parity("canonical", &cases, |args| {
        Ok(Value::string(canonical(&args[0])))
    });
    parity("digest", &cases, |args| Ok(Value::string(digest(&args[0]))));
    for i in (1..CASES).step_by(29) {
        cases[i] = Value::Array(vec![Value::object(vec![(
            "a",
            Value::Array(vec![Value::Float(f64::NAN)]),
        )])]);
    }
    parity("json_value", &cases, |args| {
        json_value(&args[0]).map(|()| Value::Null)
    });
}

#[test]
// eci_fast_check.py: def fields(value, names)
fn fields_and_scalars() {
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_fields_and_scalars(XorShift64Star::new(0xf92a_582d_ebc7_6619 ^ sweep));
    }
}

// eci_fast_check.py: def fields(value, names)
fn check_fields_and_scalars(mut rng: XorShift64Star) {
    let mut fields_cases = Vec::new();
    let mut strings = Vec::new();
    let mut numbers = Vec::new();
    let mut hashes = Vec::new();
    let mut decimals = Vec::new();
    let mut alphas = Vec::new();
    for i in 0..CASES {
        let v = random_json(&mut rng, 2);
        let nullable = Value::Bool(rng.below(2) == 0);
        let key = format!("k{}", rng.next_u64());
        let names = format!(
            "id{}{}\t{}",
            rng.choice(&[" ", "\x1c", "\u{85}", "\u{2002}"]),
            key,
            key
        );
        let mut obj = Value::object(vec![(&key, v.clone()), ("id", num(i))]);
        match i % 6 {
            0 => obj.set("extra", Value::Null),
            1 => obj = without(&obj, "id"),
            2 => obj = v.clone(),
            _ => {}
        }
        fields_cases.push(Value::Array(vec![obj, s(&names)]));
        let value = match i % 5 {
            0 => s(soup(&mut rng, 6)),
            1 => s("\u{85}\x1c\u{2003}"),
            2 => Value::Null,
            3 => s(&key),
            _ => v.clone(),
        };
        strings.push(Value::Array(vec![value, nullable.clone()]));
        let mut hash = digest(&v);
        match rng.below(5) {
            0 => hash.make_ascii_uppercase(),
            1 => hash.truncate(rng.below(64)),
            2 => hash.push(' '),
            _ => {}
        }
        hashes.push(Value::Array(vec![
            if i.is_multiple_of(5) {
                v.clone()
            } else {
                s(&hash)
            },
            nullable.clone(),
        ]));
        let low = match i % 8 {
            0 => Value::Float(-f64::MAX),
            1 => Value::Float(0.5),
            2 => Value::integer((1 << 90) + 1),
            3 => Value::Bool(true),
            _ => Value::integer(rng.below(7) as i128 - 3),
        };
        let mut high = if rng.below(4) == 0 {
            Value::Null
        } else {
            num(rng.below(100))
        };
        let value = match i % 10 {
            0 => Value::Float(rng.below(1000) as f64 / 10.0),
            1 => Value::Float(f64::INFINITY),
            2 => Value::integer(rng.below(100) as i128 - 3),
            3 => low.clone(),
            4 => {
                high = Value::integer(1 << 90);
                Value::integer((1 << 90) + 1)
            }
            5 => Value::Integer("9".repeat(310)),
            6 => {
                high = Value::Bool(true);
                num(1)
            }
            7 => {
                high = Value::Float(f64::NAN);
                num(0)
            }
            8 => {
                high = Value::Float((1_i128 << 90) as f64);
                Value::integer((1_i128 << 90) + 1)
            }
            _ => v.clone(),
        };
        numbers.push(Value::Array(vec![
            value,
            low,
            high,
            nullable,
            Value::Bool(rng.below(2) == 0),
        ]));
        let threshold = match i % 8 {
            0 => s(rng.choice(&[
                "", "1.", "+0.2", "０.１", "3e-5", "-1", "0..01", "0.4\n", "0.000_5", "01", "0.0 ",
            ])),
            1 => s(rng.choice(&["1.0", "0", "1", "0.000", "0.05"])),
            2 => s(rng.next_u64().to_string()),
            3 => v,
            _ => s(format!("0.{}", rng.next_u64())),
        };
        alphas.push(Value::Array(vec![threshold.clone()]));
        decimals.push(Value::Array(vec![
            threshold,
            s(rng.choice(&["0", "0.15", "0.3"])),
            rng.choice(&[Value::Null, s("1"), s("0.5")]).clone(),
            Value::Bool(i.is_multiple_of(3)),
        ]));
    }
    parity("fields", &fields_cases, |args| {
        fields(&args[0], text(&args[1])).map(|()| Value::Null)
    });
    parity("string", &strings, |args| {
        string(&args[0], args[1].truthy()).map(|()| Value::Null)
    });
    parity("sha", &hashes, |args| {
        sha(&args[0], args[1].truthy()).map(|()| Value::Null)
    });
    parity("numeric", &numbers, |args| {
        numeric(
            &args[0],
            &args[1],
            (args[2] != Value::Null).then_some(&args[2]),
            args[3].truthy(),
            args[4].truthy(),
        )
        .map(|()| Value::Null)
    });
    let ratio = |f: Fraction| {
        Value::Array(vec![
            Value::string(f.numerator().lexeme()),
            Value::string(f.denominator().lexeme()),
        ])
    };
    parity("significance", &alphas, |args| {
        significance(&args[0]).map(ratio)
    });
    parity_with(
        "def invoke(v,lo,hi,p): return e.decimal(v,lo,hi,positive=p)",
        &decimals,
        |args| {
            decimal(
                &args[0],
                text(&args[1]),
                (args[2] != Value::Null).then(|| text(&args[2])),
                args[3].truthy(),
            )
            .map(ratio)
        },
    );
}

#[test]
// eci_fast_check.py: def timestamp(value)
fn timestamp_validation() {
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_timestamps(XorShift64Star::new(0xfab3_9284_6acc_3b77 ^ sweep));
    }
}

// eci_fast_check.py: def timestamp(value)
fn check_timestamps(mut rng: XorShift64Star) {
    let cases = (0..CASES)
        .map(|i| {
            let stamp = if i.is_multiple_of(7) {
                random_json(&mut rng, 1)
            } else {
                let date = format!(
                    "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
                    1 + rng.below(9999),
                    1 + rng.below(13),
                    1 + rng.below(32),
                    rng.below(25),
                    rng.below(61),
                    rng.below(61)
                );
                let fraction =
                    rng.choice(&["", ".", ".1234567", ".1", ".１２３", ".012345０", ".12x"]);
                let zone = rng.choice(&[
                    "Z", "+00:00", "-12:34", "-23:59", "+00:99", "+23:60", "z", "",
                ]);
                let mut stamp = format!("{date}{fraction}{zone}");
                if i.is_multiple_of(6) {
                    stamp = stamp.replacen('0', "٠", 1);
                }
                s(&stamp)
            };
            Value::Array(vec![stamp])
        })
        .collect::<Vec<_>>();
    parity_with(
        r#"
def invoke(v):
    delta = e.timestamp(v) - e.datetime(1970,1,1,tzinfo=e.timezone.utc)
    return (delta.days*86400+delta.seconds)*1000000+delta.microseconds
"#,
        &cases,
        |args| timestamp(&args[0]).map(|t| Value::integer(i128::from(t))),
    );
}

struct InputPath(std::path::PathBuf);

impl Drop for InputPath {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
fn temporary_folder(name: &str) -> InputPath {
    let path = std::env::temp_dir().join(format!("eci-{name}-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    InputPath(path)
}

#[test]
// eci_fast_check.py: def load(path)
fn unique_keys_and_loading() {
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_unique_keys_and_loading(XorShift64Star::new(0x9c98_b08b_d817_d861 ^ sweep));
    }
}

// eci_fast_check.py: def load(path)
fn check_unique_keys_and_loading(mut rng: XorShift64Star) {
    let mut unique = Vec::new();
    let mut files = Vec::new();
    for i in 0..CASES {
        let key = s(soup(&mut rng, 6));
        let other = if i.is_multiple_of(3) {
            key.clone()
        } else {
            s(soup(&mut rng, 6))
        };
        let a = random_json(&mut rng, 2);
        let b = random_json(&mut rng, 3);
        let raw = if i.is_multiple_of(17) {
            r#"[{"a":1,"a":2},"#.to_string()
        } else if i.is_multiple_of(13) {
            r#"{"a":[NaN]}"#.to_owned()
        } else {
            format!(
                " [{{ {}: {}, {}: {} }}]\r\n",
                canonical(&key),
                canonical(&a),
                canonical(&other),
                canonical(&b)
            )
        };
        files.push(Value::Array(vec![Value::string(raw)]));
        unique.push(Value::Array(vec![Value::Array(vec![
            Value::Array(vec![key, a]),
            Value::Array(vec![other, b]),
        ])]));
    }
    parity("unique_object", &unique, |args| {
        let entries = array(&args[0])
            .iter()
            .map(|pair| (text(&array(pair)[0]).to_owned(), array(pair)[1].clone()))
            .collect::<Vec<_>>();
        unique_object(&entries)
    });
    let dir = temporary_folder("load");
    let path = dir.0.join("data.json");
    parity_with(
        r#"
import tempfile, pathlib
def invoke(data):
    with tempfile.TemporaryDirectory() as folder:
        path = pathlib.Path(folder) / "data.json"
        path.write_text(data,encoding="utf-8")
        return e.load(path)
"#,
        &files,
        |args| {
            std::fs::write(&path, text(&args[0])).unwrap();
            load(&path)
        },
    );
}

// eci_fast_check.py: def population(rows)
fn dataset_rows(rng: &mut XorShift64Star) -> Vec<Value> {
    let mut rows = Vec::new();
    for index in 0..1 + rng.below(10) {
        let mut row = Value::object(vec![
            ("id", s(format!("{index} {}", soup(rng, 5)))),
            ("question", s(format!("{index} Straße ᴁ Σ"))),
            ("data", Value::Float(rng.below(1000) as f64 / 3.0)),
        ]);
        if rng.below(3) != 0 {
            row.set(
                rng.choice(&["task", "subject"]),
                rng.choice(&[Value::Null, s("猫"), s("x"), s("İ"), s("\n β")])
                    .clone(),
            );
        }
        if rng.below(3) == 0 {
            row.set(
                "choices",
                Value::Array((0..2 + rng.below(5)).map(num).collect()),
            );
        }
        rows.push(row);
    }
    rows
}

#[test]
// eci_fast_check.py: def demonstrations_for(benchmark, source)
fn populations_and_demonstrations() {
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_populations_and_demonstrations(XorShift64Star::new(0xe13f_f71a_7591_e3f4 ^ sweep));
    }
}

// eci_fast_check.py: def demonstrations_for(benchmark, source)
fn check_populations_and_demonstrations(mut rng: XorShift64Star) {
    let mut samples = Vec::new();
    let mut demos = Vec::new();
    for i in 0..CASES {
        let mut rows = dataset_rows(&mut rng);
        let mut source = Value::object(vec![("items", Value::Array(rows.clone()))]);
        let mut demo = Value::object(vec![
            ("question", s(format!("train {}", soup(&mut rng, 7)))),
            ("answer", s("A")),
        ]);
        match i % 13 {
            0 => demo.set("id", at(&rows[0], "id").clone()),
            1 => demo.set("question", s("  0\t STRASSE\u{85}ᴁ σ")),
            2 => demo.set("rationale", Value::Null),
            3 => demo.set("other", s("x")),
            4 => demo = without(&demo, "answer"),
            5 => demo.set("question", s("   ")),
            6 => demo = random_json(&mut rng, 1),
            7 => demo.set("id", s("train-id")),
            _ => {}
        }
        let mut entries = vec![demo.clone()];
        if i.is_multiple_of(5) {
            entries.push(demo);
        }
        if i % 11 != 0 {
            source.set(
                "demonstrations",
                if i.is_multiple_of(19) {
                    num(i)
                } else {
                    Value::Array(entries)
                },
            );
        }
        if i.is_multiple_of(23) {
            source.set("items", Value::Object(vec![]));
        }
        let benchmark = if i.is_multiple_of(7) { "arc" } else { "gsm8k" };
        demos.push(Value::Array(vec![s(benchmark), source]));
        match i % 11 {
            0 => rows.push(rows[0].clone()),
            1 => rows.clear(),
            2 => rows[0].set("id", s("\u{a0}")),
            3 => rows[0].set("bad", Value::Float(f64::INFINITY)),
            4 => rows[0] = random_json(&mut rng, 1),
            5 => rows[0] = without(&rows[0], "id"),
            _ => {}
        }
        samples.push(Value::Array(vec![if i.is_multiple_of(9) {
            Value::Null
        } else {
            Value::Array(rows)
        }]));
    }
    samples.push(
        json::loads_with_message(r#"[[{"id":"\ud800"},{"id":"\ud7ff\udbfe\udc00"}]]"#).unwrap(),
    );
    demos.push(json::loads_with_message(r#"["gsm8k",{"items":[{"id":"\ud800","question":"\udfff  Straße"}],"demonstrations":[{"question":"\udfff STRASSE","answer":"A"}]}]"#).unwrap());
    parity("population", &samples, |args| population(&args[0]));
    parity("demonstrations_for", &demos, |args| {
        demonstrations_for(&args[0], &args[1])
    });
}

// eci_fast_check.py: def make_plan(datasets, count=200, version=PLAN_VERSION, wall_budget_s=None)
fn plan_arguments(rng: &mut XorShift64Star, i: usize) -> Value {
    let mut datasets = Value::Object(Vec::new());
    for name in ["winogrande", "gsm8k", "arc", "短答", "ß\n"]
        .into_iter()
        .cycle()
        .skip(i % 5)
        .take(1 + rng.below(3))
    {
        let mut source = Value::object(vec![("items", Value::Array(dataset_rows(rng)))]);
        if i.is_multiple_of(3) {
            source.set(
                "stratum_key",
                rng.choice(&[s("task"), Value::Null, s("subject"), s("missing")])
                    .clone(),
            );
        }
        if i.is_multiple_of(5) {
            source.set("revision", s(format!("r{}", rng.next_u64())));
        }
        if i.is_multiple_of(6) && matches!(name, "短答" | "ß\n") {
            source.set("chance", s("0.01"));
        }
        if name == "gsm8k" && i % 3 == 1 {
            source.set(
                "demonstrations",
                Value::Array(vec![Value::object(vec![
                    ("question", s("two?")),
                    ("answer", s("2")),
                ])]),
            );
        }
        datasets.set(name, source);
    }
    let n = if i.is_multiple_of(29) {
        Value::Integer("1".repeat(200))
    } else {
        num(1 + rng.below(10))
    };
    let version = s(format!("v{}{}", i, soup(rng, 3)));
    let budget = if i.is_multiple_of(2) {
        Value::Null
    } else {
        s("1.2")
    };
    Value::Array(vec![datasets, n, version, budget])
}

#[test]
// eci_fast_check.py: def make_plan(datasets, count=200, version=PLAN_VERSION, wall_budget_s=None)
fn plans_and_priorities() {
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_plans_and_priorities(XorShift64Star::new(0xb403_2be6_7c9b_554e ^ sweep));
    }
}

// eci_fast_check.py: def make_plan(datasets, count=200, version=PLAN_VERSION, wall_budget_s=None)
fn check_plans_and_priorities(mut rng: XorShift64Star) {
    let mut inputs = Vec::new();
    for i in 0..CASES {
        let mut args = array(&plan_arguments(&mut rng, i)).to_vec();
        let (name, mut descriptor) = pairs(&args[0])[0].clone();
        match i % 28 {
            0 => args[1] = Value::Bool(true),
            1 => args[2] = s(" "),
            2 => args[3] = s("0"),
            3 => args[0] = Value::Object(Vec::new()),
            4 => args[0].set("", descriptor.clone()),
            5 => descriptor.set("extra", Value::Null),
            6 => descriptor.set("chance", s("0.25")),
            7 => descriptor.set("answer_options", Value::Null),
            8 => descriptor.set("answer_options", num(1)),
            9 => descriptor.set("chance", s("1.00")),
            10 => descriptor.set("chance", random_json(&mut rng, 1)),
            11 => descriptor.set("revision", num(i)),
            12 => descriptor.set("stratum_key", s("data")),
            13 => descriptor.set("demonstrations", Value::Array(Vec::new())),
            14 => descriptor.set("items", Value::Array(Vec::new())),
            _ => {}
        }
        if i % 28 != 3 {
            args[0].set(&name, descriptor);
        }
        inputs.push(Value::Array(args));
    }
    parity("make_plan", &inputs, |args| {
        make_plan(&args[0], &args[1], &args[2], &args[3])
    });
}

#[test]
// eci_fast_check.py: def validate_plan(plan)
fn rehashed_plans() {
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_rehashed_plans(XorShift64Star::new(0x51bd_cdf5_7b9b_0cfb ^ sweep));
    }
}

// eci_fast_check.py: def validate_plan(plan)
fn check_rehashed_plans(mut rng: XorShift64Star) {
    let seeds = (0..CASES)
        .map(|i| Value::Array(vec![num(i), plan_arguments(&mut rng, i)]))
        .collect::<Vec<_>>();
    let cases = oracle(
        r#"
def check(args):
    i, arguments=args
    plan=e.make_plan(*arguments)
    mode = i % 32
    b=plan["benchmarks"][0]
    if mode==0: plan["extra"]=True
    if mode==1: plan["schema_version"]=True
    if mode==2: plan["kind"]="unsupported"
    if mode==3: plan["wall_budget_s"]="0"
    if mode==4: plan["items_per_benchmark"]=0
    if mode==5: plan["plan_id"]="b"*64
    if mode==6: plan["plan_id"]=False
    if mode==7: plan["benchmarks"]=[]
    if mode==8: plan["benchmarks"].append(b)
    if mode==9: b["answer_options"]=None
    if mode==10: b["chance"]="0.9"
    if mode==11: b["seed"]="a"*64
    if mode==12: b["item_ids"]=None
    if mode==13: b["item_ids"][0]=" "
    if mode==14: b["item_ids"].append(b["item_ids"][0])
    if mode==15: b["whole_dataset"]=int(b["whole_dataset"])
    if mode==16: b["sampling"]="replacement"
    if mode==17: b["item_ids"].reverse()
    if mode==18: b["strata"]=None
    if mode==19: b["strata"][0]["population"]+=1
    if mode==20: b["strata"][0]["selected"]=-1
    if mode==21: b["strata"][0]["label"]=0
    if mode==22: b["strata"].append(b["strata"][0])
    if mode==23: b["dataset_sha256"]="a"
    if mode==24: b["chance"]="1.00"
    if mode==25: del b["item_ids"]
    if mode not in (5,6):
        del plan["plan_id"]
        plan["plan_id"]=e.digest(plan)
    return [plan]
"#,
        &seeds,
    );
    parity("validate_plan", &cases, |args| {
        validate_plan(&args[0]).cloned()
    });
}

#[test]
// eci_fast_check.py: def main(argv=None)
fn main_parity() {
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_main(XorShift64Star::new(0x745c_2e90_312f_0182 ^ sweep));
    }
}

// eci_fast_check.py: def main(argv=None)
fn check_main(mut rng: XorShift64Star) {
    let record = oracle(
        r#"
import test_eci_fast_check_run_check_golden as g
def check(i): return g.replay_case(json.loads(g.CORPUS.read_text())['cases'][i])[0]['return']
"#,
        &[num(0)],
    )
    .pop()
    .unwrap();
    let mut cases = Vec::new();
    for i in 0..CASES {
        let mut data = canonical(&array(&plan_arguments(&mut rng, i))[0]);
        let n = 1 + rng.below(6);
        let mut argv = vec![s("plan"), s("INPUT"), s("--output"), s("OUTPUT")];
        match i % 32 {
            0 => argv = vec![],
            1 => argv = vec![s("--help")],
            2 => argv = vec![s("validate"), s("-h")],
            3 => argv = vec![s("plan"), s("--help")],
            4 => argv = vec![s("invalid")],
            5 => argv = vec![s("validate"), s("INPUT")],
            6 => {
                argv = vec![s("validate"), s("INPUT")];
                data = canonical(&record);
            }
            7 => argv.extend([s("--count"), num(n)]),
            8 => argv.extend([s("--version"), s(format!("v{i}"))]),
            9 => argv.extend([s("--count"), s("1.5")]),
            10 => argv.extend([s("--count"), s("0")]),
            11 => argv.extend([s("--wall-budget-s=0.001")]),
            12 => argv.extend([s("--wall-budget-s=0")]),
            13 => argv = vec![s("plan"), s("--out"), s("OUTPUT"), s("INPUT")],
            14 => argv = vec![s("plan"), s("INPUT")],
            15 => argv = vec![s("plan"), s("--output"), s("OUTPUT")],
            16 => argv.push(s("more")),
            17 => argv = vec![s("plan"), s("--output"), s("OUTPUT"), s("--"), s("INPUT")],
            18 => data = "{".to_string(),
            19 => data = r#"{"test":1,"test":2}"#.to_string(),
            20 => argv.extend([s("--co"), s("٤")]),
            21 => argv = vec![s("validate"), s("MISSING")],
            23 => argv.extend([s("--wall-budget-s"), s("1".repeat(4301))]),
            24 => argv = vec![s("plan"), s("INPUT/"), s("--output"), s("OUTPUT/.")],
            25 => {
                data = format!(
                    r#"{{"custom":{{"items":[{{"id":"abc"}}],"chance":"0.{}"}}}}"#,
                    "1".repeat(4301)
                )
            }
            26 => {
                let mut faulty = record.clone();
                faulty.set("alpha", s(format!("0.{}", "1".repeat(4301))));
                faulty.set("record_id", s(digest(&without(&faulty, "record_id"))));
                data = canonical(&faulty);
                argv = vec![s("validate"), s("INPUT")];
            }
            27 => {
                data = format!(
                    r#"{{"custom":{{"items":[{{"id":"abc", "chance":"0.{}"}}]}}}}"#,
                    "1".repeat(4301)
                )
            }
            28 => {
                argv = vec![
                    s("plan"),
                    s("--version"),
                    s("v2"),
                    s("INPUT"),
                    s("--count=1"),
                    s("--out=OUTPUT"),
                ]
            }
            _ => {}
        }
        let width = s(rng.choice(&["40", "77", "80", "111", "180"]));
        cases.push(Value::Array(vec![
            Value::Array(argv),
            s(&data),
            width,
            Value::Bool(i % 32 == 22),
        ]));
    }
    for (open, close, depth) in [
        ("[", "]", 10001),
        (r#"{"x":"#, "}", 10001),
        ("[", "]", 2000),
    ] {
        let data = open.repeat(depth) + "0" + &close.repeat(depth);
        cases.push(Value::Array(vec![
            Value::Array(vec![s("validate"), s("INPUT")]),
            s(data),
            s("80"),
            Value::Bool(false),
        ]));
    }
    let expected = oracle(
        r#"
import contextlib, io, tempfile, os
from pathlib import Path
sys.argv[0] = 'eci_fast_check.py'
def check(args):
    argv, data, width, existing = args
    os.environ['COLUMNS'] = width
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        (root/'INPUT').write_text(data)
        out = root/'OUTPUT'
        if existing: out.write_text('frozen')
        before=os.getcwd()
        try:
            os.chdir(directory)
            stdout, stderr = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                try: code = e.main(list(map(str,argv)))
                except SystemExit as exc: code = exc.code
                except RecursionError as exc:
                    code = 1
                    print(f"{type(exc).__name__}: {exc}", file=sys.stderr)
        finally:
            os.chdir(before)
        return [code,stdout.getvalue(),stderr.getvalue(),out.read_text() if out.exists() else None]
"#,
        &cases,
    );
    let dir = temporary_folder("main");
    for (i, (case, want)) in cases.iter().zip(expected).enumerate() {
        let a = array(case);
        let input = dir.0.join("INPUT");
        let output = dir.0.join("OUTPUT");
        std::fs::write(&input, text(&a[1])).unwrap();
        if a[3].truthy() {
            std::fs::write(&output, "frozen").unwrap();
        }
        let args = array(&a[0])
            .iter()
            .map(|v| match v {
                Value::String(name)
                    if matches!(
                        name.as_str(),
                        Some("INPUT")
                            | Some("INPUT/")
                            | Some("OUTPUT")
                            | Some("OUTPUT/.")
                            | Some("MISSING")
                    ) =>
                {
                    dir.0
                        .join(name.as_str().unwrap())
                        .to_str()
                        .unwrap()
                        .to_owned()
                }
                Value::String(name) if name == "--out=OUTPUT" => {
                    format!("--out={}", output.to_str().unwrap())
                }
                Value::String(name) => name.as_str().unwrap().to_owned(),
                Value::Integer(name) => name.clone(),
                _ => unreachable!(),
            })
            .collect::<Vec<_>>();
        let (code, stdout, stderr) =
            agiw_orchestrator_mcp::eci_fast_check::main(&args, Some(text(&a[2])));
        let written = if output.exists() {
            let bytes = std::fs::read_to_string(&output).unwrap();
            std::fs::remove_file(&output).unwrap();
            Value::string(bytes)
        } else {
            Value::Null
        };
        assert_eq!(
            Value::Array(vec![
                num(usize::from(code)),
                Value::string(stdout),
                Value::string(stderr),
                written
            ]),
            want,
            "case {i} {:?}",
            a[0]
        );
    }
}

#[path = "eci_support/surrogates.rs"]
mod surrogates;
