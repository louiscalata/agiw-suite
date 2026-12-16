use super::*;
use std::sync::OnceLock;

const PAIRS: &str = r#"
import copy, itertools, random

def legacy(record):
    record["schema_version"] = 1
    for spec, b in zip(record["plan"]["benchmarks"], record["benchmarks"]):
        for o in b["observations"]:
            o.pop("attempts", None)
            o.pop("parsed_unit", None)
        summary = e._summarize_v1(spec, b["observations"], b["wall_time_s"], b["stop_reason"])
        b.clear()
        b.update(summary)
    record["comparison"] = e.comparisons(record, record["baseline"], record["alpha"])
    record["post"] = e._post_check_v1(e.post_inputs(record), alpha=record["alpha"])
    del record["record_id"]
    record["record_id"] = e.digest(record)
    return e.validate_record(record)

def loaded(model):
    return dict(fit_gate="already_loaded", already_loaded=dict(
        statement=e.ALREADY_LOADED_STATEMENT, served_model=model["name"],
        served_model_source="/props model_alias", advertised_models=1, n_ctx=256,
        total_slots=1, slots_idle=True, is_sleeping=None, evidence_sources=e.ALREADY_LOADED_SOURCES,
        file_size_bytes=model["file_size_bytes"], file_size_source="operator-stated",
        file_sha256_source="server-reported", quantization_source="server-reported"))

def check(args):
    index, seed = args
    rand = random.Random(seed)
    cycle, mode = divmod(index, 20)
    width = 45 if mode == 18 else 16 if mode == 19 else rand.randint(4, 7)
    items = [{"id": f"q-{seed}-{i}", "index": i} for i in range(width)]
    datasets = {"gsm8k": {"items": items}}
    if mode in (18, 19):
        datasets["arc"] = {"items": items[:16]}
        datasets["winogrande"] = {"items": items[:16]}
    elif mode in (0, 8, 16):
        datasets["other"] = {"items": items[:3], "chance": None if mode == 16 else "0.12"}
    hardware = dict(machine_label="fixture", cpu="CPU", gpu=None if mode == 4 else {"type":"GPU"},
                    memory="shared", memory_bytes=8192, runtime_build_id=f"build-{seed}")
    settings = None if mode == 5 else dict(
        scorer_id="s", prompt_template_id="p", backend="local", backend_version="1",
        temperature=0.0, max_tokens=32, ctx=256, seed=seed, stop=[], system_message="", n_epochs=1)

    def make(who, baseline=None):
        candidate = who == "candidate"
        model = dict(name="same" if mode == 2 else who, quantization="Q4", file_size_bytes=rand.randrange(5,100),
                     file_sha256=None if mode == 15 and candidate else e.digest([seed, who]))
        already_loaded = candidate and mode == 7
        available = None if already_loaded else 1 if mode == 9 and candidate else 4096
        pre = e.pre_check(model["file_size_bytes"], model["quantization"], available)
        descriptor = copy.deepcopy(datasets)
        hw = hardware.copy()
        rt = copy.deepcopy(settings)
        if candidate and mode == 13:
            if cycle % 3 == 0:
                hw["cpu"] = "other"
            elif cycle % 3 == 1:
                rt["backend_version"] = "2"
            else:
                descriptor["gsm8k"]["revision"] = "two"
        plan = e.make_plan(descriptor, width, wall_budget_s="0.55" if mode == 10 else None)
        def answer(row, benchmark):
            i = row["index"]
            if mode == 11 or mode == 3 and i == 1:
                raise TimeoutError()
            if mode == 18:
                correct = benchmark != "gsm8k" or i >= 6 or candidate == (cycle % 2 == 0)
            else:
                correct = mode == 19 or rand.choice([True, False])
            parsed = mode >= 18 or i != 0
            cutoff = not parsed and cycle % 2 == 0
            outcome = ("correct" if correct else "wrong") if parsed else ("truncated_empty" if cutoff else "unparsed")
            return dict(outcome=outcome, parsed=parsed, finish_reason="length" if cutoff else "stop",
                        cut_off=cutoff, answer_value=str(i % 3) if parsed else None, error=None,
                        seconds=rand.choice([0.1, 0.125, 0.25]), prompt_tokens=7, completion_tokens=2,
                        attempts=rand.choice([1,2]), parsed_unit="count" if parsed else None)
        stamp = "2024-01-01T00:00:00Z" if candidate else rand.choice([
            "2024-01-01T00:00:00.000001Z", "2023-12-31T23:59:59-07:00",
            "2024-01-01T01:00:00+01:00", "2024-01-01T00:00:00.123456789+10:00"])
        policy = candidate and mode == 14
        record = e.run_check(plan, descriptor, answer, model=model, hardware=hw, runtime_settings=rt, pre=pre,
                             baseline=baseline, alpha="0.01" if policy else "0.05",
                             post_options={"max_error_rate":"0"} if policy else None,
                             clock=itertools.count(0, 0.125).__next__, created_at=stamp,
                             provenance=loaded(model) if already_loaded else None)
        return legacy(record) if mode == 1 or mode == 3 and candidate else record

    peer = make("peer", make("ancestor") if mode == 8 else None)
    candidate = make("candidate", peer if mode in (1, 2, 3, 4, 5, 8, 15) else None)
    if mode == 17:
        candidate["baseline"] = dict(e.baseline_snapshot(peer), record=None)
        del candidate["record_id"]
        candidate["record_id"] = e.digest(candidate)
        e.validate_record(candidate)
    if mode >= 18:
        assert peer["post"]["decision"] == candidate["post"]["decision"] == "ADMIT"
    return [candidate, peer]
"#;

// eci_fast_check.py: def run_check(plan, datasets, answer, **kwargs)
fn record_pairs() -> &'static [Value] {
    static RECORDS: OnceLock<Vec<Value>> = OnceLock::new();
    RECORDS.get_or_init(|| {
        let mut rng = XorShift64Star::new(0xae14_1fa0_7b3e_5c2d);
        let seeds = (0..120)
            .map(|i| Value::Array(vec![num(i), Value::integer(i128::from(rng.next_u64()))]))
            .collect::<Vec<_>>();
        oracle(PAIRS, &seeds)
    })
}

const CORRUPT: &str = r#"
def check(case):
    index, (r, peer) = case
    b = r["benchmarks"][0]
    mode = index % 23
    if mode == 0:
        del r["alpha"]
    elif mode == 1:
        r["protocol_id"] = "unsupported"
    elif mode == 2:
        r["record_id"] = "0" * 64
    elif mode == 3:
        r["created_at"] = "2024-02-31T00:00:00Z"
    elif mode == 4:
        r["model"]["file_size_bytes"] += 1
    elif mode == 5:
        r["hardware"]["memory_bytes"] = 1
        r["pre"] = e.pre_check(r["model"]["file_size_bytes"], "Q4", 2048)
    elif mode == 6:
        r["benchmarks"] = []
    elif mode == 7:
        b["observations"] = None
    elif mode == 8:
        b["stop_reason"] = "unplanned"
    elif mode == 9 and b["observations"]:
        b["observations"][0]["item_id"] = "unplanned"
    elif mode == 10:
        b["correct"] += 1
    elif mode == 11:
        r["wall_time_s"] = 0
    elif mode == 12:
        r["comparison"] = {}
    elif mode == 13:
        r["post"]["inputs"]["alpha"] = "0.04"
    elif mode == 14:
        r["post"]["reasons"] = []
    elif mode == 15:
        r["plan"]["items_per_benchmark"] += 1
    elif mode == 16:
        r["baseline"] = dict(e.baseline_snapshot(peer), outcomes_sha256="0"*64)
    elif mode == 17:
        r["provenance"] = {"fit_gate": "invalid"}
    elif mode == 18 and b["observations"]:
        r["pre"] = e.pre_check(r["model"]["file_size_bytes"], "Q4", 0)
    elif mode == 19:
        b["stop_reason"] = "errors" if b["stop_reason"] != "errors" else "complete"
    elif mode == 20:
        r["journal"] = " "
    elif mode == 21 and b["observations"]:
        r["schema_version"] = 1
        b["observations"][0]["attempts"] = 1
    else:
        r["hardware"]["gpu"] = {}
    if mode != 2:
        del r["record_id"]
        r["record_id"] = e.digest(r)
    try:
        e.validate_record(r)
    except e.ValidationError:
        return [r]
    raise AssertionError(index)
"#;

#[test]
// eci_fast_check.py: def validate_record(record, _seen=())
fn record_validation_and_projections() {
    let mut cases = record_pairs()
        .iter()
        .map(|pair| Value::Array(vec![array(pair)[0].clone()]))
        .collect::<Vec<_>>();
    parity("legacy_record", &cases, |args| {
        Ok(Value::Bool(legacy_record(&args[0])))
    });
    parity("baseline_outcomes", &cases, |args| {
        Ok(baseline_outcomes(&args[0]))
    });
    parity("baseline_snapshot", &cases, |args| {
        Ok(baseline_snapshot(&args[0]))
    });
    parity("post_inputs", &cases, |args| Ok(post_inputs(&args[0])));
    parity("record_fit_gate", &cases, |args| {
        record_fit_gate(&args[0]).map(s)
    });
    parity("screening_evidence", &cases, |args| {
        Ok(screening_evidence(&args[0]))
    });
    parity("screening_baseline_evidence", &cases, |args| {
        Ok(screening_baseline_evidence(&args[0]))
    });
    let indexed = record_pairs()
        .iter()
        .enumerate()
        .map(|(index, pair)| Value::Array(vec![num(index), pair.clone()]))
        .collect::<Vec<_>>();
    cases.extend(oracle(CORRUPT, &indexed));
    parity("validate_record", &cases, |args| {
        validate_record(&args[0]).cloned()
    });
}

#[test]
// eci_fast_check.py: def verified_baseline(binding, seen=())
fn bound_evidence() {
    let bindings = oracle(
        r#"
def check(pair):
    return e.baseline_snapshot(pair[1])
"#,
        record_pairs(),
    );
    let mut baselines = Vec::new();
    let mut comparisons_cases = Vec::new();
    for (i, mut binding) in bindings.into_iter().enumerate() {
        let mut seen = Vec::new();
        match i % 11 {
            0 => binding = Value::Null,
            1 => binding.set("record", Value::Null),
            2 => binding.set("record_id", s(&"a".repeat(64))),
            3 => binding.set("outcomes_sha256", s(&"0".repeat(64))),
            4 => seen.push(at(&binding, "record_id").clone()),
            5 => seen = vec![s("other"); 32],
            6 => seen = vec![s("other"); 31],
            7 => binding.set("extra", Value::Null),
            8 => binding.set("record", Value::Bool(false)),
            _ => {}
        }
        let seen = Value::Array(seen);
        let candidate = array(&record_pairs()[i])[0].clone();
        let alpha = s(if i % 17 == 0 { "1" } else { "0.05" });
        baselines.push(Value::Array(vec![binding.clone(), seen.clone()]));
        comparisons_cases.push(Value::Array(vec![candidate, binding, alpha, seen]));
    }
    let seen = |arg: &Value| {
        array(arg)
            .iter()
            .map(|id| text(id).to_owned())
            .collect::<Vec<_>>()
    };
    parity_with(
        "def invoke(binding, seen): return e.verified_baseline(binding, tuple(seen))",
        &baselines,
        |args| verified_baseline(&args[0], &seen(&args[1])).cloned(),
    );
    parity_with("def invoke(record, binding, alpha, seen): return e.comparisons(record, binding, alpha, tuple(seen))",
        &comparisons_cases, |args| comparisons(&args[0], &args[1], &args[2], &seen(&args[3])));
}

#[test]
// eci_fast_check.py: def pair_verdict(candidate, baseline, alpha="0.05")
fn paired_records() {
    parity("screening_mismatches", record_pairs(), |args| {
        screening_mismatches(&args[0], &args[1])
    });
    let cases = record_pairs()
        .iter()
        .enumerate()
        .map(|(i, pair)| {
            let mut args = array(pair).to_vec();
            args.push(s(if i % 7 == 0 { "0.01" } else { "0.05" }));
            Value::Array(args)
        })
        .collect::<Vec<_>>();
    parity("_comparisons_validated", &cases, |args| {
        _comparisons_validated(&args[0], &args[1], &args[2])
    });
    parity("_pair_verdict_validated", &cases, |args| {
        _pair_verdict_validated(&args[0], &args[1], &args[2])
    });
    parity("pair_verdict", &cases, |args| {
        pair_verdict(&args[0], &args[1], &args[2])
    });
    let missing_hash = &array(&record_pairs()[15])[0];
    parity(
        "_pair_verdict_validated",
        &[Value::Array(vec![
            missing_hash.clone(),
            Value::Null,
            s("0.05"),
        ])],
        |args| _pair_verdict_validated(&args[0], &args[1], &args[2]),
    );
}

#[test]
#[should_panic(expected = "TypeError")]
// eci_fast_check.py: def _pair_verdict_validated(candidate, baseline, alpha)
fn paired_record_without_baseline() {
    let candidate = &array(&record_pairs()[0])[0];
    let expected = oracle(
        r#"
def check(candidate):
    try:
        e._pair_verdict_validated(candidate, None, "0.05")
    except TypeError as error:
        return str(error)
"#,
        std::slice::from_ref(candidate),
    );
    assert_eq!(expected[0], s("'NoneType' object is not subscriptable"));
    let _ = _pair_verdict_validated(candidate, &Value::Null, &s("0.05"));
}

#[test]
// eci_fast_check.py: def rank(records)
fn screening_groups() {
    let mut cases = record_pairs()
        .iter()
        .map(|pair| Value::Array(vec![pair.clone()]))
        .collect::<Vec<_>>();
    let candidate = &array(&record_pairs()[18])[0];
    let mut cross = array(&record_pairs()[19]).to_vec();
    cross.push(candidate.clone());
    for records in [
        vec![],
        vec![candidate.clone()],
        vec![candidate.clone(); 2],
        cross,
    ] {
        cases.push(Value::Array(vec![Value::Array(records)]));
    }
    for records in [
        s(""),
        Value::Object(vec![]),
        s("bad"),
        Value::object(vec![("x", num(0))]),
    ] {
        cases.push(Value::Array(vec![records]));
    }
    assert_eq!(cases.len(), 128);
    parity("rank", &cases, |args| rank(&args[0]));
}

#[test]
// eci_fast_check.py: def validate_record(record, _seen=())
fn baseline_depth_limit() {
    let seed = &array(&record_pairs()[9])[0];
    let cases = oracle(
        r#"
def check(args):
    record, depth = args
    for _ in range(depth - 1):
        previous = record
        record = dict(record, baseline=e.baseline_snapshot(previous))
        record["comparison"] = e._comparisons_validated(record,previous,record["alpha"])
        del record["record_id"]
        record["record_id"] = e.digest(record)
    return [record]
"#,
        &[
            Value::Array(vec![seed.clone(), num(32)]),
            Value::Array(vec![seed.clone(), num(33)]),
        ],
    );
    assert!(validate_record(&array(&cases[0])[0]).is_ok());
    assert_eq!(
        validate_record(&array(&cases[1])[0]).unwrap_err().0,
        "cyclic or excessively deep baseline chain"
    );
    parity("validate_record", &cases, |args| {
        validate_record(&args[0]).cloned()
    });
}
