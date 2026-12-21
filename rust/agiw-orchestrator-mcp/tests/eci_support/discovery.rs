use super::*;

struct Discovery {
    model: Value,
    hardware: Value,
    available: Value,
    ctx: Value,
    facts: Value,
    backend_version: Value,
    unrecognized_available_memory: bool,
    props: Value,
    meta_ctx: Value,
    advertised: usize,
}

// eci_fast_check_adapter.py: def positive_int(value)
fn positive_int(value: &Value) -> Option<&Value> {
    matches!(value, Value::Integer(v) if !v.starts_with('-') && v != "0").then_some(value)
}

// eci_fast_check_adapter.py: def source_hardware(source)
fn source_hardware(source: &Value) -> GateResult<&Value> {
    match source.get("hardware") {
        None => Ok(const { &Value::Null }),
        Some(hardware @ Value::Object(_)) => Ok(hardware),
        _ => Err(response("invalid hardware metadata")),
    }
}

// eci_fast_check_adapter.py: def agreed_memory(sources, key, low)
fn agreed_memory(sources: &[&Value], key: &str, low: usize) -> GateResult<Value> {
    let mut readings = std::collections::BTreeSet::new();
    for source in sources {
        match get(source, key) {
            Value::Null => {}
            Value::Integer(v) if !v.starts_with('-') && (low == 0 || v != "0") => {
                readings.insert(v);
            }
            _ => return Err(response("invalid server-reported memory")),
        }
    }
    if readings.len() > 1 {
        return Err(response("conflicting server-reported memory"));
    }
    Ok(readings
        .pop_first()
        .cloned()
        .map_or(Value::Null, Value::Integer))
}

// eci_fast_check_adapter.py: def reports_available_memory(*documents)
fn reports_available_memory(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            get(value, "available_memory_bytes") != &Value::Null
                || fields.iter().any(|(_, v)| reports_available_memory(v))
        }
        Value::Array(items) => items.iter().any(reports_available_memory),
        _ => false,
    }
}

// eci_fast_check_adapter.py: def safe_text(value)
fn fixture_text(value: &Value) -> Value {
    let Value::String(label) = value else {
        return Value::Null;
    };
    assert!(!label.is_empty() && label.len() <= 128);
    assert!(label
        .as_str()
        .unwrap()
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')));
    value.clone()
}

// eci_fast_check_adapter.py: def first_reported(sources, key)
fn first_reported(sources: &[&Value], key: &str) -> Value {
    sources
        .iter()
        .map(|source| get(source, key))
        .find(|v| **v != Value::Null)
        .map_or(Value::Null, fixture_text)
}

// eci_fast_check_adapter.py: def discover(self)
fn discover(replay: &mut Replay<'_>) -> GateResult<Discovery> {
    let props = replay.request("/props", false)?;
    let models = replay.request("/v1/models", false)?;
    let mut sources = Vec::new();
    let mut advertised = 0;
    let meta = if models == Value::Null {
        if get(get(&props, "model"), "id") != &s(MODEL) {
            return Err(response("server did not advertise the requested model"));
        }
        &Value::Null
    } else {
        let Value::Array(entries) = get(&models, "data") else {
            return Err(response("invalid model listing"));
        };
        advertised = entries.len();
        let mut selected = entries.iter().filter(|item| get(item, "id") == &s(MODEL));
        let (Some(entry), None) = (selected.next(), selected.next()) else {
            return Err(response("requested model is not uniquely advertised"));
        };
        sources.push(s("/v1/models"));
        get(entry, "meta")
    };
    if props != Value::Null {
        sources.push(s("/props"));
    }
    if let Some(declared @ Value::Object(_)) = props.get("model") {
        if get(declared, "id") != &Value::Null && at(declared, "id") != &s(MODEL) {
            return Err(response("props model disagrees with requested model"));
        }
        assert!(pairs(declared).iter().all(|(key, _)| key == "id"));
    }
    let hash = meta
        .get("sha256")
        .unwrap_or_else(|| get(meta, "file_sha256"));
    sha(hash, true).map_err(|_| response("invalid advertised artifact hash"))?;
    let size = positive_int(
        meta.get("file_size_bytes")
            .unwrap_or_else(|| get(meta, "size")),
    )
    .cloned()
    .unwrap_or(Value::Null);
    let quantization = quantization_name(
        meta.get("quantization")
            .unwrap_or_else(|| get(meta, "ftype")),
    );
    let model = Value::object(vec![
        ("name", s(MODEL)),
        ("file_sha256", hash.clone()),
        ("quantization", quantization),
        ("file_size_bytes", Value::Null),
    ]);
    let hardware = [source_hardware(&props)?, source_hardware(meta)?];
    let fact = |key| props.get(key).unwrap_or_else(|| get(meta, key));
    let backend_version = match fact("build_info") {
        build @ Value::Object(_) => fixture_text(get(build, "version")),
        build => fixture_text(build),
    };
    let ctx = positive_int(get(fact("default_generation_settings"), "n_ctx"))
        .or_else(|| positive_int(fact("n_ctx")))
        .cloned()
        .unwrap_or(Value::Null);
    let memory = agreed_memory(&hardware, "memory_bytes", 1)?;
    let available = agreed_memory(&hardware, "available_memory_bytes", 0)?;
    Ok(Discovery {
        model,
        hardware: Value::object(vec![
            ("machine_label", Value::Null),
            ("cpu", first_reported(&hardware, "cpu")),
            ("gpu", first_reported(&hardware, "gpu")),
            (
                "memory",
                if memory == Value::Null {
                    Value::Null
                } else {
                    Value::object(vec![("bytes", memory.clone())])
                },
            ),
            ("memory_bytes", memory),
            ("runtime_build_id", backend_version.clone()),
        ]),
        unrecognized_available_memory: available == Value::Null
            && (reports_available_memory(&props) || reports_available_memory(&models)),
        available,
        ctx,
        facts: Value::object(vec![
            ("metadata_sources", Value::Array(sources)),
            ("model_id", s(MODEL)),
            ("interface", s("openai-compatible")),
            ("server_reported_size_bytes", size),
        ]),
        backend_version,
        props,
        meta_ctx: get(meta, "n_ctx").clone(),
        advertised,
    })
}

// eci_fast_check_adapter.py: def loaded_evidence(self)
fn loaded_evidence(replay: &mut Replay<'_>, discovery: &Discovery) -> GateResult<Value> {
    let props = &discovery.props;
    if props
        .get("is_sleeping")
        .is_some_and(|v| v != &Value::Bool(false))
    {
        return Err(response(
            "lane is sleeping or reports an unknown sleep state",
        ));
    }
    let source = if get(props, "model_alias") != &Value::Null {
        if at(props, "model_alias") != &s(MODEL) {
            return Err(response("served model differs from the requested model"));
        }
        "/props model_alias"
    } else if get(get(props, "model"), "id") == &s(MODEL) {
        "/props model.id"
    } else {
        return Err(response("server does not name the served model in /props"));
    };
    if discovery.advertised != 1 {
        return Err(response(
            "already loaded needs exactly one advertised model in /v1/models",
        ));
    }
    let contexts = [
        get(get(props, "default_generation_settings"), "n_ctx"),
        &discovery.meta_ctx,
        &discovery.ctx,
    ];
    if contexts.iter().any(|v| positive_int(v).is_none()) {
        return Err(response(
            "already loaded needs the context size from /props and the model metadata",
        ));
    }
    if contexts.iter().any(|&v| v != &discovery.ctx) {
        return Err(response("server context sizes disagree"));
    }
    let slots = replay.request("/slots", true)?;
    if !slots.truthy() {
        return Err(response("already loaded needs slot state from /slots"));
    }
    let items = array(&slots);
    if items
        .iter()
        .any(|slot| !matches!(get(slot, "is_processing"), Value::Bool(_)))
    {
        return Err(response("slot state is unknown"));
    }
    if get(props, "total_slots") != &num(items.len()) {
        return Err(response(
            "slot count is missing from /props or disagrees with /slots",
        ));
    }
    if items.iter().any(|slot| at(slot, "is_processing").truthy()) {
        return Err(response("lane is busy: a slot is processing"));
    }
    if reports_available_memory(&slots) {
        return Err(response(
            "server reports available memory outside the recognized hardware facts",
        ));
    }
    let mut sources = array(at(&discovery.facts, "metadata_sources")).to_vec();
    sources.push(s("/slots"));
    sources.sort_by(|a, b| text(a).cmp(text(b)));
    Ok(Value::object(vec![
        ("statement", s(ALREADY_LOADED_STATEMENT)),
        ("served_model", s(MODEL)),
        ("served_model_source", s(source)),
        ("advertised_models", num(discovery.advertised)),
        ("n_ctx", discovery.ctx.clone()),
        ("total_slots", num(items.len())),
        ("slots_idle", Value::Bool(true)),
        ("is_sleeping", get(props, "is_sleeping").clone()),
        ("evidence_sources", Value::Array(sources)),
    ]))
}

// eci_fast_check_adapter.py: def quantization_name(value)
fn quantization_name(value: &Value) -> Value {
    match &fixture_text(value) {
        Value::String(v) => {
            Value::string(v.as_str().unwrap().to_ascii_uppercase().replace('-', "_"))
        }
        _ => Value::Null,
    }
}

// eci_fast_check_adapter.py: def reference(row, benchmark)
fn check_choice_rows(datasets: &Value) -> EciResult<()> {
    for (_, source) in pairs(datasets) {
        assert!(!source.contains_key("demonstrations"));
        for row in array(at(source, "items")) {
            string(get(row, "question"), false)?;
            let answer = get(row, "answer");
            string(answer, false)?;
            let choices = array(at(row, "choices"));
            if !(2..=26).contains(&choices.len()) {
                return Err(ValidationError::new("choices must contain 2 to 26 options"));
            }
            for choice in choices {
                string(choice, false)?;
            }
            if !matches!(text(answer).as_bytes(), [c] if (b'A'..b'A' + choices.len() as u8).contains(c))
            {
                return Err(ValidationError::new(
                    "reference answer must be a choice label",
                ));
            }
        }
    }
    Ok(())
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **kwargs)
fn apply_facts(facts: &mut Value, updates: &[(&str, &Value)], mismatch: &str) -> EciResult<Value> {
    let mut supplied = Vec::new();
    for &(key, value) in updates {
        if value != &Value::Null {
            if at(facts, key) != &Value::Null && at(facts, key) != value {
                return Err(ValidationError::new(mismatch));
            }
            supplied.push(key);
            facts.set(key, value.clone());
        }
    }
    supplied.sort_unstable();
    Ok(Value::Array(supplied.into_iter().map(s).collect()))
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **kwargs)
pub(super) fn gate_inputs(
    replay: &mut Replay<'_>,
    datasets: &Value,
    kwargs: &Value,
) -> GateResult<Value> {
    let Value::Bool(already_loaded) = at(kwargs, "already_loaded") else {
        return Err(ValidationError::new("already_loaded must be a boolean").into());
    };
    let stated_available = get(kwargs, "available_memory_bytes");
    let memory = get(kwargs, "memory_bytes");
    numeric(stated_available, &num(0), None, true, true)?;
    numeric(memory, &num(1), None, true, true)?;
    let plan = make_plan(
        datasets,
        kwargs.get("count").unwrap_or(&num(200)),
        &s(PLAN_VERSION),
        get(kwargs, "wall_budget_s"),
    )?;
    check_choice_rows(datasets)?;
    let discovery = discover(replay);
    replay.stage(
        "discover",
        discovery
            .as_ref()
            .map(|d| Value::Array(vec![d.model.clone(), d.hardware.clone()])),
    );
    let discovery = discovery?;
    let mut model = discovery.model.clone();
    let mut hardware = discovery.hardware.clone();
    let size = get(kwargs, "file_size_bytes");
    let quantization = quantization_name(get(kwargs, "quantization"));
    if get(kwargs, "quantization") != &Value::Null && quantization == Value::Null {
        return Err(ValidationError::new("quantization must be a short public descriptor").into());
    }
    let supplied = apply_facts(
        &mut model,
        &[
            ("file_sha256", get(kwargs, "model_sha256")),
            ("file_size_bytes", size),
            ("quantization", &quantization),
        ],
        "explicit model fact disagrees with server",
    )?;
    let memory_object = if memory == &Value::Null {
        Value::Null
    } else {
        Value::object(vec![("bytes", memory.clone())])
    };
    let hardware_facts = [
        ("machine_label", get(kwargs, "machine_label")),
        ("cpu", get(kwargs, "cpu")),
        ("gpu", get(kwargs, "gpu")),
        ("memory", &memory_object),
        ("runtime_build_id", get(kwargs, "runtime_build_id")),
    ];
    for (key, value) in hardware_facts {
        if key != "memory" && &fixture_text(value) != value {
            return Err(
                ValidationError::new("hardware facts must be short public descriptors").into(),
            );
        }
    }
    let supplied_hardware = apply_facts(
        &mut hardware,
        &hardware_facts,
        "explicit hardware fact disagrees with server",
    )?;
    if memory != &Value::Null {
        hardware.set("memory_bytes", memory.clone());
    }
    if at(&model, "file_sha256") == &Value::Null {
        return Err(ValidationError::new(
            "resumable checks require a server artifact SHA-256 or --model-sha256",
        )
        .into());
    }
    sha(at(&model, "file_sha256"), false)?;
    let available = if stated_available == &Value::Null {
        &discovery.available
    } else {
        stated_available
    };
    let server_has = |key| at(&discovery.model, key) != &Value::Null;
    let loaded = if *already_loaded {
        if available != &Value::Null {
            return Err(ValidationError::new(
                "available memory is known; use the fit gate, not already loaded",
            )
            .into());
        }
        if discovery.unrecognized_available_memory {
            return Err(ValidationError::new("server reports available memory outside the recognized hardware facts; already loaded is refused").into());
        }
        if size == &Value::Null {
            return Err(
                ValidationError::new("already loaded needs the operator-stated file size").into(),
            );
        }
        if at(&model, "quantization") == &Value::Null {
            return Err(ValidationError::new("already loaded needs a known quantization").into());
        }
        let proof = loaded_evidence(replay, &discovery);
        replay.stage("loaded_evidence", proof.as_ref().cloned());
        let mut proof = proof?;
        proof.set("file_size_bytes", size.clone());
        proof.set("file_size_source", s("operator-stated"));
        for key in ["file_sha256", "quantization"] {
            proof.set(
                format!("{key}_source"),
                s(if server_has(key) {
                    "server-reported"
                } else {
                    "operator-stated"
                }),
            );
        }
        Some(proof)
    } else {
        None
    };
    let mut inputs = subset(&model, "file_size_bytes quantization");
    inputs.set("available_memory_bytes", available.clone());
    let pre = pre_check(&inputs, &Value::Null)?;
    if at(&pre, "decision") != &s("CHECK") && loaded.is_none() {
        return Err(ValidationError::new(
            "fit gate requires known model size, quantization and sufficient available memory",
        )
        .into());
    }
    let settings = replay.settings(&discovery.ctx, &discovery.backend_version);
    let server_size = at(&discovery.facts, "server_reported_size_bytes");
    let endpoint = Value::object(vec![("port", num(1)), ("prefix", s("/v1"))]);
    let mut provenance = Value::object(vec![
        ("declared_file_size_bytes", size.clone()),
        ("server_reported_size_bytes", server_size.clone()),
        (
            "size_match",
            s(if size != &Value::Null && size == server_size {
                "equal"
            } else {
                "unverified"
            }),
        ),
        ("server_facts", discovery.facts),
        ("endpoint_sha256", s(digest(&endpoint))),
        ("explicit_model_facts", supplied),
        ("explicit_hardware_facts", supplied_hardware),
        (
            "available_memory_source",
            s(if loaded.is_some() {
                "unknown"
            } else if stated_available != &Value::Null {
                "explicit"
            } else {
                "server-reported"
            }),
        ),
        (
            "hardware_attestation",
            s("server-reported or caller-supplied; not independently attested"),
        ),
        (
            "hash_attestation",
            s(if server_has("file_sha256") {
                "server-reported; unverified"
            } else {
                "caller-supplied; unverified"
            }),
        ),
        ("pre_inputs", at(&pre, "inputs").clone()),
    ]);
    if let Some(proof) = loaded {
        provenance.set("fit_gate", s("already_loaded"));
        provenance.set("already_loaded", proof);
    }
    identity(&model, &hardware, &settings)?;
    Ok(Value::object(vec![
        ("plan", plan),
        ("datasets", datasets.clone()),
        ("model", model),
        ("hardware", hardware),
        ("runtime_settings", settings),
        ("pre", pre),
        ("provenance", provenance),
    ]))
}
