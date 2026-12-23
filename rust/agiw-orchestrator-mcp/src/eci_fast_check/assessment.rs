use super::*;

pub const OUTCOMES: &[&str] = &["correct", "wrong", "truncated_empty", "unparsed", "error"];
pub const TOKEN_LIMIT_REASONS: &[&str] = &[
    "length",
    "max_tokens",
    "model_length",
    "token_limit",
    "sample.limit",
    "sample_limit",
];
pub const ALREADY_LOADED_FIELDS: &str = "statement served_model served_model_source advertised_models n_ctx total_slots slots_idle is_sleeping evidence_sources file_size_bytes file_size_source file_sha256_source quantization_source";
pub const ALREADY_LOADED_STATEMENT: &str = "operator-stated: the requested model is already loaded and serving; available memory was not measured";
pub const ALREADY_LOADED_SOURCES: &[&str] = &["/props", "/slots", "/v1/models"];
pub const STATED_SOURCES: &[&str] = &["server-reported", "operator-stated"];
const HARDWARE_FIELDS: &[&str] = &["machine_label", "cpu", "gpu", "memory", "runtime_build_id"];

// eci_fast_check.py: def normalized(raw, chance)
pub fn normalized(raw: &Value, chance: &Value) -> EciResult<Value> {
    numeric(raw, &num(0), Some(&num(1)), true, false)?;
    let c = if let Value::String(value) = chance {
        let exact = decimal(chance, "0", Some("1"), false)?;
        if exact.numerator() == exact.denominator() {
            return Err(ValidationError::new("chance must be below one"));
        }
        value.as_str().expect("decimal").to_owned()
    } else {
        numeric(chance, &num(0), Some(&num(1)), true, false)?;
        if chance == &Value::Null {
            return Ok(Value::Null);
        }
        if number(chance)? == 1.0 {
            return Err(ValidationError::new("chance must be below one"));
        }
        canonical(chance)
    };
    if raw == &Value::Null {
        return Ok(Value::Null);
    }
    Ok(Value::Float(crate::python_decimal::normalized(
        &canonical(raw),
        &c,
    )))
}

// eci_fast_check.py: def statistics(correct, n, chance)
pub fn statistics(correct: &Value, n: &Value, chance: &Value) -> EciResult<Value> {
    numeric(n, &num(0), None, false, true)?;
    numeric(correct, &num(0), Some(n), false, true)?;
    normalized(&Value::Null, chance)?;
    if !n.truthy() {
        return Ok(Value::object(vec![
            ("accuracy", Value::Null),
            ("interval95", Value::Null),
            ("normalized_score", Value::Null),
            ("normalized_interval95", Value::Null),
        ]));
    }
    let successes = int(correct);
    let planned = int(n);
    let p = successes.true_divide(&planned).unwrap();
    let total = number(n)?;
    let four_n2 = planned.mul(&planned).mul(&PyInt::from_i128(4));
    let four_n2 = crate::python_sum::integer_float(&four_n2.lexeme())?;
    let z = 1.959963984540054;
    let z2 = z * z;
    let centre = (p + z2 / (2.0 * total)) / (1.0 + z2 / total);
    let half = z * (p * (1.0 - p) / total + z2 / four_n2).sqrt() / (1.0 + z2 / total);
    let interval = vec![
        Value::Float(if successes.is_zero() {
            0.0
        } else {
            (centre - half).max(0.0)
        }),
        Value::Float(if successes == planned {
            1.0
        } else {
            (centre + half).min(1.0)
        }),
    ];
    let normalized_interval = if chance == &Value::Null {
        Value::Null
    } else {
        Value::Array(
            interval
                .iter()
                .map(|x| normalized(x, chance))
                .collect::<EciResult<_>>()?,
        )
    };
    Ok(Value::object(vec![
        ("accuracy", Value::Float(p)),
        ("interval95", Value::Array(interval)),
        ("normalized_score", normalized(&Value::Float(p), chance)?),
        ("normalized_interval95", normalized_interval),
    ]))
}

// eci_fast_check.py: def mcnemar(candidate, baseline, alpha="0.05", expected_ids=None)
pub fn mcnemar(
    candidate: &Value,
    baseline: &Value,
    alpha: &Value,
    expected_ids: &Value,
) -> EciResult<Value> {
    let exact_alpha = significance(alpha)?;
    let mut expected = BTreeSet::new();
    let mut outcomes = Vec::new();
    for values in [candidate, baseline] {
        if !matches!(values, Value::Object(items) if items.iter().all(|(_, value)| matches!(value, Value::Bool(_) | Value::Null)))
        {
            return Err(ValidationError::new(
                "paired outcomes must be boolean or null",
            ));
        }
        let mut recorded = BTreeMap::new();
        for (key, v) in pairs(values) {
            string(&s(key), false)?;
            expected.insert(key.clone());
            if let Value::Bool(answer) = v {
                recorded.insert(key, *answer);
            }
        }
        outcomes.push(recorded);
    }
    let mut other = BTreeSet::new();
    let mut nan_count = 0;
    if expected_ids != &Value::Null {
        let planned: BTreeSet<_> = match expected_ids {
            Value::String(keys) => json::text::characters(keys).collect(),
            Value::Object(items) => items.iter().map(|(k, _)| k.clone()).collect(),
            Value::Array(keys) => keys
                .iter()
                .filter_map(|k| {
                    let repr = match k {
                        Value::String(key) => return Some(key.clone()),
                        Value::Integer(v) => v.clone(),
                        Value::Bool(b) => i32::from(*b).to_string(),
                        Value::Float(f) if f.fract() == 0.0 => PyInt::from_f64(*f).lexeme(),
                        Value::Float(f) if f.is_nan() => {
                            nan_count += 1;
                            return None;
                        }
                        Value::Float(f) => json::float_repr(*f),
                        Value::Null => "null".to_owned(),
                        _ => panic!("unhashable expected id"),
                    };
                    other.insert(repr);
                    None
                })
                .collect(),
            _ => panic!("expected_ids is not iterable"),
        };
        if !expected.is_subset(&planned) {
            return Err(ValidationError::new("unplanned paired item"));
        }
        expected = planned;
    }
    let a = &outcomes[0];
    let b = &outcomes[1];
    let mut counts = [0usize; 4];
    for (key, yes) in a {
        if let Some(peer) = b.get(key) {
            counts[2 * usize::from(*yes) + usize::from(*peer)] += 1;
        }
    }
    let [both_wrong, baseline_only, model_only, both_correct] = counts;
    let discordant = model_only + baseline_only;
    let n = discordant as u64;
    let mut term = PyInt::from_i128(1);
    let mut tail = term.clone();
    for k in 1..=model_only.min(baseline_only) as u64 {
        term = term
            .mul(&PyInt::from_i128(i128::from(n - k + 1)))
            .divmod(&PyInt::from_i128(i128::from(k)))
            .0;
        tail = tail.add(&term);
    }
    let top = tail.add(&tail);
    let bottom = PyInt::from_i128(2).pow(n);
    let exact = if top.compare(&bottom).is_ge() {
        Fraction::from_int(PyInt::from_i128(1))
    } else {
        Fraction::new(top, bottom).unwrap()
    };
    let n_expected = expected.len() + other.len() + nan_count;
    let complete = a.len() == n_expected && b.len() == n_expected;
    let verdict = if complete && model_only != baseline_only && exact.compare(&exact_alpha).is_lt()
    {
        if model_only > baseline_only {
            "BETTER"
        } else {
            "WORSE"
        }
    } else {
        "INCONCLUSIVE"
    };
    Ok(Value::object(vec![
        ("verdict", s(verdict)),
        ("alpha", alpha.clone()),
        ("verification", s("VERIFIED")),
        (
            "reason",
            s(if complete {
                "complete pairs"
            } else {
                "incomplete pairs"
            }),
        ),
        ("n_expected", num(n_expected)),
        ("n_candidate", num(a.len())),
        ("n_baseline", num(b.len())),
        ("n_shared", num(counts.iter().sum())),
        ("n_discordant", num(discordant)),
        ("both_correct", num(both_correct)),
        ("both_wrong", num(both_wrong)),
        ("model_only", num(model_only)),
        ("baseline_only", num(baseline_only)),
        ("p_value", Value::Float(exact.to_f64().unwrap())),
        (
            "p_exact",
            Value::Array(vec![
                s(exact.numerator().lexeme()),
                s(exact.denominator().lexeme()),
            ]),
        ),
    ]))
}

// eci_fast_check.py: def wilson_exact(correct, n)
pub fn wilson_exact(correct: &Value, n: &Value) -> (Fraction, Fraction) {
    let rational_integer = |v: &Value| match v {
        Value::Bool(b) => PyInt::from_i128(i128::from(*b)),
        _ => int(v),
    };
    let c = rational_integer(correct);
    let n = rational_integer(n);
    let z2 = "1.959963984540054"
        .parse::<Fraction>()
        .unwrap()
        .pow(2)
        .unwrap();
    let (z, d) = (z2.numerator(), z2.denominator());
    let two = PyInt::from_i128(2);
    let four = PyInt::from_i128(4);
    let denominator = n.mul(d).add(z);
    let centre = Fraction::new(two.mul(&c).mul(d).add(z), two.mul(&denominator)).unwrap();
    let spread = four.mul(&c).mul(&n.sub(&c)).mul(d).add(&z.mul(&n));
    let half_squared =
        Fraction::new(z.mul(&spread), four.mul(&n).mul(&denominator.pow(2))).unwrap();
    (centre, half_squared)
}

// eci_fast_check.py: def decision(base, reasons, inputs, advisory, order)
pub fn decision(
    base: &Value,
    reasons: &Value,
    inputs: &Value,
    advisory: &Value,
    order: &Value,
) -> EciResult<Value> {
    let mut result = base;
    if advisory != &Value::Null {
        fields(advisory, "decision reasons")?;
        let stated = at(advisory, "decision");
        let priorities = array(order);
        if !priorities.contains(stated) || !matches!(at(advisory, "reasons"), Value::Array(_)) {
            return Err(ValidationError::new("invalid advisory"));
        }
        for reason in array(at(advisory, "reasons")) {
            string(reason, false)?;
        }
        let priority = |v: &Value| priorities.iter().position(|k| k == v).unwrap();
        if priority(stated) > priority(base) {
            result = stated;
        }
    }
    Ok(Value::object(vec![
        ("decision", result.clone()),
        ("local_decision", base.clone()),
        ("reasons", reasons.clone()),
        ("inputs", inputs.clone()),
        ("advisory", advisory.clone()),
    ]))
}

// eci_fast_check.py: def pre_check(file_size_bytes, quantization, available_memory_bytes, safety_margin="0.25", advisory=None)
pub fn pre_check(inputs: &Value, advisory: &Value) -> EciResult<Value> {
    let file = at(inputs, "file_size_bytes");
    let quant = at(inputs, "quantization");
    let memory = at(inputs, "available_memory_bytes");
    let margin = inputs
        .get("safety_margin")
        .cloned()
        .unwrap_or_else(|| s("0.25"));
    numeric(file, &num(1), None, true, true)?;
    string(quant, true)?;
    numeric(memory, &num(0), None, true, true)?;
    let reserve = decimal(&margin, "0", Some("1"), true)?;
    if reserve.numerator() == reserve.denominator() {
        return Err(ValidationError::new("reserve must be below one"));
    }
    let (base, reason) = if [file, quant, memory].contains(&&Value::Null) {
        (
            "UNKNOWN",
            "File size, quantization or available memory is unknown.",
        )
    } else if int(file)
        .mul(reserve.denominator())
        .compare(&int(memory).mul(&reserve.denominator().sub(reserve.numerator())))
        .is_gt()
    {
        (
            "SKIP",
            "Model file exceeds available memory after the safety reserve.",
        )
    } else {
        (
            "CHECK",
            "File fits the estimate; actual runtime/KV memory remains unverified.",
        )
    };
    let inputs = Value::object(vec![
        ("file_size_bytes", file.clone()),
        ("quantization", quant.clone()),
        ("available_memory_bytes", memory.clone()),
        ("safety_margin", margin),
    ]);
    decision(
        &s(base),
        &Value::Array(vec![s(reason)]),
        &inputs,
        advisory,
        &Value::Array(vec![s("CHECK"), s("UNKNOWN"), s("SKIP")]),
    )
}

// eci_fast_check.py: def fit_gate(model, pre, provenance)
pub fn fit_gate(model: &Value, pre: &Value, provenance: &Value) -> EciResult<&'static str> {
    if !provenance.contains_key("fit_gate") && !provenance.contains_key("already_loaded") {
        return Ok("memory_estimate");
    }
    if get(provenance, "fit_gate") != &s("already_loaded") {
        return Err(ValidationError::new("unknown fit gate"));
    }
    let evidence = get(provenance, "already_loaded");
    fields(evidence, ALREADY_LOADED_FIELDS)?;
    let field = |k: &str| at(evidence, k);
    if field("statement") != &s(ALREADY_LOADED_STATEMENT) {
        return Err(ValidationError::new("already-loaded statement differs"));
    }
    if !matches!(field("is_sleeping"), Value::Null | Value::Bool(false)) {
        return Err(ValidationError::new(
            "already-loaded lane must not be sleeping",
        ));
    }
    for key in ["n_ctx", "total_slots"] {
        if !matches!(field(key), Value::Integer(n) if !n.starts_with('-') && n != "0") {
            return Err(ValidationError::new(
                "already-loaded context and slots must be positive integers",
            ));
        }
    }
    let inputs = at(pre, "inputs");
    let stated = |key: &str| matches!(field(key), Value::String(v) if v.as_str().is_some_and(|s| STATED_SOURCES.contains(&s)));
    if field("served_model") != at(model, "name")
        || field("advertised_models") != &num(1)
        || field("slots_idle") != &Value::Bool(true)
        || !matches!(field("served_model_source"), Value::String(v) if matches!(v.as_str(), Some("/props model_alias") | Some("/props model.id")))
        || field("evidence_sources")
            != &Value::Array(ALREADY_LOADED_SOURCES.iter().map(s).collect())
        || field("file_size_source") != &s("operator-stated")
        || !stated("file_sha256_source")
        || !stated("quantization_source")
        || !matches!(field("file_size_bytes"), Value::Integer(_))
        || field("file_size_bytes") != at(inputs, "file_size_bytes")
    {
        return Err(ValidationError::new(
            "already-loaded evidence is incomplete or disagrees",
        ));
    }
    if at(pre, "decision") != &s("UNKNOWN")
        || at(pre, "local_decision") != &s("UNKNOWN")
        || at(inputs, "available_memory_bytes") != &Value::Null
        || at(inputs, "file_size_bytes") == &Value::Null
        || at(inputs, "quantization") == &Value::Null
        || provenance
            .get("available_memory_source")
            .is_some_and(|v| v != &s("unknown"))
    {
        return Err(ValidationError::new(
            "already-loaded gate applies only when available memory is unknown",
        ));
    }
    Ok("already_loaded")
}

// eci_fast_check.py: def binomial_upper_tail(correct, n, chance)
pub fn binomial_upper_tail(correct: u64, n: u64, chance: &Fraction) -> Fraction {
    if correct == 0 || correct > n {
        return Fraction::from_int(PyInt::from_i128(i128::from(correct == 0)));
    }
    let p = chance.numerator();
    let q = chance.denominator().sub(p);
    let complement = correct - 1 < n - correct;
    let (a, b, last) = if complement {
        (&q, p, correct - 1)
    } else {
        (p, &q, n - correct)
    };
    let mut term = a.pow(n);
    let mut sum = term.clone();
    if !a.is_zero() {
        for k in 1..=last {
            term = term
                .mul(&PyInt::from_i128(i128::from(n - k + 1)))
                .mul(b)
                .divmod(&a.mul(&PyInt::from_i128(i128::from(k))))
                .0;
            sum = sum.add(&term);
        }
    }
    let den = chance.denominator().pow(n);
    Fraction::new(if complement { den.sub(&sum) } else { sum }, den).unwrap()
}

// eci_fast_check.py: def post_check(evidence, min_coverage="1", max_interval_width="0.2", max_error_rate="0.01", max_truncation_rate="0.05", max_unparsed_rate="0.10", alpha="0.05", advisory=None)
pub fn post_check(
    evidence: &Value,
    options: &Value,
    alpha: &Value,
    advisory: &Value,
) -> EciResult<Value> {
    admission(evidence, options, alpha, advisory, false)
}

// eci_fast_check.py: def _post_check_v1(evidence, min_coverage="1", max_interval_width="0.2", max_error_rate="0.01", max_truncation_rate="0.05", max_unparsed_rate="0.10", alpha="0.05", advisory=None)
pub fn _post_check_v1(
    evidence: &Value,
    options: &Value,
    alpha: &Value,
    advisory: &Value,
) -> EciResult<Value> {
    admission(evidence, options, alpha, advisory, true)
}

// eci_fast_check.py: def post_check(evidence, min_coverage, max_interval_width, max_error_rate, max_truncation_rate, max_unparsed_rate, alpha, advisory)
fn admission(
    evidence: &Value,
    options: &Value,
    alpha: &Value,
    advisory: &Value,
    legacy: bool,
) -> EciResult<Value> {
    let mut inputs = Value::object(vec![
        ("evidence", evidence.clone()),
        ("alpha", alpha.clone()),
    ]);
    let mut limits = BTreeMap::new();
    let mut relaxed = false;
    for &(key, default) in STANDARD_POST {
        let value = options.get(key).cloned().unwrap_or_else(|| s(default));
        let minimum = key == "min_coverage";
        let limit = decimal(&value, "0", Some("1"), minimum)?;
        let comparison = limit.compare(&default.parse().unwrap());
        relaxed |= if minimum {
            comparison.is_lt()
        } else {
            comparison.is_gt()
        };
        inputs.set(key, value);
        limits.insert(key, limit);
    }
    let exact_alpha = if legacy {
        decimal(alpha, "0", Some("1"), true)?
    } else {
        significance(alpha)?
    };
    let Value::Array(rows) = evidence else {
        return Err(ValidationError::new("post evidence must be an array"));
    };
    let mut reasons = Vec::new();
    let mut unknown = Vec::new();
    let mut transport_unknown = false;
    if relaxed || (!legacy && exact_alpha.compare(&"0.05".parse().unwrap()).is_gt()) {
        unknown.push("Admission policy exceeds standard ranking safety bounds.");
    }
    let max_width2 = limits["max_interval_width"].pow(2).unwrap();
    for row in rows {
        fields(
            row,
            "planned attempted correct parsed errors truncations chance answer_options top_answer_count unknown_finish",
        )?;
        let field = |k: &str| at(row, k);
        let planned = field("planned");
        numeric(planned, &num(1), None, false, true)?;
        for name in [
            "attempted",
            "correct",
            "parsed",
            "errors",
            "truncations",
            "top_answer_count",
            "unknown_finish",
        ] {
            numeric(field(name), &num(0), Some(planned), false, true)?;
        }
        numeric(field("answer_options"), &num(2), None, true, true)?;
        let n = int(planned);
        let attempted = int(field("attempted"));
        let parsed = int(field("parsed"));
        let errors = int(field("errors"));
        let truncations = int(field("truncations"));
        let top = int(field("top_answer_count"));
        let missing = attempted.sub(&parsed);
        if int(field("correct")).compare(&parsed).is_gt()
            || missing.is_negative()
            || errors
                .compare(if legacy { &attempted } else { &missing })
                .is_gt()
            || truncations.compare(&missing).is_gt()
            || int(field("unknown_finish")).compare(&attempted).is_gt()
            || top.compare(&parsed).is_gt()
            || top.is_zero() != parsed.is_zero()
        {
            return Err(ValidationError::new("post counts disagree"));
        }
        let chance = if field("chance") == &Value::Null {
            None
        } else {
            let chance = decimal(field("chance"), "0", Some("1"), false)?;
            if chance.numerator() == chance.denominator() {
                return Err(ValidationError::new("chance must be below one"));
            }
            Some(chance)
        };
        let compare = |part: &PyInt, total: &PyInt, limit: &Fraction| {
            part.mul(limit.denominator())
                .compare(&total.mul(limit.numerator()))
        };
        let excessive_errors = compare(&errors, &n, &limits["max_error_rate"]).is_gt();
        let truncated = compare(&truncations, &n, &limits["max_truncation_rate"]).is_gt();
        let truncation_reason = "answers cut off at the token limit: raise the limit and re-run";
        if legacy {
            if compare(&attempted, &n, &limits["min_coverage"]).is_lt() {
                reasons.push("Coverage is below the declared minimum.");
            }
        } else {
            if excessive_errors {
                unknown.push("Errors exceed the declared maximum rate; model quality is unknown.");
                transport_unknown = true;
            }
            if attempted != n {
                unknown.push(
                    "Incomplete sample: check stopped before all planned items were attempted.",
                );
                continue;
            }
            if truncated {
                reasons.push(truncation_reason);
            }
            if excessive_errors {
                continue;
            }
        }
        let (_, half2) = wilson_exact(field("correct"), planned);
        if compare(
            &half2.numerator().mul(&PyInt::from_i128(4)),
            half2.denominator(),
            &max_width2,
        )
        .is_ge()
        {
            reasons.push("A Wilson interval meets or exceeds the declared maximum width.");
        }
        if legacy && excessive_errors {
            reasons.push("Errors exceed the declared maximum rate.");
        }
        if legacy && truncated {
            reasons.push(truncation_reason);
        }
        let (unparsed_count, denominator) = if legacy {
            (missing, n)
        } else {
            (missing.sub(&errors), attempted.sub(&errors))
        };
        let unparsed = !denominator.is_zero()
            && compare(&unparsed_count, &denominator, &limits["max_unparsed_rate"]).is_gt();
        if unparsed {
            reasons.push("runtime/model incompatibility suspected: answers could not be parsed");
        }
        let incompatible = "runtime/model incompatibility suspected";
        if parsed.is_zero() {
            reasons.push(incompatible);
        }
        let degenerate = field("answer_options") != &Value::Null
            && !parsed.is_zero()
            && compare(&top, &parsed, &"0.90".parse().unwrap()).is_ge();
        match chance {
            None => unknown.push("Chance baseline is unknown."),
            Some(chance) if chance.numerator().is_zero() => {
                if degenerate {
                    reasons.push(incompatible);
                }
            }
            Some(chance)
                if binomial_upper_tail(
                    count(field("correct")) as u64,
                    count(planned) as u64,
                    &chance,
                )
                .compare(&exact_alpha)
                .is_gt() =>
            {
                if unparsed || degenerate {
                    reasons.push(incompatible);
                } else {
                    unknown.push("not distinguishable from chance on this sample: weak model or incompatible runtime; re-run with a larger sample or check the runtime");
                }
            }
            Some(_) => {}
        }
        if field("unknown_finish").truthy() {
            unknown.push("Cutoff/finish evidence is unknown.");
        }
    }
    let base = if transport_unknown {
        "UNKNOWN"
    } else if !reasons.is_empty() {
        "REJECT"
    } else if !unknown.is_empty() || rows.is_empty() {
        "UNKNOWN"
    } else {
        "ADMIT"
    };
    reasons.extend(unknown);
    let mut seen = BTreeSet::new();
    reasons.retain(|r| seen.insert(*r));
    if reasons.is_empty() {
        reasons.push(if rows.is_empty() {
            "Required evidence is unknown."
        } else {
            "All local admissibility thresholds are met."
        });
    }
    decision(
        &s(base),
        &Value::Array(reasons.into_iter().map(s).collect()),
        &inputs,
        advisory,
        &Value::Array(vec![s("ADMIT"), s("UNKNOWN"), s("REJECT")]),
    )
}

// eci_fast_check.py: def hardware_known(hardware)
pub fn hardware_known(hardware: &Value) -> bool {
    assert!(matches!(hardware, Value::Object(_)), "AttributeError");
    HARDWARE_FIELDS
        .iter()
        .all(|key| get(hardware, key) != &Value::Null)
}

// eci_fast_check.py: def identity(model, hardware, settings)
pub fn identity(model: &Value, hardware: &Value, settings: &Value) -> EciResult<()> {
    fields(model, "name file_sha256 quantization file_size_bytes")?;
    string(at(model, "name"), false)?;
    sha(at(model, "file_sha256"), true)?;
    string(at(model, "quantization"), true)?;
    numeric(at(model, "file_size_bytes"), &num(1), None, true, true)?;
    if !HARDWARE_FIELDS.iter().all(|key| hardware.contains_key(key)) {
        return Err(ValidationError::new(
            "hardware identity requires machine label, CPU, GPU, memory and runtime build id",
        ));
    }
    json_value(hardware)?;
    for key in ["machine_label", "runtime_build_id"] {
        string(at(hardware, key), true)?;
    }
    for key in ["cpu", "gpu", "memory"] {
        match at(hardware, key) {
            Value::Null => (),
            Value::Object(items) if !items.is_empty() => (),
            Value::String(v) if !v.strip().is_empty() => (),
            _ => {
                return Err(ValidationError::new(
                    "hardware descriptor must be nonempty text, object or null",
                ))
            }
        }
    }
    numeric(get(hardware, "memory_bytes"), &num(1), None, true, true)?;
    if settings == &Value::Null {
        return Ok(());
    }
    if !matches!(settings, Value::Object(_)) {
        return Err(ValidationError::new(
            "runtime settings must be an object or null",
        ));
    }
    json_value(settings)?;
    for key in [
        "scorer_id",
        "parse_version",
        "prompt_template_id",
        "prompt_template_version",
        "backend",
        "backend_version",
    ] {
        string(get(settings, key), true)?;
    }
    let manifest = get(settings, "prompt_template_sha256");
    sha(manifest, true)?;
    if let Some(template) = settings.get("prompt_template") {
        if !matches!(template, Value::Object(_)) || &Value::string(digest(template)) != manifest {
            return Err(ValidationError::new(
                "prompt template hash disagrees with manifest",
            ));
        }
    }
    for key in ["max_tokens", "ctx", "n_epochs"] {
        numeric(get(settings, key), &num(1), None, true, true)?;
    }
    numeric(get(settings, "seed"), &num(0), None, true, true)?;
    if get(settings, "n_epochs") != &Value::Null && get(settings, "n_epochs") != &num(1) {
        return Err(ValidationError::new(
            "fast-check v1 scores one answer per item",
        ));
    }
    numeric(get(settings, "temperature"), &num(0), None, true, false)?;
    if !matches!(
        get(settings, "system_message"),
        Value::String(_) | Value::Null
    ) {
        return Err(ValidationError::new("system_message must be text or null"));
    }
    let stop = get(settings, "stop");
    if stop != &Value::Null
        && !matches!(stop, Value::Array(items) if items.iter().all(|x| matches!(x, Value::String(_))))
    {
        return Err(ValidationError::new(
            "stop must be an array of text or null",
        ));
    }
    Ok(())
}

// eci_fast_check.py: def settings_known(settings)
pub fn settings_known(settings: &Value) -> bool {
    assert!(
        matches!(settings, Value::Null | Value::Object(_)),
        "AttributeError"
    );
    COMPARISON_SETTINGS
        .iter()
        .all(|k| get(settings, k) != &Value::Null)
}

// eci_fast_check.py: def validate_observation(o)
pub fn validate_observation(o: &Value) -> EciResult<()> {
    fields(
        &without(o, "parse_rule parsed_unit attempts"),
        "item_id outcome parsed finish_reason cut_off answer_value correct prompt_tokens completion_tokens seconds error",
    )?;
    let field = |k: &str| at(o, k);
    string(field("item_id"), false)?;
    if !matches!(field("outcome"), Value::String(v) if v.as_str().is_some_and(|s| OUTCOMES.contains(&s)))
        || !matches!(field("parsed"), Value::Bool(_))
        || !matches!(field("correct"), Value::Bool(_))
    {
        return Err(ValidationError::new(
            "invalid outcome, parsed state or correctness",
        ));
    }
    let outcome = text(field("outcome"));
    let parsed = field("parsed").truthy();
    if field("correct").truthy() != (outcome == "correct") {
        return Err(ValidationError::new("correctness disagrees with outcome"));
    }
    if (matches!(outcome, "correct" | "wrong") && !parsed)
        || (matches!(outcome, "truncated_empty" | "unparsed") && parsed)
    {
        return Err(ValidationError::new("outcome disagrees with parsed state"));
    }
    string(field("finish_reason"), true)?;
    let Value::Bool(cut_off) = field("cut_off") else {
        return Err(ValidationError::new("cut_off must be an explicit boolean"));
    };
    if !cut_off
        && matches!(field("finish_reason"), Value::String(v) if v.as_str().is_some_and(|s| TOKEN_LIMIT_REASONS.contains(&s)))
    {
        return Err(ValidationError::new("finish reason conflicts with cut_off"));
    }
    if (outcome == "truncated_empty") != (*cut_off && !parsed) {
        return Err(ValidationError::new(
            "cutoff without a parsed answer must be truncated_empty",
        ));
    }
    let value = field("answer_value");
    if parsed {
        string(value, false)?;
        let v = pytext(value);
        if v.len() > 128 || v.strip() != *v || v.codepoints().any(|c| c < 32) {
            return Err(ValidationError::new(
                "answer_value must be a short normalized string",
            ));
        }
    } else if value != &Value::Null {
        return Err(ValidationError::new("unparsed answer_value must be null"));
    }
    if let Some(rule) = o.get("parse_rule") {
        string(rule, true)?;
        if parsed == (rule == &Value::Null) {
            return Err(ValidationError::new(
                "parse rule disagrees with parsed state",
            ));
        }
    }
    string(get(o, "parsed_unit"), true)?;
    string(field("error"), true)?;
    if (outcome == "error") != (field("error") != &Value::Null) {
        return Err(ValidationError::new("error outcome requires an error type"));
    }
    for key in ["prompt_tokens", "completion_tokens"] {
        numeric(field(key), &num(0), None, true, true)?;
    }
    numeric(field("seconds"), &num(0), None, true, false)?;
    if let Some(attempts) = o.get("attempts") {
        numeric(attempts, &num(1), None, false, true)?;
    }
    Ok(())
}

// eci_fast_check.py: def summarize(spec, observations, wall_time_s, stop_reason)
pub fn summarize(
    spec: &Value,
    observations: &Value,
    wall_time_s: &Value,
    stop_reason: &Value,
) -> EciResult<Value> {
    summary(spec, observations, wall_time_s, stop_reason, false)
}

// eci_fast_check.py: def _summarize_v1(spec, observations, wall_time_s, stop_reason)
pub fn _summarize_v1(
    spec: &Value,
    observations: &Value,
    wall_time_s: &Value,
    stop_reason: &Value,
) -> EciResult<Value> {
    summary(spec, observations, wall_time_s, stop_reason, true)
}

// eci_fast_check.py: def summarize(spec, observations, wall_time_s, stop_reason)
fn summary(
    spec: &Value,
    observations: &Value,
    wall_time_s: &Value,
    stop_reason: &Value,
    legacy: bool,
) -> EciResult<Value> {
    let rows = array(observations);
    let n = array(at(spec, "item_ids")).len();
    assert!(n != 0, "division by zero");
    let mut counts = [0usize; 5];
    let mut parsed = 0;
    let mut answer_counts = Value::object(Vec::new());
    let mut top = 0;
    let mut timeouts = 0;
    let mut truncations = 0;
    let mut retried = 0;
    let mut unknown = 0;
    for row in rows {
        let outcome = at(row, "outcome");
        if let Value::String(kind) = outcome {
            if let Some(index) = OUTCOMES.iter().position(|k| k == kind) {
                counts[index] += 1;
            }
        }
        let has_answer = at(row, "parsed").truthy();
        if legacy || outcome != &s("error") {
            unknown += usize::from(at(row, "finish_reason") == &Value::Null);
            if has_answer {
                parsed += 1;
                let answer = pytext(at(row, "answer_value"));
                let next = answer_counts.get(answer).map_or(1, |v| count(v) + 1);
                answer_counts.set(answer, num(next));
                top = top.max(next);
            }
        }
        timeouts += usize::from(at(row, "error") == &s("TimeoutError"));
        truncations += usize::from(at(row, "cut_off").truthy() && !has_answer);
        if !legacy
            && row.get("attempts").is_some_and(|v| match v {
                Value::Bool(_) => false,
                Value::Integer(_) => int(v).compare(&PyInt::from_i128(1)).is_gt(),
                Value::Float(f) => *f > 1.0,
                _ => panic!("TypeError"),
            })
        {
            retried += 1;
        }
    }
    let total = |key: &str| {
        if rows.is_empty() || rows.iter().any(|o| at(o, key) == &Value::Null) {
            Ok(Value::Null)
        } else {
            crate::python_sum::sum(rows.iter().map(|o| at(o, key)))
        }
    };
    let tokens = total("completion_tokens")?;
    let seconds = total("seconds")?;
    let rate = if !seconds.truthy() || tokens == Value::Null {
        Value::Null
    } else if matches!(seconds, Value::Integer(_)) && matches!(tokens, Value::Integer(_)) {
        Value::Float(int(&tokens).true_divide(&int(&seconds)).ok_or(
            crate::python_sum::FloatError {
                code: "OVERFLOWERROR",
                message: "integer division result too large for a float",
            },
        )?)
    } else {
        Value::Float(number(&tokens)? / number(&seconds)?)
    };
    let mut result = Value::object(vec![
        ("benchmark", at(spec, "benchmark").clone()),
        ("planned", num(n)),
        ("attempted", num(rows.len())),
        ("completed", num(counts[0] + counts[1])),
        ("correct", num(counts[0])),
        ("parsed", num(parsed)),
        ("errors", num(counts[4])),
    ]);
    if !legacy {
        result.set("retried", num(retried));
    }
    let fraction_of_parsed = |value: usize| {
        if parsed == 0 {
            Value::Null
        } else {
            Value::Float(value as f64 / parsed as f64)
        }
    };
    for (name, value) in [
        ("timeouts", num(timeouts)),
        ("truncations", num(truncations)),
        ("unknown_finish", num(unknown)),
        ("answer_counts", answer_counts),
        ("top_answer_count", num(top)),
        ("top_answer_share", fraction_of_parsed(top)),
        (
            "outcome_counts",
            Value::object(
                OUTCOMES
                    .iter()
                    .zip(counts)
                    .map(|(&k, v)| (k, num(v)))
                    .collect(),
            ),
        ),
        (
            "outcome_rates",
            Value::object(
                OUTCOMES
                    .iter()
                    .zip(counts)
                    .map(|(&k, v)| (k, Value::Float(v as f64 / n as f64)))
                    .collect(),
            ),
        ),
        ("accuracy_over_parsed_items", fraction_of_parsed(counts[0])),
        ("observations", observations.clone()),
        ("wall_time_s", wall_time_s.clone()),
        ("tokens", tokens),
        ("prompt_tokens", total("prompt_tokens")?),
        ("answer_seconds", seconds),
        ("tokens_per_s", rate),
        ("stop_reason", stop_reason.clone()),
    ] {
        result.set(name, value);
    }
    for (key, value) in pairs(&statistics(&num(counts[0]), &num(n), at(spec, "chance"))?) {
        result.set(key, value.clone());
    }
    Ok(result)
}

// eci_fast_check.py: def outcomes(bench)
pub fn outcomes(bench: &Value) -> Value {
    let mut result = Value::object(vec![]);
    for row in array(at(bench, "observations")) {
        let value = if at(row, "outcome") == &s("error") {
            Value::Null
        } else {
            at(row, "correct").clone()
        };
        result.set(pytext(at(row, "item_id")), value);
    }
    result
}

// eci_fast_check.py: def _outcomes_v1(bench)
pub fn _outcomes_v1(bench: &Value) -> Value {
    let mut result = Value::object(vec![]);
    for row in array(at(bench, "observations")) {
        let value = if matches!(at(row, "outcome"), Value::String(kind) if matches!(kind.as_str(), Some("correct") | Some("wrong")))
        {
            at(row, "correct").clone()
        } else {
            Value::Null
        };
        result.set(pytext(at(row, "item_id")), value);
    }
    result
}
