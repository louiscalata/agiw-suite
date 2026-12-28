use super::*;
use fast::values::{pytext as string, without};
use std::collections::{BTreeMap, BTreeSet};

// eci_tuning.py: def fast_record_id(row)
pub fn fast_record_id(row: &Value) -> Value {
    let id = get(row, "record_id");
    if fast::sha(id, false).is_ok() {
        id.clone()
    } else {
        Value::Null
    }
}

// eci_tuning.py: def rejection_reason(error)
fn short_reason(reason: &json::PyStr) -> bool {
    !reason.is_empty() && reason.len() <= 200 && !reason.codepoints().any(|c| c < 32)
}

// eci_tuning.py: def rejection_reason(error)
pub fn rejection_reason(error: &Error) -> json::PyStr {
    if error.fast_validation && short_reason(&error.message) {
        error.message.clone()
    } else {
        format!("invalid fast-check record ({})", error.class).into()
    }
}

// eci_tuning.py: def rejected_entry(entry)
pub fn rejected_entry(entry: &Value) -> Result<Value> {
    if fast::fields(entry, "record_id reason").is_err() {
        return Err(Error::validation(
            "rejected fast-check entry must have record_id and reason",
        ));
    }
    let id = at(entry, "record_id");
    if fast::sha(id, true).is_err() {
        return Err(Error::validation(
            "rejected fast-check record_id must be a SHA-256 digest or null",
        ));
    }
    let reason = at(entry, "reason");
    if !matches!(reason,Value::String(v) if short_reason(v)) {
        return Err(Error::validation(
            "rejected fast-check reason must be short text",
        ));
    }
    Ok(Value::object(vec![
        ("record_id", id.clone()),
        ("reason", reason.clone()),
    ]))
}

// CPython 3.13, Lib/pathlib/_local.py: def name(self)
fn path_name(path: &Path) -> json::PyStr {
    match path.components().next_back() {
        Some(std::path::Component::ParentDir) => json::PyStr::from(".."),
        Some(std::path::Component::Normal(name)) => python_str::fsdecode(name),
        _ => json::PyStr::new(),
    }
}

#[derive(Default)]
struct Dataset<'a> {
    frames: usize,
    hint: Option<&'a str>,
    runs: Vec<Value>,
    index: BTreeMap<json::PyStr, usize>,
    items: Vec<Value>,
    fast_checks: Vec<Value>,
    record_ids: BTreeSet<json::PyStr>,
    rejected: Vec<Value>,
    dates: Vec<Value>,
    timestamps: Vec<Value>,
}

impl Dataset<'_> {
    // eci_tuning.py: def add_fast(row)
    fn add_fast(&mut self, row: &Value) -> Result<()> {
        let remaining = (1000 - self.frames) / 2;
        if !crate::eci_jobs::copyable(row, remaining) {
            return Err(Error::new(
                "RecursionError",
                "maximum recursion depth exceeded",
            ));
        }
        match fast::validate_record(row) {
            Ok(record) => {
                if !self
                    .record_ids
                    .insert(string(at(record, "record_id")).to_owned())
                {
                    return Err(Error::validation("duplicate fast-check record"));
                }
                self.fast_checks.push(record.clone());
            }
            Err(error) => {
                let error = Error::from(error);
                if !matches!(
                    error.class,
                    "ValidationError" | "ValueError" | "TypeError" | "KeyError" | "AttributeError"
                ) {
                    return Err(error);
                }
                self.rejected.push(Value::object(vec![
                    ("record_id", fast_record_id(row)),
                    ("reason", Value::string(rejection_reason(&error))),
                ]));
            }
        }
        Ok(())
    }

    // eci_tuning.py: def add_run(row, run_id=None)
    fn add_run(&mut self, row: &Value, run_id: Option<json::PyStr>) -> Result<()> {
        let run = normalize_run_with_id(row, self.hint, run_id, self.frames + 1)?;
        let key = string(at(&run, "run_id"));
        if let Some(&i) = self.index.get(key) {
            if !equal(&self.runs[i], &run) {
                return Err(Error::validation(
                    json::PyStr::from("conflicting run_id: ")
                        + key
                        + "; use distinct run IDs for protocols/settings",
                ));
            }
            self.runs[i] = run;
        } else {
            self.index.insert(key.to_owned(), self.runs.len());
            self.runs.push(run);
        }
        Ok(())
    }

    // eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
    fn document(&mut self, path: &Path, data: &Value, require_normalized: bool) -> Result<()> {
        self.dates.push(text(get(data, "as_of"), "as_of", false)?);
        self.timestamps
            .push(text(get(data, "ingested_at"), "ingested_at", false)?);
        if require_normalized
            && (get(data, "schema_version") != &num(1)
                || !matches!(get(data, "runs"), Value::Array(_))
                || !matches!(get(data, "items"), Value::Array(_))
                || !matches!(data.get("fast_checks"), None | Some(Value::Array(_))))
        {
            return Err(Error::validation(
                "expected normalized dataset version 1 with collections",
            ));
        }
        validate_provenance_at(data, None, true, self.frames)?;
        if path.file_name().is_some_and(|n| n == "run_manifest.json") {
            return validate_manifest(data);
        }
        if let Some(version) = data.get("schema_version") {
            if !equal(version, &num(1)) {
                return Err(Error::validation("unsupported schema_version"));
            }
            let (Some(runs), Some(items)) = (data.get("runs"), data.get("items")) else {
                return Err(Error::validation(
                    "normalized dataset requires runs and items",
                ));
            };
            for row in iter(runs)?.iter() {
                self.add_run(row, None)?;
            }
            for row in iter(items)?.iter() {
                self.items.push(normalize_item_at(row, self.frames + 1)?);
            }
            if let Some(checks) = data.get("fast_checks") {
                for row in array(checks) {
                    self.add_fast(row)?;
                }
            }
            if let Some(prior) = data.get("rejected_fast_checks") {
                let Value::Array(entries) = prior else {
                    return Err(Error::validation(
                        "rejected_fast_checks must be a collection",
                    ));
                };
                for entry in entries {
                    self.rejected.push(rejected_entry(entry)?);
                }
            }
        } else if let Some(results) = data.get("results") {
            let parent = path.parent().map(path_name).unwrap_or_default();
            for row in iter(results)?.iter() {
                mapping(row)?;
                let model = row
                    .get("model_id")
                    .map_or_else(|| json::PyStr::from("unknown"), py_str);
                self.add_run(row, Some(parent.clone() + "::" + &model))?;
            }
        } else {
            let rows = if let Value::Array(rows) = data {
                rows.as_slice()
            } else {
                std::slice::from_ref(data)
            };
            let mut extras = Vec::new();
            for row in rows {
                if !matches!(row, Value::Object(_)) {
                    return Err(Error::validation("record must be an object"));
                }
                if row.contains_key("item_id") {
                    self.items.push(normalize_item_at(row, self.frames)?);
                } else if row.contains_key("raw_score") {
                    extra(&mut extras, path, row, self.hint)?;
                } else {
                    self.add_run(row, None)?;
                }
            }
            for (mut target, known) in extras {
                for (key, value) in pairs(&known) {
                    target.set(key, value.clone());
                }
                self.add_run(&target, None)?;
            }
        }
        Ok(())
    }

    // eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
    fn finish(mut self, require_normalized: bool, now: impl FnOnce() -> Value) -> Result<Value> {
        let mut seen = BTreeSet::new();
        for item in &self.items {
            let key = |k| string(at(item, k));
            let epoch = match at(item, "epoch") {
                Value::Null => None,
                Value::Float(v) => Some(if *v == 0.0 { 0 } else { v.to_bits() }),
                _ => unreachable!(),
            };
            let id = key("run_id");
            if !seen.insert((
                id,
                key("benchmark"),
                key("scorer_id"),
                key("item_id"),
                epoch,
            )) {
                return Err(Error::validation("duplicate item record"));
            }
            if !self.index.contains_key(id) {
                let row = without(item, &METRICS.join(" "));
                let run = normalize_run_with_id(&row, self.hint, None, self.frames)?;
                self.index.insert(id.to_owned(), self.runs.len());
                self.runs.push(run);
            }
            check_item(item, &self.runs[self.index[id]])?;
        }
        let as_of = if self.dates.windows(2).all(|d| d[0] == d[1]) {
            self.dates.pop().unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let ingested = if self.timestamps.len() == 1
            && (require_normalized || self.timestamps[0] != Value::Null)
        {
            self.timestamps.pop().unwrap()
        } else {
            now()
        };
        Ok(Value::object(vec![
            ("schema_version", num(1)),
            ("runs", Value::Array(self.runs)),
            ("items", Value::Array(self.items)),
            ("fast_checks", Value::Array(self.fast_checks)),
            ("rejected_fast_checks", Value::Array(self.rejected)),
            ("as_of", as_of),
            ("ingested_at", ingested),
        ]))
    }
}

fn extra_model(row: &Value) -> &Value {
    row.get("model_id")
        .filter(|v| v.truthy())
        .unwrap_or_else(|| get(row, "model"))
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn extra(
    extras: &mut Vec<(Value, Value)>,
    path: &Path,
    row: &Value,
    hint: Option<&str>,
) -> Result<()> {
    let component_class = comparability(row, hint)?;
    let protocol = eci_protocol(row)?;
    let model = extra_model(row);
    let key = match get(row, "run_id") {
        v if !v.truthy() => {
            let name = path_name(path);
            let stem = match name.rsplit_once(".") {
                Some((stem, suffix)) if !stem.is_empty() && !suffix.is_empty() => stem,
                _ => name,
            };
            Value::string(stem + "::" + &py_str(model))
        }
        v @ (Value::Object(_) | Value::Array(_)) => {
            return Err(Error::new(
                "TypeError",
                format!("unhashable type: '{}'", type_name(v)),
            ))
        }
        v => v.clone(),
    };
    let index = extras
        .iter()
        .position(|(target, _)| equal(get(target, "run_id"), &key))
        .unwrap_or_else(|| {
            let mut target = row.clone();
            target.set("run_id", key);
            target.set("status", s("NOT_COMPUTED"));
            target.set("components", Value::Object(Vec::new()));
            extras.push((target, Value::Object(Vec::new())));
            extras.len() - 1
        });
    let (target, known) = &mut extras[index];
    if model != extra_model(target) || row.get("model").is_some_and(|v| v.truthy() && v != model) {
        return Err(Error::validation("extra-score model conflict"));
    }
    let existing = eci_protocol(target)?;
    if existing != Value::Null && protocol != Value::Null && existing != protocol {
        return Err(Error::validation("extra-score protocol conflict"));
    }
    target.set(
        "protocol_id",
        if existing.truthy() {
            existing
        } else {
            protocol
        },
    );
    let name = text(get(row, "benchmark"), "benchmark", true)?;
    let name = string(&name);
    if at(target, "components").contains_key(name) {
        return Err(Error::validation("duplicate extra score benchmark"));
    }
    if component_class != s("unclassified") {
        let existing = comparability(target, hint)?;
        if existing != s("unclassified") && existing != component_class {
            return Err(Error::validation("extra-score comparability conflict"));
        }
        target.set("comparability_class", component_class);
    }
    let mut conditions = Value::Object(Vec::new());
    run_conditions(row, &mut conditions)?;
    let model = row
        .get("model")
        .filter(|v| v.truthy())
        .unwrap_or_else(|| get(row, "model_id"));
    conditions.set("model", text(model, "model", false)?);
    let settings = at(&conditions, "settings");
    for key in IDENTITY
        .into_iter()
        .chain(COMPARISON_IDS)
        .chain(["model"])
        .chain(SETTINGS)
    {
        let value = conditions.get(key).unwrap_or_else(|| get(settings, key));
        if key == "scorer_id" || value == &Value::Null {
            continue;
        }
        if known
            .get(key)
            .is_some_and(|previous| !equal(previous, value))
        {
            return Err(Error::validation(format!(
                "extra-score {key} conflict; use distinct run IDs"
            )));
        }
        known.set(key, value.clone());
    }
    if at(target, "components").truthy() {
        let Value::Object(fields) = target else {
            unreachable!()
        };
        fields.retain(|(key, _)| {
            !matches!(
                key.as_str(),
                Some("benchmark")
                    | Some("raw_score")
                    | Some("n")
                    | Some("n_items")
                    | Some("n_scored")
                    | Some("stderr")
            )
        });
    }
    field_mut(target, "components").set(
        name,
        Value::object(vec![
            ("score", get(row, "raw_score").clone()),
            ("status", get(row, "status").clone()),
            (
                "n",
                row.get("n_scored")
                    .unwrap_or_else(|| get(row, "n_items"))
                    .clone(),
            ),
            ("stderr", get(row, "stderr").clone()),
            ("scorer_id", get(row, "scorer_id").clone()),
        ]),
    );
    Ok(())
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
pub(super) fn field_mut<'a>(row: &'a mut Value, key: &str) -> &'a mut Value {
    let Value::Object(fields) = row else {
        unreachable!()
    };
    &mut fields.iter_mut().find(|(k, _)| k == key).unwrap().1
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn check_item(item: &Value, run: &Value) -> Result<()> {
    let conflict = |key, source| {
        let (a, b) = (at(item, key), at(source, key));
        a != &Value::Null && b != &Value::Null && !equal(a, b)
    };
    if [item, run]
        .iter()
        .all(|row| at(row, "comparability_class") != &s("unclassified"))
        && conflict("comparability_class", run)
    {
        return Err(Error::validation("item/run comparability conflict"));
    }
    if conflict("protocol_id", run) {
        return Err(Error::validation("item/run protocol conflict"));
    }
    for key in std::iter::once("model").chain(IDENTITY) {
        if conflict(key, run) {
            return Err(Error::validation(format!("item/run {key} conflict")));
        }
    }
    for key in SETTINGS {
        if conflict(key, at(run, "settings")) {
            return Err(Error::validation(format!(
                "item/run {key} conflict; use distinct run IDs"
            )));
        }
    }
    if at(item, "scorer_id") == &s("lenient_v1")
        && at(run, "comparability_class") == &s("baseline_protocol")
    {
        return Err(Error::validation("lenient item cannot join baseline run"));
    }
    Ok(())
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
pub(crate) fn utc_now() -> Value {
    let Value::String(iso) = &fast::utc_now() else {
        unreachable!()
    };
    Value::string(iso.as_str().expect("timestamp").replace("+00:00", "Z"))
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
pub fn ingest_documents(
    documents: &[(&Path, &Value)],
    hint: Option<&str>,
    require_normalized: bool,
) -> Result<Value> {
    ingest_documents_at(documents, hint, require_normalized, MODULE_FRAMES + 1)
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
pub(super) fn ingest_documents_at(
    documents: &[(&Path, &Value)],
    hint: Option<&str>,
    require_normalized: bool,
    frames: usize,
) -> Result<Value> {
    let mut data = Dataset {
        frames,
        hint,
        ..Dataset::default()
    };
    for &(path, document) in documents {
        data.document(path, document, require_normalized)?;
    }
    data.finish(require_normalized, utc_now)
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
pub fn ingest_with_clock(
    paths: &[PathBuf],
    hint: Option<&str>,
    require_normalized: bool,
    now: impl FnOnce() -> Value,
) -> Result<Value> {
    ingest_at(paths, hint, require_normalized, now, MODULE_FRAMES + 1)
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
pub(crate) fn ingest_at(
    paths: &[PathBuf],
    hint: Option<&str>,
    require_normalized: bool,
    now: impl FnOnce() -> Value,
    frames: usize,
) -> Result<Value> {
    let mut data = Dataset {
        frames,
        hint,
        ..Dataset::default()
    };
    for path in paths {
        data.document(path, &load(path)?, require_normalized)?;
    }
    data.finish(require_normalized, now)
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
pub fn ingest(paths: &[PathBuf], hint: Option<&str>, require_normalized: bool) -> Result<Value> {
    ingest_with_clock(paths, hint, require_normalized, utc_now)
}
