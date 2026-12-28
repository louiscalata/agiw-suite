use crate::eci_fast_check::{self as fast, values::*};
use crate::fleet_state::equal;
use crate::json::{self, Value};
use crate::py_int::PyInt;
use crate::{bundle_nisi::pure_path, eci_tuning, python_str, urandom};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use Value::{Array, Bool, Float, Integer, Null, Object, String as Text};

mod interrupt;
mod scoring;
mod transport;
pub use scoring::*;
pub use transport::{Loopback, Transport};

// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
pub(crate) fn within_depth(raw: &[u8], max: usize) -> bool {
    let mut depth = 0_usize;
    let mut quoted = false;
    let mut bytes = raw.iter();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' if quoted => {
                bytes.next();
            }
            b'"' => quoted = !quoted,
            b'{' | b'[' if !quoted => {
                depth += 1;
                if depth > max {
                    return false;
                }
            }
            b'}' | b']' if !quoted && depth == 0 => return false,
            b'}' | b']' if !quoted => depth -= 1,
            _ => {}
        }
    }
    depth == 0 && !quoted
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterError {
    pub class: &'static str,
    pub message: String,
    pub attempts: usize,
}

pub type AdapterResult<T> = Result<T, AdapterError>;

impl AdapterError {
    // eci_fast_check_adapter.py: def main(argv=None)
    pub fn new(class: &'static str, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
            attempts: 0,
        }
    }

    // eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
    pub fn validation(message: impl Into<String>) -> Self {
        Self::new("ValidationError", message)
    }

    // eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
    pub fn response(message: impl Into<String>) -> Self {
        Self::new("ResponseError", message)
    }

    // eci_fast_check_adapter.py: def main(argv=None)
    pub fn code(&self) -> String {
        self.class.to_ascii_uppercase()
    }

    // eci_fast_check_adapter.py: def atomic_json(path, value)
    fn io(error: io::Error, path: &Path) -> Self {
        eci_tuning::Error::io(error, path).into()
    }
}

impl From<eci_tuning::Error> for AdapterError {
    // eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
    fn from(error: eci_tuning::Error) -> Self {
        Self::new(error.class, error.to_string())
    }
}

impl From<fast::ValidationError> for AdapterError {
    // eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
    fn from(error: fast::ValidationError) -> Self {
        eci_tuning::Error::from(error).into()
    }
}

impl From<AdapterError> for fast::AdapterError {
    // eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
    fn from(error: AdapterError) -> Self {
        if error.class == "ValidationError" {
            return Self::Validation(fast::ValidationError::new(&error.message));
        }
        Self::Exception {
            name: error.class.to_owned(),
            attributes: Value::object(vec![("attempts", num(error.attempts.max(1)))]),
            partial: None,
        }
    }
}

pub struct OpenAIAdapter<'a> {
    transport: &'a dyn Transport,
    pub host: &'static str,
    port: u16,
    pub prefix: &'static str,
    pub model_id: Value,
    pub model_label: Value,
    pub disable_thinking: bool,
    pub max_tokens: Value,
    pub timeout: Value,
    pub facts: Value,
    pub server_reported_size_bytes: Value,
    pub available_memory_bytes: Value,
    pub unrecognized_available_memory: bool,
    pub ctx: Value,
    pub backend_version: Value,
    pub demonstrations: Value,
    pub served: Value,
}

impl<'a> OpenAIAdapter<'a> {
    // eci_fast_check_adapter.py: def __init__(self, base_url, model_id, **options)
    pub fn new(base_url: &Value, model_id: &Value, options: &Value) -> AdapterResult<Self> {
        Self::with_transport(base_url, model_id, options, &Loopback)
    }

    // eci_fast_check_adapter.py: def __init__(self, base_url, model_id, **options)
    pub fn with_transport(
        base_url: &Value,
        model_id: &Value,
        options: &Value,
        transport: &'a dyn Transport,
    ) -> AdapterResult<Self> {
        let Some(url) = base_url.as_pystr() else {
            return Err(AdapterError::validation("invalid base URL"));
        };
        let (host, port, prefix) = validate_base_url_text(url)?;
        fast::string(model_id, false)?;
        let label = options
            .get("model_label")
            .filter(|v| **v != Null)
            .unwrap_or(model_id);
        let model_label = s(model_name(label)?);
        let Bool(disable_thinking) = *options.get("disable_thinking").unwrap_or(&Bool(false))
        else {
            return Err(AdapterError::validation(
                "disable_thinking must be a boolean lane setting",
            ));
        };
        let max_tokens = options
            .get("max_tokens")
            .cloned()
            .unwrap_or_else(|| Value::integer(DEFAULT_MAX_TOKENS));
        let timeout = options.get("timeout").cloned().unwrap_or_else(|| num(180));
        fast::numeric(
            &max_tokens,
            &Value::integer(MIN_MAX_TOKENS),
            None,
            false,
            true,
        )?;
        fast::numeric(&timeout, &Float(0.001), None, false, false)?;
        Ok(Self {
            transport,
            host,
            port,
            prefix,
            model_label,
            model_id: model_id.clone(),
            disable_thinking,
            max_tokens,
            timeout,
            facts: Object(vec![]),
            server_reported_size_bytes: Null,
            available_memory_bytes: Null,
            unrecognized_available_memory: false,
            ctx: Null,
            backend_version: Null,
            demonstrations: Object(vec![]),
            served: Object(vec![]),
        })
    }

    // eci_fast_check_adapter.py: def __init__(self, base_url, model_id, **options)
    pub fn port(&self) -> u16 {
        self.port
    }

    // eci_fast_check_adapter.py: def discover(self)
    pub fn discover(&mut self) -> AdapterResult<(Value, Value)> {
        let props = self.request("GET", "/props", None, true, false)?;
        let models = self.request("GET", "/v1/models", None, true, false)?;
        let mut sources = vec![];
        let mut reported = vec![];
        let empty = Object(vec![]);
        let mut selected_meta = &empty;
        let mut advertised = Null;
        if models != Null {
            let Array(entries) = get(&models, "data") else {
                return Err(AdapterError::response("invalid model listing"));
            };
            advertised = num(entries.len());
            let mut matches = entries.iter().filter(|m| get(m, "id") == &self.model_id);
            let selected = matches
                .next()
                .filter(|_| matches.next().is_none())
                .ok_or_else(|| {
                    AdapterError::response("requested model is not uniquely advertised")
                })?;
            selected_meta = selected.get("meta").unwrap_or(&empty);
            reported.push(selected_meta);
            sources.push(s("/v1/models"));
        }
        let declared = get(&props, "model");
        if props != Null {
            if matches!(declared, Object(_)) {
                let id = get(declared, "id");
                if *id != Null && id != &self.model_id {
                    return Err(AdapterError::response(
                        "props model disagrees with requested model",
                    ));
                }
                reported.push(declared);
            }
            sources.push(s("/props"));
        }
        if models == Null && get(declared, "id") != &self.model_id {
            return Err(AdapterError::response(
                "server did not advertise the requested model",
            ));
        }
        let mut model = Value::object(vec![
            ("name", self.model_label.clone()),
            ("file_sha256", Null),
            ("quantization", Null),
            ("file_size_bytes", Null),
        ]);
        for item in reported {
            if !matches!(item, Object(_)) {
                return Err(AdapterError::response("invalid model metadata"));
            }
            let alias =
                |key: &str, fallback: &str| item.get(key).unwrap_or_else(|| get(item, fallback));
            let hash = alias("sha256", "file_sha256");
            let quant = quantization_name(alias("quantization", "ftype"));
            let size = positive_int(alias("file_size_bytes", "size"));
            if size != Null {
                if self.server_reported_size_bytes != Null
                    && self.server_reported_size_bytes != size
                {
                    return Err(AdapterError::response(
                        "conflicting server-reported size facts",
                    ));
                }
                self.server_reported_size_bytes = size;
            }
            fast::sha(hash, true)
                .map_err(|_| AdapterError::response("invalid advertised artifact hash"))?;
            for (key, value) in [("file_sha256", hash), ("quantization", &quant)] {
                if *value != Null {
                    if *at(&model, key) != Null && at(&model, key) != value {
                        return Err(AdapterError::response("conflicting model facts"));
                    }
                    model.set(key, value.clone());
                }
            }
        }
        let fact = |k: &str| props.get(k).unwrap_or_else(|| get(selected_meta, k));
        let hardware = [source_hardware(&props)?, source_hardware(selected_meta)?];
        match fact("build_info") {
            build @ Text(_) => self.backend_version = safe_text(build),
            build @ Object(_) => self.backend_version = safe_text(get(build, "version")),
            _ if !props.contains_key("build_info") && !selected_meta.contains_key("build_info") => {
                self.backend_version = Null
            }
            _ => (),
        }
        let generation = fact("default_generation_settings");
        if matches!(generation, Object(_))
            || !props.contains_key("default_generation_settings")
                && !selected_meta.contains_key("default_generation_settings")
        {
            self.ctx = positive_int(get(generation, "n_ctx"));
        }
        if self.ctx == Null {
            self.ctx = positive_int(fact("n_ctx"));
        }
        if self.ctx != Null && int(&self.ctx) < int(&self.max_tokens) {
            self.max_tokens = self.ctx.clone();
        }
        let memory = agreed_memory(&hardware, "memory_bytes", 1)?;
        let result = Value::object(vec![
            ("machine_label", Null),
            ("cpu", safe_text(first_reported(&hardware, "cpu"))),
            ("gpu", safe_text(first_reported(&hardware, "gpu"))),
            ("memory", memory_object(&memory)),
            ("memory_bytes", memory),
            ("runtime_build_id", self.backend_version.clone()),
        ]);
        self.available_memory_bytes = agreed_memory(&hardware, "available_memory_bytes", 0)?;
        self.unrecognized_available_memory =
            self.available_memory_bytes == Null && reports_available_memory(&[&props, &models]);
        let sources = Array(sources);
        self.served = Value::object(vec![
            ("alias", get(&props, "model_alias").clone()),
            ("props_model", declared.clone()),
            ("advertised", advertised),
            ("total_slots", get(&props, "total_slots").clone()),
            (
                "props_ctx",
                get(get(&props, "default_generation_settings"), "n_ctx").clone(),
            ),
            ("meta_ctx", get(selected_meta, "n_ctx").clone()),
            ("sources", sources.clone()),
        ]);
        if let Some(sleeping) = props.get("is_sleeping") {
            self.served.set("sleeping", sleeping.clone());
        }
        self.facts = Value::object(vec![
            ("metadata_sources", sources),
            ("model_id", self.model_label.clone()),
            ("interface", s("openai-compatible")),
            (
                "server_reported_size_bytes",
                self.server_reported_size_bytes.clone(),
            ),
        ]);
        Ok((model, result))
    }

    // eci_fast_check_adapter.py: def loaded_evidence(self)
    pub fn loaded_evidence(&self) -> AdapterResult<Value> {
        let served = &self.served;
        if served.get("sleeping").is_some_and(|v| *v != Bool(false)) {
            return Err(AdapterError::response(
                "lane is sleeping or reports an unknown sleep state",
            ));
        }
        let source = if get(served, "alias") != &Null {
            if at(served, "alias") != &self.model_id {
                return Err(AdapterError::response(
                    "served model differs from the requested model",
                ));
            }
            "/props model_alias"
        } else if get(get(served, "props_model"), "id") == &self.model_id {
            "/props model.id"
        } else {
            return Err(AdapterError::response(
                "server does not name the served model in /props",
            ));
        };
        if get(served, "advertised") != &num(1) {
            return Err(AdapterError::response(
                "already loaded needs exactly one advertised model in /v1/models",
            ));
        }
        let contexts = [get(served, "props_ctx"), get(served, "meta_ctx"), &self.ctx];
        if contexts.iter().any(|ctx| positive_int(ctx) == Null) {
            return Err(AdapterError::response(
                "already loaded needs the context size from /props and the model metadata",
            ));
        }
        if contexts.iter().any(|ctx| *ctx != &self.ctx) {
            return Err(AdapterError::response("server context sizes disagree"));
        }
        let slots = self.request("GET", "/slots", None, true, true)?;
        if !slots.truthy() {
            return Err(AdapterError::response(
                "already loaded needs slot state from /slots",
            ));
        }
        let entries = array(&slots);
        if entries
            .iter()
            .any(|slot| !matches!(get(slot, "is_processing"), Bool(_)))
        {
            return Err(AdapterError::response("slot state is unknown"));
        }
        if get(served, "total_slots") != &num(entries.len()) {
            return Err(AdapterError::response(
                "slot count is missing from /props or disagrees with /slots",
            ));
        }
        if entries
            .iter()
            .any(|slot| at(slot, "is_processing").truthy())
        {
            return Err(AdapterError::response("lane is busy: a slot is processing"));
        }
        let mut seen = vec![false; entries.len()];
        for slot in entries {
            let id = match get(slot, "id") {
                value @ Integer(_) => count(value),
                _ => entries.len(),
            };
            if id >= entries.len() || seen[id] {
                return Err(AdapterError::response(
                    "slot IDs must cover every advertised slot exactly once",
                ));
            }
            seen[id] = true;
        }
        if reports_available_memory(&[&slots]) {
            return Err(AdapterError::response(
                "server reports available memory outside the recognized hardware facts",
            ));
        }
        Ok(Value::object(vec![
            ("statement", s(fast::ALREADY_LOADED_STATEMENT)),
            ("served_model", self.model_label.clone()),
            ("served_model_source", s(source)),
            ("advertised_models", num(1)),
            ("n_ctx", self.ctx.clone()),
            ("total_slots", num(entries.len())),
            ("slots_idle", Bool(true)),
            ("is_sleeping", get(served, "sleeping").clone()),
            (
                "evidence_sources",
                Array(fast::ALREADY_LOADED_SOURCES.iter().map(s).collect()),
            ),
        ]))
    }

    // eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
    pub fn answer(
        &self,
        row: &Value,
        benchmark: impl Into<json::PyStr>,
        _spec: &Value,
    ) -> AdapterResult<Value> {
        let benchmark = &benchmark.into();
        let expected = reference(row, benchmark)?;
        let prompt = prompt_for(
            row,
            benchmark,
            self.demonstrations.get(benchmark).unwrap_or(&Array(vec![])),
        )?;
        let messages = Array(vec![
            Value::object(vec![("role", s("system")), ("content", s(SYSTEM_MESSAGE))]),
            Value::object(vec![
                ("role", s("user")),
                ("content", Value::string(prompt)),
            ]),
        ]);
        let mut max_tokens = self.max_tokens.clone();
        if self.ctx != Null {
            let headroom = int(&self.ctx).sub(&PyInt::from_i128(
                prompt_size_estimate(&messages)? as i128 + 1,
            ));
            if headroom < PyInt::from_i128(1) {
                return Err(AdapterError::validation(
                    "prompt estimate leaves no generation context",
                ));
            }
            max_tokens = Integer(int(&max_tokens).min(headroom).lexeme());
        }
        let mut payload = Value::object(vec![
            ("model", self.model_id.clone()),
            ("messages", messages),
            ("temperature", num(0)),
            ("seed", num(42)),
            ("max_tokens", max_tokens),
            ("stop", Array(vec![])),
            ("stream", Bool(false)),
        ]);
        if self.disable_thinking {
            payload.set("chat_template_kwargs", self.chat_kwargs());
        }
        let path = format!("{}/chat/completions", self.api_prefix());
        for attempts in 1..=2 {
            let start = self.transport.monotonic();
            let result = match self.request("POST", &path, Some(&payload), false, false) {
                _ if agiw_posix_sys::interrupted() => {
                    return Err(AdapterError::new("KeyboardInterrupt", ""))
                }
                Ok(reply) => {
                    let elapsed = self.transport.monotonic() - start;
                    let seconds = if elapsed > 0.0 {
                        Float(elapsed)
                    } else {
                        num(0)
                    };
                    self.classify(&reply, row, benchmark, &expected, seconds, attempts)
                }
                Err(error) if attempts == 1 && error.retryable() => continue,
                Err(error) => Err(error),
            };
            return result.map_err(|error| AdapterError { attempts, ..error });
        }
        unreachable!()
    }

    // eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
    fn api_prefix(&self) -> &str {
        if self.prefix.is_empty() {
            "/v1"
        } else {
            self.prefix
        }
    }

    // eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
    fn chat_kwargs(&self) -> Value {
        if self.disable_thinking {
            Value::object(vec![("enable_thinking", Bool(false))])
        } else {
            Null
        }
    }

    // eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
    fn classify(
        &self,
        reply: &Value,
        row: &Value,
        benchmark: &json::PyStr,
        expected: &json::PyStr,
        seconds: Value,
        attempts: usize,
    ) -> AdapterResult<Value> {
        if get(reply, "model") != &Null && at(reply, "model") != &self.model_id {
            return Err(AdapterError::response(
                "completion model disagrees with requested model",
            ));
        }
        let choice = match get(reply, "choices") {
            Array(rows) if matches!(rows.as_slice(), [Object(_)]) => &rows[0],
            _ => return Err(AdapterError::response("expected one completion")),
        };
        let message = get(choice, "message");
        if !matches!(message, Object(_)) {
            return Err(AdapterError::response("missing completion message"));
        }
        let (content, reasoning) =
            match (get(message, "content"), get(message, "reasoning_content")) {
                (content @ (Null | Text(_)), reasoning @ (Null | Text(_))) => (content, reasoning),
                _ => return Err(AdapterError::response("invalid completion content")),
            };
        let empty = json::PyStr::new();
        let content = content.as_pystr().unwrap_or(&empty);
        let finish = get(choice, "finish_reason");
        fast::string(finish, true).map_err(|_| AdapterError::response("invalid finish reason"))?;
        let samples = [reply.get("sample"), choice.get("sample")];
        if samples
            .iter()
            .any(|sample| !matches!(sample, None | Some(Object(_))))
        {
            return Err(AdapterError::response("invalid sample limit evidence"));
        }
        let cut_off = matches!(finish,Text(f) if f.as_str().is_some_and(|s| fast::TOKEN_LIMIT_REASONS.contains(&s)))
            || samples
                .into_iter()
                .flatten()
                .any(|v| get(v, "limit") != &Null)
            || content.strip().is_empty() && matches!(reasoning,Text(r) if !r.strip().is_empty());
        let (value, rule) = parse_answer(content, row, benchmark)?;
        let parsed_unit = if benchmark == "gsm8k" {
            number_parts(content).1
        } else {
            Null
        };
        let units_match = parsed_unit.as_str().is_none_or(|unit| {
            number_parts(pytext(at(row, "answer")))
                .1
                .as_str()
                .is_none_or(|other| canonical_unit(unit) == canonical_unit(other))
        });
        let outcome = match &value {
            Null if cut_off => "truncated_empty",
            Null => "unparsed",
            Text(answer) if answer == expected && units_match => "correct",
            _ => "wrong",
        };
        let usage = get(reply, "usage");
        if !matches!(usage, Object(_) | Null) {
            return Err(AdapterError::response("invalid usage"));
        }
        let mut result = Value::object(vec![
            ("outcome", s(outcome)),
            ("parsed", Bool(value != Null)),
            ("finish_reason", finish.clone()),
            ("cut_off", Bool(cut_off)),
            ("answer_value", value),
            ("parse_rule", rule),
            ("error", Null),
            ("parsed_unit", parsed_unit),
            ("seconds", seconds),
            ("attempts", num(attempts)),
        ]);
        for key in ["prompt_tokens", "completion_tokens"] {
            let count = get(usage, key);
            if *count != Null && !matches!(count,Integer(n) if !n.starts_with('-')) {
                return Err(AdapterError::response("invalid token measurement"));
            }
            result.set(key, count.clone());
        }
        Ok(result)
    }
}

// eci_fast_check_adapter.py: def discover(self)
fn memory_object(bytes: &Value) -> Value {
    if *bytes == Null {
        Null
    } else {
        Value::object(vec![("bytes", bytes.clone())])
    }
}

// eci_fast_check_adapter.py: def atomic_json(path, value)
pub fn atomic_json(path: &Path, value: &Value) -> AdapterResult<()> {
    let name = path.file_name().unwrap().to_string_lossy();
    let (temporary, mut file) = loop {
        let temporary = path.with_file_name(format!(
            ".{name}-{}",
            urandom::token_hex(4).map_err(eci_tuning::Error::entropy)?
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(AdapterError::io(e, &temporary)),
        }
    };
    let publish = || -> AdapterResult<()> {
        eci_tuning::ensure_finite(value)?;
        writeln!(file, "{}", json::dumps(value, eci_tuning::INDENT))
            .and_then(|_| file.sync_all())
            .map_err(|e| AdapterError::io(e, &temporary))?;
        drop(file);
        fs::rename(&temporary, path).map_err(|e| AdapterError::io(e, &temporary))?;
        Ok(())
    };
    let result = publish();
    if result.is_err() {
        match fs::remove_file(&temporary) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(AdapterError::io(e, &temporary))
            }
            _ => (),
        }
    }
    result
}

// eci_fast_check_adapter.py: def output_lock(output)
pub fn output_lock(output: &Path) -> AdapterResult<File> {
    let path = output.join("adapter.lock");
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(&path)
        .map_err(|e| AdapterError::io(e, &path))?;
    file.try_lock().map_err(|_| {
        AdapterError::validation("output directory already locked by another writer")
    })?;
    Ok(file)
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
fn load(path: &Path) -> AdapterResult<Value> {
    let path = pure_path(path);
    let data = interrupt::read_text(&path)?;
    let value = eci_tuning::parse_json(&data, true)?;
    fast::json_value(&value)?;
    Ok(value)
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
pub fn load_datasets(sample_files: &[PathBuf]) -> AdapterResult<Value> {
    let mut datasets = Object(vec![]);
    let invalid =
        || AdapterError::validation("sample files must have distinct benchmark descriptors");
    for path in sample_files {
        let Object(entries) = &mut load(path)? else {
            return Err(invalid());
        };
        for (key, value) in entries.drain(..) {
            if datasets.contains_key(&key) {
                return Err(invalid());
            }
            datasets.set(&key, value);
        }
    }
    Ok(datasets)
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
fn supplied_facts(
    target: &mut Value,
    supplied: &[(&str, &Value)],
    hardware: bool,
) -> AdapterResult<Value> {
    let mut names = vec![];
    for &(key, value) in supplied {
        if *value == Null {
            continue;
        }
        if hardware && key != "memory" && &safe_text(value) != value {
            return Err(AdapterError::validation(
                "hardware facts must be short public descriptors",
            ));
        }
        if *at(target, key) != Null && !equal(at(target, key), value) {
            let kind = if hardware { "hardware" } else { "model" };
            return Err(AdapterError::validation(format!(
                "explicit {kind} fact disagrees with server"
            )));
        }
        target.set(key, value.clone());
        names.push(key);
    }
    names.sort_unstable();
    Ok(Array(names.into_iter().map(s).collect()))
}

impl OpenAIAdapter<'_> {
    // eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
    fn settings(&self, options: &Value) -> Value {
        let manifest = template_manifest(&self.demonstrations);
        let hash = fast::digest(&manifest);
        let version = if self.backend_version.truthy() {
            &self.backend_version
        } else {
            get(options, "runtime_build_id")
        };
        Value::object(vec![
            ("scorer_id", s(SCORER_ID)),
            ("parse_version", s(PARSE_VERSION)),
            ("prompt_template_id", s(PROMPT_ID)),
            ("prompt_template_version", s(TEMPLATE_VERSION)),
            ("prompt_template", manifest),
            ("prompt_template_sha256", Value::string(hash)),
            ("evaluation_scope", s("screening; not an ECI score")),
            ("backend", s("openai-compatible")),
            ("backend_version", version.clone()),
            ("temperature", num(0)),
            ("max_tokens", self.max_tokens.clone()),
            ("ctx", self.ctx.clone()),
            ("seed", num(42)),
            ("stop", Array(vec![])),
            ("system_message", s(SYSTEM_MESSAGE)),
            ("n_epochs", num(1)),
            ("request_timeout_s", self.timeout.clone()),
            ("request_retry_limit", num(1)),
            ("context_cap_policy", s("utf8-bytes-plus-chat-framing-v1")),
            ("chat_template_kwargs", self.chat_kwargs()),
        ])
    }

    // eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
    fn run_options(&mut self, options: &Value, already_loaded: bool) -> AdapterResult<Value> {
        let (mut model, mut hardware) = self.discover()?;
        let server_hash = *at(&model, "file_sha256") != Null;
        let server_quant = *at(&model, "quantization") != Null;
        let supplied = |key: &str| get(options, key);
        let quant_error =
            || AdapterError::validation("quantization must be a short public descriptor");
        let quant = quantization_name(supplied("quantization"));
        if *supplied("quantization") != Null && quant == Null {
            return Err(quant_error());
        }
        let file_size = supplied("file_size_bytes");
        let explicit_model = supplied_facts(
            &mut model,
            &[
                ("file_sha256", supplied("model_sha256")),
                ("file_size_bytes", file_size),
                ("quantization", &quant),
            ],
            false,
        )?;
        let memory = supplied("memory_bytes");
        let explicit_hardware = supplied_facts(
            &mut hardware,
            &[
                ("machine_label", supplied("machine_label")),
                ("cpu", supplied("cpu")),
                ("gpu", supplied("gpu")),
                ("memory", &memory_object(memory)),
                ("runtime_build_id", supplied("runtime_build_id")),
            ],
            true,
        )?;
        if *memory != Null {
            hardware.set("memory_bytes", memory.clone());
        }
        let hash = at(&model, "file_sha256");
        if *hash == Null {
            return Err(AdapterError::validation(
                "resumable checks require a server artifact SHA-256 or --model-sha256",
            ));
        }
        fast::sha(hash, false)?;
        let quant = at(&model, "quantization");
        if *quant != Null && safe_text(quant) != *quant {
            return Err(quant_error());
        }
        let explicit_available = supplied("available_memory_bytes");
        let available = if *explicit_available == Null {
            &self.available_memory_bytes
        } else {
            explicit_available
        };
        let mut loaded = Null;
        if already_loaded {
            if *available != Null {
                return Err(AdapterError::validation(
                    "available memory is known; use the fit gate, not already loaded",
                ));
            }
            if self.unrecognized_available_memory {
                return Err(AdapterError::validation("server reports available memory outside the recognized hardware facts; already loaded is refused"));
            }
            if *file_size == Null {
                return Err(AdapterError::validation(
                    "already loaded needs the operator-stated file size",
                ));
            }
            if *quant == Null {
                return Err(AdapterError::validation(
                    "already loaded needs a known quantization",
                ));
            }
            let source = |reported: bool| {
                s(if reported {
                    "server-reported"
                } else {
                    "operator-stated"
                })
            };
            loaded = self.loaded_evidence()?;
            loaded.set("file_size_bytes", file_size.clone());
            loaded.set("file_size_source", source(false));
            loaded.set("file_sha256_source", source(server_hash));
            loaded.set("quantization_source", source(server_quant));
        }
        let pre = fast::pre_check(
            &Value::object(vec![
                ("file_size_bytes", at(&model, "file_size_bytes").clone()),
                ("quantization", quant.clone()),
                ("available_memory_bytes", available.clone()),
            ]),
            &Null,
        )?;
        if at(&pre, "decision") != &s("CHECK") && !already_loaded {
            return Err(AdapterError::validation(
                "fit gate requires known model size, quantization and sufficient available memory",
            ));
        }
        let settings = self.settings(options);
        let endpoint = Value::object(vec![
            ("port", num(self.port.into())),
            ("prefix", s(self.api_prefix())),
        ]);
        let size_matches = *file_size != Null && equal(file_size, &self.server_reported_size_bytes);
        let mut provenance = Value::object(vec![
            ("declared_file_size_bytes", file_size.clone()),
            (
                "server_reported_size_bytes",
                self.server_reported_size_bytes.clone(),
            ),
            (
                "size_match",
                s(if size_matches { "equal" } else { "unverified" }),
            ),
            ("server_facts", self.facts.clone()),
            ("endpoint_sha256", Value::string(fast::digest(&endpoint))),
            ("explicit_model_facts", explicit_model),
            ("explicit_hardware_facts", explicit_hardware),
            (
                "available_memory_source",
                s(if already_loaded {
                    "unknown"
                } else if *explicit_available != Null {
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
                s(if server_hash {
                    "server-reported; unverified"
                } else {
                    "caller-supplied; unverified"
                }),
            ),
            ("pre_inputs", at(&pre, "inputs").clone()),
        ]);
        if already_loaded {
            provenance.set("fit_gate", s("already_loaded"));
            provenance.set("already_loaded", loaded);
        }
        fast::identity(&model, &hardware, &settings)?;
        Ok(Value::object(vec![
            ("model", model),
            ("hardware", hardware),
            ("runtime_settings", settings),
            ("pre", pre),
            ("provenance", provenance),
        ]))
    }
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
pub fn run(
    base_url: &Value,
    model_id: &Value,
    sample_files: &[PathBuf],
    output_dir: &Path,
    options: &Value,
) -> AdapterResult<Value> {
    run_with(
        base_url,
        model_id,
        sample_files,
        output_dir,
        options,
        &Loopback,
    )
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
pub fn run_with(
    base_url: &Value,
    model_id: &Value,
    sample_files: &[PathBuf],
    output_dir: &Path,
    options: &Value,
    transport: &dyn Transport,
) -> AdapterResult<Value> {
    let Bool(already_loaded) = *options.get("already_loaded").unwrap_or(&Bool(false)) else {
        return Err(AdapterError::validation("already_loaded must be a boolean"));
    };
    fast::numeric(
        get(options, "available_memory_bytes"),
        &num(0),
        None,
        true,
        true,
    )?;
    fast::numeric(get(options, "memory_bytes"), &num(1), None, true, true)?;
    let mut adapter = OpenAIAdapter::with_transport(base_url, model_id, options, transport)?;
    let datasets = load_datasets(sample_files)?;
    let plan = fast::make_plan(
        &datasets,
        options.get("count").unwrap_or(&num(200)),
        &s(fast::PLAN_VERSION),
        get(options, "wall_budget_s"),
    )?;
    adapter.demonstrations = demonstrations_for(&datasets)?;
    for (benchmark, source) in pairs(&datasets) {
        for row in array(at(source, "items")) {
            reference(row, benchmark)?;
        }
    }
    let mut settings = adapter.run_options(options, already_loaded)?;
    let output = pure_path(output_dir);
    fs::create_dir_all(&output).map_err(|e| AdapterError::io(e, &output))?;
    let _lock = output_lock(&output)?;
    let plan_path = output.join("plan.json");
    if plan_path.exists() {
        if !equal(&load(&plan_path)?, &plan) {
            return Err(AdapterError::validation(
                "output directory contains a different plan",
            ));
        }
    } else {
        atomic_json(&plan_path, &plan)?;
    }
    settings.set("created_at", transport.created_at());
    let mut clock = || Float(transport.monotonic());
    let mut interrupted = None;
    let mut answer = |args: &mut [Value], context: Value| {
        adapter
            .answer(
                &args[0],
                pytext(at(&context, "benchmark")),
                at(&context, "spec"),
            )
            .map_err(|error| {
                if error.class == "KeyboardInterrupt" {
                    interrupted = Some(error);
                    fast::AdapterError::Validation(fast::ValidationError::new("KeyboardInterrupt"))
                } else {
                    error.into()
                }
            })
    };
    let record = fast::run_check(
        &plan,
        &datasets,
        &settings,
        fast::RunCallbacks {
            answer: fast::Adapter {
                signature: fast::AdapterSignature::Context,
                callback: &mut answer,
            },
            score: None,
            clock: Some(&mut clock),
            checkpoint: Some(&output.join("checkpoint.jsonl")),
        },
    );
    if let Some(error) = interrupted {
        return Err(error);
    }
    if agiw_posix_sys::interrupted() {
        return Err(AdapterError::new("KeyboardInterrupt", ""));
    }
    let record = record?;
    atomic_json(&output.join("result.json"), &record)?;
    Ok(record)
}

// eci_fast_check_adapter.py: def main(argv=None)
fn parser() -> crate::argparse::ArgumentParser {
    use crate::argparse::{ArgumentParser, Help, Kind, Type, Value as Argument};
    let description = "Opt-in HTTP adapter for agiw-fast-check-v1; Python 3.9, stdlib only. Consumes an already running, explicitly named loopback server. It owns neither the server nor its configuration. Run ``python3 -B -m eci_fast_check_adapter -h``.";
    let mut parser = ArgumentParser::new("eci_fast_check_adapter.py", Some(description));
    parser.add_argument(&["--base-url"], Kind::Store).required = true;
    parser.add_argument(&["--model"], Kind::Store).required = true;
    parser.add_argument(&["--model-label"], Kind::Store).help =
        Help::Text("public record label when the advertised model id is a private path".into());
    let samples = parser.add_argument(&["--samples"], Kind::OneOrMore);
    samples.required = true;
    samples.help = Help::Text("local JSON benchmark descriptor files".into());
    parser.add_argument(&["--output-dir"], Kind::Store).required = true;
    for (name, default) in [("--count", 200), ("--max-tokens", DEFAULT_MAX_TOKENS)] {
        let action = parser.add_argument(&[name], Kind::Store);
        action.type_func = Type::Int;
        action.default = Some(Argument::Int(PyInt::from_i128(default)));
    }
    let timeout = parser.add_argument(&["--timeout"], Kind::Store);
    timeout.type_func = Type::Float;
    timeout.default = Some(Argument::Int(PyInt::from_i128(180)));
    timeout.help = Help::Text("per-request deadline in seconds".into());
    parser.add_argument(&["--wall-budget-s"], Kind::Store).help =
        Help::Text("exact positive decimal; checked between items".into());
    parser.add_argument(&["--model-sha256"], Kind::Store).help =
        Help::Text("actual artifact hash when server omits it".into());
    parser
        .add_argument(&["--file-size-bytes"], Kind::Store)
        .type_func = Type::Int;
    parser.add_argument(&["--quantization"], Kind::Store);
    parser
        .add_argument(&["--available-memory-bytes"], Kind::Store)
        .type_func = Type::Int;
    parser.add_argument(&["--already-loaded"],Kind::StoreTrue).help = Help::Text("operator statement: the lane already serves this model; accepted only when available memory is unknown and the server shows this model with idle slots".into());
    parser.add_argument(&["--machine-label"], Kind::Store).help =
        Help::Text("public hardware profile label, never a device name".into());
    parser.add_argument(&["--cpu"], Kind::Store);
    parser.add_argument(&["--gpu"], Kind::Store);
    parser
        .add_argument(&["--memory-bytes"], Kind::Store)
        .type_func = Type::Int;
    parser.add_argument(&["--runtime-build-id"], Kind::Store);
    parser
        .add_argument(&["--disable-thinking"], Kind::StoreTrue)
        .help =
        Help::Text("per-lane setting: send chat_template_kwargs enable_thinking=false".into());
    parser
}

// eci_fast_check_adapter.py: def main(argv=None)
pub fn main(argv: &[String], columns: Option<&str>) -> (u8, json::PyStr, String) {
    main_with(argv, columns, &Loopback)
}

// eci_fast_check_adapter.py: def main(argv=None)
pub fn main_with(
    argv: &[String],
    columns: Option<&str>,
    transport: &dyn Transport,
) -> (u8, json::PyStr, String) {
    use crate::argparse::{Parsed, Value as Argument};
    let args = match parser().parse_args(argv, columns) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => return (code, stdout.into(), stderr),
        Parsed::Namespace(args) => args,
    };
    let samples: Vec<_> = args["samples"]
        .as_strings()
        .unwrap()
        .into_iter()
        .map(|name| PathBuf::from(crate::python_str::fsencode(&name).expect("UTF-8 argv")))
        .collect();
    let mut options = Object(vec![]);
    for (k, v) in args {
        let value = match v {
            Argument::None => Null,
            Argument::Bool(flag) => Bool(flag),
            Argument::Str(text) => Value::string(text),
            Argument::Int(n) => Integer(n.lexeme()),
            Argument::Float(n) => Float(n),
            Argument::List(_) => continue,
        };
        options.set(&k, value);
    }
    let execute = || -> AdapterResult<Value> {
        fast::numeric(
            at(&options, "max_tokens"),
            &Value::integer(MIN_MAX_TOKENS),
            None,
            false,
            true,
        )?;
        run_with(
            at(&options, "base_url"),
            at(&options, "model"),
            &samples,
            Path::new(text(at(&options, "output_dir"))),
            &options,
            transport,
        )
    };
    let record =
        match execute() {
            Ok(record) => record,
            Err(e) if e.class == "KeyboardInterrupt" || agiw_posix_sys::interrupted() => return (
                130,
                json::PyStr::new(),
                "Interrupted; durable checkpoint retained. Repeat the same command to resume.\n"
                    .into(),
            ),
            Err(e) if matches!(e.class, "AttributeError" | "RecursionError") => {
                return (
                    1,
                    json::PyStr::new(),
                    format!("{}: {}\n", e.class, e.message),
                )
            }
            Err(e) => {
                let message = if e.class == "ValidationError" {
                    &e.message
                } else {
                    e.class
                };
                return (
                    2,
                    json::PyStr::new(),
                    format!("Fast-check adapter failed: {message}\n"),
                );
            }
        };
    let mut out = json::PyStr::from(format!(
        "Fast-check result written; full ECI NOT_RUN. Post: {}\n",
        text(at(at(&record, "post"), "decision"))
    ));
    let incomplete: Vec<_> = array(at(&record, "benchmarks"))
        .iter()
        .filter(|b| int(at(b, "attempted")) < int(at(b, "planned")))
        .map(|b| pytext(at(b, "benchmark")).clone() + ": " + pytext(at(b, "stop_reason")))
        .collect();
    if incomplete.is_empty() {
        return (0, out, String::new());
    }
    out.push_str("Incomplete: ");
    out.append(&json::PyStr::join(&incomplete, "; "));
    out.push('\n');
    out.push_str("Durable checkpoint retained. Repeat the same command to resume; trailing errors will be retried.\n");
    (3, out, String::new())
}
