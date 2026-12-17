use super::*;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub struct Checkpoint {
    file: File,
    previous: String,
    supersedes: Vec<((json::PyStr, json::PyStr), Value)>,
}

impl Drop for Checkpoint {
    // eci_fast_check.py: def run_check(plan, datasets, answer, **kwargs) closing the checkpoint stream
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

// test_eci_fast_check_run_check_golden.py: def capture_run(case, config, module, path) using type(value).__name__
fn python_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Integer(_) => "int",
        Value::Float(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

// eci_fast_check.py: def checkpoint_open(path, binding, plan)
pub fn checkpoint_open(
    path: &Path,
    binding: &Value,
    plan: &Value,
) -> EciResult<(Checkpoint, Vec<Value>)> {
    let path = crate::bundle_nisi::pure_path(path);
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .read(true)
        .open(&path)
        .map_err(|e| ValidationError::io(e, &path))?;
    file.try_lock()
        .map_err(|_| ValidationError::new("checkpoint already locked by another writer"))?;
    let mut stream = Checkpoint {
        file,
        previous: digest(binding),
        supersedes: Vec::new(),
    };
    stream.file.rewind().unwrap();
    let mut contents = String::new();
    stream.file.read_to_string(&mut contents).unwrap();
    let expected: Vec<_> = array(at(plan, "benchmarks"))
        .iter()
        .flat_map(|spec| {
            array(at(spec, "item_ids"))
                .iter()
                .map(move |id| (at(spec, "benchmark"), id))
        })
        .collect();
    let mut entries: Vec<Value> = Vec::new();
    let failed = |entry: &Value| at(at(entry, "observation"), "outcome") == &s("error");
    for line in python_str::universal_newlines(&contents).split_inclusive('\n') {
        if at(at(binding, "model"), "file_sha256") == &Value::Null {
            return Err(ValidationError::new(
                "checkpoint resume requires a stable artifact file_sha256 hash",
            ));
        }
        if !line.ends_with('\n') {
            return Err(ValidationError::new(
                "incomplete checkpoint line; preserve file for recovery",
            ));
        }
        let json::Parsed::Value(entry) = json::loads(line, json::LOADS_UNIQUE) else {
            return Err(ValidationError::new("invalid checkpoint JSON"));
        };
        json_value(&entry)?;
        assert!(
            matches!(entry, Value::Object(_)),
            "AttributeError: '{}' object has no attribute 'items'",
            python_type(&entry)
        );
        fields(
            &without(&entry, "supersedes_sha256"),
            "binding benchmark observation previous_sha256 entry_sha256",
        )?;
        if canonical(at(&entry, "binding")) != canonical(binding) {
            return Err(ValidationError::new(
                "checkpoint plan/model/hardware/settings mismatch",
            ));
        }
        if at(&entry, "previous_sha256") != &s(&stream.previous)
            || at(&entry, "entry_sha256") != &s(digest(&without(&entry, "entry_sha256")))
        {
            return Err(ValidationError::new(
                "checkpoint checksum chain integrity mismatch",
            ));
        }
        stream.previous = text(at(&entry, "entry_sha256")).to_owned();
        let observation = at(&entry, "observation");
        validate_observation(observation)?;
        let key = (at(&entry, "benchmark"), at(observation, "item_id"));
        if let Some(supersedes) = entry.get("supersedes_sha256") {
            let position = entries
                .iter()
                .position(|old| at(old, "entry_sha256") == supersedes)
                .filter(|&index| expected[index] == key && entries[index..].iter().all(failed))
                .ok_or_else(|| {
                    ValidationError::new("checkpoint supersession must replace a trailing error")
                })?;
            entries[position] = entry;
        } else {
            if expected.get(entries.len()) != Some(&key) {
                return Err(ValidationError::new(
                    "checkpoint is not the frozen item prefix",
                ));
            }
            if entries.len() >= MAX_CONSECUTIVE_ERRORS
                && entries
                    .iter()
                    .rev()
                    .take(MAX_CONSECUTIVE_ERRORS)
                    .all(failed)
            {
                return Err(ValidationError::new(
                    "checkpoint continued after consecutive error stop",
                ));
            }
            entries.push(entry);
        }
    }
    while entries.last().is_some_and(failed) {
        let old = entries.pop().unwrap();
        let key = (
            pytext(at(&old, "benchmark")).to_owned(),
            pytext(at(at(&old, "observation"), "item_id")).to_owned(),
        );
        stream
            .supersedes
            .push((key, at(&old, "entry_sha256").clone()));
    }
    Ok((stream, entries))
}

// eci_fast_check.py: def checkpoint_append(stream, binding, benchmark, observation)
pub fn checkpoint_append(
    stream: &mut Checkpoint,
    binding: &Value,
    benchmark: &Value,
    observation: &Value,
) {
    let mut entry = Value::object(vec![
        ("binding", binding.clone()),
        ("benchmark", benchmark.clone()),
        ("observation", observation.clone()),
        ("previous_sha256", s(&stream.previous)),
    ]);
    let key = (
        pytext(benchmark).to_owned(),
        pytext(at(observation, "item_id")).to_owned(),
    );
    if let Some(index) = stream.supersedes.iter().position(|(old, _)| old == &key) {
        let (_, hash) = stream.supersedes.remove(index);
        entry.set("supersedes_sha256", hash);
    }
    let hash = digest(&entry);
    entry.set("entry_sha256", s(&hash));
    writeln!(stream.file, "{}", canonical(&entry)).expect("OSError");
    stream.file.flush().unwrap();
    stream.file.sync_all().unwrap();
    stream.previous = hash;
}

#[derive(Clone, Copy, Debug)]
pub enum AdapterSignature {
    Legacy,
    Benchmark,
    Spec,
    Context,
    Incompatible,
    Uninspectable,
}

#[derive(Debug)]
pub enum AdapterError {
    Validation(ValidationError),
    Exception {
        name: String,
        attributes: Value,
        partial: Option<Value>,
    },
}

pub type AdapterResult = Result<Value, AdapterError>;
pub type AdapterCallback<'a> = dyn FnMut(&mut [Value], Value) -> AdapterResult + 'a;

pub struct Adapter<'a> {
    pub signature: AdapterSignature,
    pub callback: &'a mut AdapterCallback<'a>,
}

// eci_fast_check.py: def adapter_call(callback, args, spec)
pub fn adapter_call(adapter: &mut Adapter<'_>, args: &mut [Value], spec: &Value) -> AdapterResult {
    let mut context = Value::Object(Vec::new());
    match adapter.signature {
        AdapterSignature::Uninspectable => {
            return Err(AdapterError::Validation(ValidationError::new(
                "adapter callback must expose an inspectable signature",
            )))
        }
        AdapterSignature::Incompatible => {
            return Err(AdapterError::Exception {
                name: "TypeError".to_owned(),
                attributes: Value::Null,
                partial: None,
            })
        }
        _ => {}
    }
    if matches!(
        adapter.signature,
        AdapterSignature::Context | AdapterSignature::Benchmark
    ) {
        context.set("benchmark", at(spec, "benchmark").clone());
    }
    if matches!(
        adapter.signature,
        AdapterSignature::Context | AdapterSignature::Spec
    ) {
        context.set("spec", spec.clone());
    }
    (adapter.callback)(args, context)
}

pub enum RunEvent<'a> {
    Provenance(&'a Value),
    CheckpointOpen(&'a Value, &'a Value),
    CheckpointPrior(&'a [Value], &'a [((json::PyStr, json::PyStr), Value)]),
    CheckpointAppend(&'a Value, &'a Value, &'a Value),
    Answered(&'a mut Value, &'a mut Value),
}

pub struct RunCallbacks<'a> {
    pub answer: Adapter<'a>,
    pub score: Option<Adapter<'a>>,
    pub clock: Option<&'a mut dyn FnMut() -> Value>,
    pub checkpoint: Option<&'a Path>,
}

// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
pub(crate) fn utc_now() -> Value {
    let epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let date = crate::civil_time::from_unix_seconds(epoch.as_secs() as i64).iso();
    let micros = epoch.subsec_micros();
    let mut stamp = date.trim_end_matches('Z').to_owned();
    if micros != 0 {
        stamp.push_str(&format!(".{micros:06}"));
    }
    stamp.push_str("+00:00");
    Value::string(stamp)
}

// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
fn elapsed(now: &Value, start: &Value) -> EciResult<Value> {
    if matches!((now, start), (Value::Integer(_), Value::Integer(_))) {
        let delta = int(now).sub(&int(start));
        Ok(if delta.is_negative() {
            num(0)
        } else {
            Value::Integer(delta.lexeme())
        })
    } else {
        let delta = number(now)? - number(start)?;
        Ok(if delta > 0.0 {
            Value::Float(delta)
        } else {
            num(0)
        })
    }
}

// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
fn measurements(observation: &mut Value, supplied: &Value) -> bool {
    let mut valid = true;
    for key in ["prompt_tokens", "completion_tokens", "seconds"] {
        let value = get(supplied, key);
        if numeric(value, &num(0), None, true, key != "seconds").is_err() {
            valid = false;
        } else if value != &Value::Null {
            observation.set(key, value.clone());
        }
    }
    valid
}

// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
fn truncate(observation: &mut Value) {
    if at(observation, "cut_off") == &Value::Bool(true)
        && at(observation, "parsed") == &Value::Bool(false)
    {
        observation.set("outcome", s("truncated_empty"));
        observation.set("correct", Value::Bool(false));
        observation.set("error", Value::Null);
    }
}

// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
fn supplied_observation(observation: &mut Value, supplied: &Value) -> EciResult<()> {
    if !matches!(supplied, Value::Object(_)) {
        return Err(ValidationError::new(
            "adapter must supply classified outcome evidence",
        ));
    }
    let required = "outcome parsed finish_reason cut_off answer_value prompt_tokens completion_tokens seconds error";
    if !measurements(observation, supplied)
        || fields(
            &without(supplied, "prediction parse_rule parsed_unit attempts"),
            required,
        )
        .is_err()
    {
        return Err(ValidationError::new(
            "invalid adapter evidence fields or measurements",
        ));
    }
    for key in [
        "outcome",
        "parsed",
        "finish_reason",
        "cut_off",
        "answer_value",
        "error",
        "parse_rule",
        "parsed_unit",
        "attempts",
    ] {
        if let Some(value) = supplied.get(key) {
            observation.set(key, value.clone());
        }
    }
    observation.set(
        "correct",
        Value::Bool(at(supplied, "outcome") == &s("correct")),
    );
    truncate(observation);
    validate_observation(observation)
}

// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
fn observe(
    spec: &mut Value,
    row: &Value,
    answer: &mut Adapter<'_>,
    score: &mut Option<Adapter<'_>>,
    clock: &mut dyn FnMut() -> Value,
    after_answer: impl FnOnce(&mut Value) -> EciResult<()>,
) -> EciResult<Value> {
    let mut observation = Value::object(vec![
        ("item_id", at(row, "id").clone()),
        ("outcome", s("error")),
        ("correct", Value::Bool(false)),
        ("parsed", Value::Bool(false)),
        ("finish_reason", Value::Null),
        ("cut_off", Value::Bool(false)),
        ("answer_value", Value::Null),
        ("prompt_tokens", Value::Null),
        ("completion_tokens", Value::Null),
        ("seconds", Value::Null),
        ("error", Value::Null),
        ("attempts", num(1)),
    ]);
    let call_start = clock();
    let mut args = [row.clone()];
    let supplied = adapter_call(answer, &mut args, spec);
    after_answer(spec)?;
    let result = supplied.and_then(|supplied| {
        supplied_observation(&mut observation, &supplied).map_err(AdapterError::Validation)?;
        if let Some(check) = score {
            if matches!(text(at(&observation, "outcome")), "correct" | "wrong") {
                let checked = adapter_call(
                    check,
                    &mut [get(&supplied, "prediction").clone(), args[0].clone()],
                    spec,
                )?;
                if &checked != at(&observation, "correct") {
                    return Err(AdapterError::Validation(ValidationError::new(
                        "scorer disagrees with adapter outcome",
                    )));
                }
            }
        }
        Ok(())
    });
    match result {
        Ok(()) => {}
        Err(AdapterError::Validation(error)) => return Err(error),
        Err(AdapterError::Exception {
            name,
            attributes,
            partial,
        }) => {
            if let Some(partial) = partial {
                measurements(&mut observation, &partial);
                if let Some(value @ Value::Bool(_)) = partial.get("parsed") {
                    observation.set("parsed", value.clone());
                }
                if let Some(Value::String(reason)) = partial.get("finish_reason") {
                    if !reason.strip().is_empty() {
                        observation.set("finish_reason", s(reason));
                    }
                }
                for key in ["cut_off", "answer_value"] {
                    if let Some(value) = partial.get(key) {
                        observation.set(key, value.clone());
                    }
                }
            }
            observation.set("outcome", s("error"));
            observation.set("correct", Value::Bool(false));
            observation.set("error", Value::string(name));
            let attempts = attributes
                .get("attempts")
                .cloned()
                .unwrap_or_else(|| num(1));
            numeric(&attempts, &num(1), None, false, true)?;
            observation.set("attempts", attempts);
            measurements(&mut observation, &attributes);
            if at(&observation, "seconds") == &Value::Null {
                observation.set("seconds", elapsed(&clock(), &call_start)?);
            }
        }
    }
    truncate(&mut observation);
    validate_observation(&observation)?;
    Ok(observation)
}

// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
pub fn run_check(
    plan: &Value,
    datasets: &Value,
    options: &Value,
    callbacks: RunCallbacks<'_>,
) -> EciResult<Value> {
    run_check_with(plan, datasets, options, callbacks, |_| Ok(()))
}

// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
pub fn run_check_with(
    plan: &Value,
    datasets: &Value,
    options: &Value,
    mut callbacks: RunCallbacks<'_>,
    mut event: impl FnMut(RunEvent<'_>) -> EciResult<()>,
) -> EciResult<Value> {
    validate_plan(plan)?;
    let model = at(options, "model");
    let hardware = at(options, "hardware");
    let settings = at(options, "runtime_settings");
    let pre = at(options, "pre");
    let journal = get(options, "journal");
    let alpha = options.get("alpha").cloned().unwrap_or_else(|| s("0.05"));
    let provenance = get(options, "provenance");
    identity(model, hardware, settings)?;
    string(journal, true)?;
    significance(&alpha)?;
    if provenance != &Value::Null {
        if !matches!(provenance, Value::Object(_)) {
            return Err(ValidationError::new("provenance must be an object"));
        }
        event(RunEvent::Provenance(provenance))?;
        json_value(provenance)?;
    }
    let post = options
        .get("post_options")
        .filter(|value| value.truthy())
        .cloned()
        .unwrap_or_else(|| Value::Object(Vec::new()));
    if post.contains_key("alpha")
        || matches!(&post, Value::String(value) if value.contains("alpha"))
        || matches!(&post, Value::Array(values) if values.contains(&s("alpha")))
    {
        return Err(ValidationError::new(
            "post alpha is bound to the record alpha",
        ));
    }
    if !matches!(post, Value::Object(_) | Value::Array(_) | Value::String(_)) {
        panic!(
            "TypeError: argument of type '{}' is not iterable",
            python_type(&post)
        );
    }
    for (key, _) in pairs(&post) {
        assert!(
            key == "advisory" || STANDARD_POST.iter().any(|(name, _)| name == key),
            "TypeError: post_check() got an unexpected keyword argument '{}'",
            crate::python_str::fs_text(key, None)
        );
    }
    let admit = |evidence: &Value| post_check(evidence, &post, &alpha, get(&post, "advisory"));
    admit(&Value::Array(Vec::new()))?;
    let budget = at(plan, "wall_budget_s");
    let rebuilt = make_plan(
        datasets,
        at(plan, "items_per_benchmark"),
        at(plan, "plan_version"),
        budget,
    )?;
    if canonical(&rebuilt) != canonical(plan) {
        return Err(ValidationError::new(
            "dataset or selection disagrees with frozen plan",
        ));
    }
    assert!(
        matches!(pre, Value::Object(_)),
        "TypeError: '{}' object is not subscriptable",
        python_type(pre)
    );
    let inputs = at(pre, "inputs");
    let advisory = at(pre, "advisory");
    let required = ["file_size_bytes", "quantization", "available_memory_bytes"];
    assert!(
        pairs(inputs).iter().all(|(key, _)| key == "safety_margin"
            || key.as_str().is_some_and(|k| required.contains(&k)))
            && required.iter().all(|key| inputs.contains_key(key)),
        "TypeError"
    );
    let recomputed = pre_check(inputs, advisory)?;
    if json_value(pre).is_err()
        || canonical(pre) != canonical(&recomputed)
        || ["file_size_bytes", "quantization"]
            .iter()
            .any(|key| at(inputs, key) != at(model, key))
    {
        return Err(ValidationError::new(
            "pre decision or model inputs disagree",
        ));
    }
    let authorized =
        fit_gate(model, pre, provenance)? == "already_loaded" || at(pre, "decision") == &s("CHECK");
    let available = at(inputs, "available_memory_bytes");
    let memory = get(hardware, "memory_bytes");
    if available != &Value::Null
        && memory != &Value::Null
        && int(available).compare(&int(memory)).is_gt()
    {
        return Err(ValidationError::new(
            "available memory exceeds hardware memory",
        ));
    }
    let baseline = get(options, "baseline");
    let baseline = if baseline == &Value::Null {
        Value::Null
    } else {
        validate_record(baseline)?;
        if [
            ("plan", plan),
            ("hardware", hardware),
            ("runtime_settings", settings),
        ]
        .iter()
        .any(|(key, value)| canonical(at(baseline, key)) != canonical(value))
        {
            return Err(ValidationError::new(
                "baseline plan, hardware or settings mismatch",
            ));
        }
        baseline_snapshot(baseline)
    };
    let stamp = options
        .get("created_at")
        .filter(|value| value.truthy())
        .cloned()
        .unwrap_or_else(utc_now);
    timestamp(&stamp)?;
    let mut record = Value::object(vec![
        ("kind", s("agiw_fast_check")),
        ("schema_version", num(SCHEMA_VERSION)),
        ("protocol_id", s(PROTOCOL)),
        ("model", model.clone()),
        ("hardware", hardware.clone()),
        ("runtime_settings", settings.clone()),
        ("plan", plan.clone()),
        ("created_at", stamp),
        ("pre", pre.clone()),
        ("journal", journal.clone()),
        ("baseline", baseline.clone()),
        ("alpha", alpha.clone()),
        ("benchmarks", Value::Array(Vec::new())),
    ]);
    let mut binding = Value::object(vec![
        ("plan_id", at(plan, "plan_id").clone()),
        ("model", model.clone()),
        ("hardware", hardware.clone()),
        ("runtime_settings", settings.clone()),
    ]);
    if provenance != &Value::Null {
        record.set("provenance", provenance.clone());
        binding.set("provenance", provenance.clone());
    }
    let (mut stream, prior) = if let Some(path) = callbacks.checkpoint {
        event(RunEvent::CheckpointOpen(&binding, plan))?;
        let (stream, prior) = match checkpoint_open(path, &binding, plan) {
            Err(e) if e.code() == "FILENOTFOUNDERROR" => panic!("OSError: {e}"),
            other => other?,
        };
        event(RunEvent::CheckpointPrior(&prior, &stream.supersedes))?;
        if (!prior.is_empty() || !stream.supersedes.is_empty()) && !authorized {
            return Err(ValidationError::new(
                "checkpoint observations conflict with pre gate",
            ));
        }
        (Some(stream), prior)
    } else {
        (None, Vec::new())
    };
    let epoch = Instant::now();
    let mut monotonic = move || Value::Float(epoch.elapsed().as_secs_f64());
    let clock = callbacks.clock.unwrap_or(&mut monotonic);
    let start = clock();
    let mut consecutive_errors = 0;
    let mut benchmarks = Vec::new();
    for spec in array(at(plan, "benchmarks")) {
        let begin = clock();
        let benchmark = at(spec, "benchmark");
        let rows: BTreeMap<_, _> = array(at(at(datasets, pytext(benchmark)), "items"))
            .iter()
            .map(|row| (pytext(at(row, "id")), row))
            .collect();
        let mut observations: Vec<_> = prior
            .iter()
            .filter(|entry| at(entry, "benchmark") == benchmark)
            .map(|entry| at(entry, "observation").clone())
            .collect();
        let mut live_spec = spec.clone();
        let mut stop = "complete";
        for id in &array(at(spec, "item_ids"))[observations.len()..] {
            if !authorized {
                stop = "pre";
                break;
            }
            if consecutive_errors >= MAX_CONSECUTIVE_ERRORS {
                stop = "errors";
                break;
            }
            if budget != &Value::Null
                && try_frac(&clock())?
                    .sub(&try_frac(&start)?)
                    .compare(&frac(budget))
                    .is_ge()
            {
                stop = "budget";
                break;
            }
            let observation = observe(
                &mut live_spec,
                rows[pytext(id)],
                &mut callbacks.answer,
                &mut callbacks.score,
                clock,
                |spec| event(RunEvent::Answered(spec, &mut binding)),
            )?;
            if let Some(stream) = stream.as_mut() {
                let benchmark = at(&live_spec, "benchmark");
                event(RunEvent::CheckpointAppend(
                    &binding,
                    benchmark,
                    &observation,
                ))?;
                checkpoint_append(stream, &binding, benchmark, &observation);
            }
            consecutive_errors = if at(&observation, "outcome") == &s("error") {
                consecutive_errors + 1
            } else {
                0
            };
            observations.push(observation);
        }
        benchmarks.push(summarize(
            &live_spec,
            &Value::Array(observations),
            &elapsed(&clock(), &begin)?,
            &s(stop),
        )?);
    }
    record.set("benchmarks", Value::Array(benchmarks));
    record.set("wall_time_s", elapsed(&clock(), &start)?);
    drop(stream);
    record.set("comparison", comparisons(&record, &baseline, &alpha, &[])?);
    record.set("post", admit(&post_inputs(&record))?);
    record.set("record_id", s(digest(&record)));
    validate_record(&record)?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(std::path::PathBuf);

    impl Drop for Scratch {
        // test_eci_fast_check_run_check_golden.py: def replay_case(case, module=f)
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    #[should_panic(expected = "OSError")]
    // eci_fast_check.py: def checkpoint_append(stream, binding, benchmark, observation)
    fn checkpoint_append_failure() {
        let path = crate::checkout::fixture::root()
            .join("test_support/eci_fast_check_run_check_golden/cases.json");
        let data = std::fs::read_to_string(path).unwrap();
        let json::Parsed::Value(corpus) = json::loads(&data, json::LOADS_UNIQUE) else {
            panic!("invalid corpus")
        };
        let case = array(at(&corpus, "cases"))
            .iter()
            .find(|case| text(at(case, "name")) == "checkpoint_append_failure")
            .unwrap();
        let receipt = &array(at(case, "expected"))[0];
        let event = array(array(at(receipt, "events")).last().unwrap());
        assert_eq!(event[0], s("checkpoint_append"));
        assert_eq!(at(at(receipt, "exception"), "type"), &s("OSError"));
        let path = std::env::temp_dir().join(format!("eci-append-{}.jsonl", std::process::id()));
        drop(File::create_new(&path).unwrap());
        let scratch = Scratch(path);
        let mut stream = Checkpoint {
            file: File::open(&scratch.0).unwrap(),
            previous: digest(&event[1]),
            supersedes: Vec::new(),
        };
        checkpoint_append(&mut stream, &event[1], &event[2], &event[3]);
    }
}
