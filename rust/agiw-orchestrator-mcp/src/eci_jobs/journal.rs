use super::*;

const DAMAGED: &str = "The job journal is damaged; no job state is trusted.";
const UNREADABLE: &str = "The job journal cannot be read.";
pub(super) const TOO_LARGE: &str = "The job journal exceeds its size limit.";

// eci_jobs.py: def _entry_line(body)
pub fn entry_line(body: &Value) -> (Vec<u8>, Value) {
    let mut entry = body.clone();
    entry.set("sha256", s(fast::digest(body)));
    let mut line = fast::canonical(&entry).into_bytes();
    line.push(b'\n');
    (line, entry)
}

// eci_jobs.py: def _parse_entry(line)
pub fn parse_entry(line: &[u8]) -> Option<Value> {
    let entry =
        json::decode_with_hooks(std::str::from_utf8(line).ok()?, json::LOADS_UNIQUE, 0).ok()?;
    let Value::String(hash) = get(&entry, "sha256") else {
        return None;
    };
    if !fast::finite(&entry) {
        return None;
    }
    let body = without(&entry, "sha256");
    if fast::digest(&body) != *hash {
        return None;
    }
    fast::timestamp(get(&entry, "at")).ok()?;
    let fields = match crate::fleet_state::text(get(&entry, "kind"))? {
        "repair" => "v seq prev at kind skipped_sha256",
        "job" => "v seq prev at kind job_id attempt state detail",
        _ => return None,
    };
    fast::fields(&body, fields).ok()?;
    Some(entry)
}

// eci_jobs.py: def _in_sequence(entry, seq, prev)
pub fn in_sequence(entry: &Value, seq: usize, prev: &Value) -> bool {
    at(entry, "v") == &num(JOURNAL_VERSION)
        && at(entry, "seq") == &num(seq)
        && at(entry, "prev") == prev
}

// eci_jobs.py: def _result_ok(value, nullable)
pub fn result_ok(value: &Value, nullable: bool) -> bool {
    value == &Null && nullable
        || fast::fields(value, "record_id post_decision benchmarks").is_ok()
            && matches!(get(value, "benchmarks"), Array(_))
}

// eci_jobs.py: def _apply(jobs, entry)
fn queued(
    before: Option<&Value>,
    id: &str,
    attempt: usize,
    detail: &Value,
    at_time: &Value,
) -> Option<Value> {
    let mut job = if let Some(previous) = before {
        if !RESUMABLE.contains(&at(previous, "state").as_str()?)
            || attempt != count(at(previous, "attempt")) + 1
        {
            return None;
        }
        fast::fields(detail, "review_sha256").ok()?;
        previous.clone()
    } else {
        fast::fields(detail, "request review_sha256").ok()?;
        let request = at(detail, "request");
        if attempt != 1 || !matches!(request, Value::Object(_)) || job_id_for(request) != id {
            return None;
        }
        Value::object(vec![
            ("job_id", s(id)),
            ("request", request.clone()),
            ("submitted_at", at_time.clone()),
            ("entries", num(0)),
        ])
    };
    let review = at(detail, "review_sha256");
    if review != &s(review_digest(id, attempt, at(&job, "request"))) {
        return None;
    }
    for (key, value) in [
        ("attempt", num(attempt)),
        ("review_sha256", review.clone()),
        ("started_at", Null),
        ("ended_at", Null),
        ("cancel_requested", Bool(false)),
        ("reason", Null),
        ("result", Null),
    ] {
        job.set(key, value);
    }
    Some(job)
}

// eci_jobs.py: def _apply(jobs, entry)
pub fn apply(before: Option<&Value>, entry: &Value) -> Option<Value> {
    let id = crate::fleet_state::text(at(entry, "job_id"))?;
    let state = crate::fleet_state::text(at(entry, "state"))?;
    let Value::Integer(attempt) = at(entry, "attempt") else {
        return None;
    };
    let attempt = attempt.parse::<usize>().ok()?;
    let detail = at(entry, "detail");
    let time = at(entry, "at");
    if !valid_job_id(id) || !STATES.contains(&state) {
        return None;
    }
    let mut job = if state == "queued" {
        queued(before, id, attempt, detail, time)?
    } else {
        let mut job = before?.clone();
        if attempt != count(at(&job, "attempt")) {
            return None;
        }
        let from = at(&job, "state").as_str()?;
        if state == "running" {
            fast::fields(detail, "cancel_requested").ok()?;
            let cancel = at(detail, "cancel_requested");
            match (from, cancel) {
                ("queued", Bool(false)) => job.set("started_at", time.clone()),
                ("running", Bool(true)) if at(&job, "cancel_requested") == &Bool(false) => {}
                _ => return None,
            }
            job.set("cancel_requested", cancel.clone());
        } else {
            let fields = match (state, from) {
                ("finished", "running") => "result",
                ("failed", "queued" | "running") => "reason result",
                ("cancelled" | "interrupted", "queued" | "running") => "reason",
                _ => return None,
            };
            fast::fields(detail, fields).ok()?;
            if detail.get("reason").is_some_and(|r| s(reason(r)) != *r)
                || detail
                    .get("result")
                    .is_some_and(|r| !result_ok(r, state == "failed"))
            {
                return None;
            }
            job.set("ended_at", time.clone());
            job.set("reason", get(detail, "reason").clone());
            job.set("result", get(detail, "result").clone());
        }
        job
    };
    job.set("state", s(state));
    job.set("updated_at", time.clone());
    job.set("entries", num(count(at(&job, "entries")) + 1));
    Some(job)
}

#[derive(Debug)]
pub struct Replay {
    pub jobs: Value,
    pub seq: usize,
    pub prev: Value,
    pub tail: Vec<u8>,
    pub problem: Option<&'static str>,
}

impl Default for Replay {
    // eci_jobs.py: def replay(raw)
    fn default() -> Self {
        Self {
            jobs: Value::Object(vec![]),
            seq: 0,
            prev: Null,
            tail: vec![],
            problem: None,
        }
    }
}

impl Replay {
    // eci_jobs.py: def replay(raw)
    fn failed(problem: &'static str) -> Self {
        Self {
            problem: Some(problem),
            ..Self::default()
        }
    }
}

// eci_jobs.py: def replay(raw)
pub fn replay(raw: &[u8]) -> Replay {
    let damaged = || Replay::failed(DAMAGED);
    let mut state = Replay::default();
    for chunk in raw.split_inclusive(|b| *b == b'\n') {
        let Some(entry) = chunk.strip_suffix(b"\n").and_then(parse_entry) else {
            state.tail.extend_from_slice(chunk);
            continue;
        };
        if !in_sequence(&entry, state.seq + 1, &state.prev) {
            return damaged();
        }
        if at(&entry, "kind") == &s("repair") {
            if state.tail.is_empty()
                || at(&entry, "skipped_sha256") != &s(sha256::hexdigest(&state.tail))
            {
                return damaged();
            }
        } else {
            if !state.tail.is_empty() {
                return damaged();
            }
            let Some(id) = crate::fleet_state::text(at(&entry, "job_id")) else {
                return damaged();
            };
            let Some(job) = apply(state.jobs.get(id), &entry) else {
                return damaged();
            };
            state.jobs.set(id, job);
        }
        state.tail.clear();
        state.seq += 1;
        state.prev = at(&entry, "sha256").clone();
    }
    state
}

// eci_jobs.py: def _read_journal(path)
pub fn read_journal(path: &Path) -> Result<Vec<u8>, &'static str> {
    let info = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        Err(_) => return Err(UNREADABLE),
        Ok(info) => info,
    };
    if !info.is_file() || info.nlink() != 1 {
        return Err("The job journal must be a regular file, not a link.");
    }
    if info.len() > MAX_JOURNAL_BYTES as u64 {
        return Err(TOO_LARGE);
    }
    let mut raw = Vec::new();
    File::open(path)
        .and_then(|file| {
            file.take(MAX_JOURNAL_BYTES as u64 + 1)
                .read_to_end(&mut raw)
        })
        .map_err(|_| UNREADABLE)?;
    if raw.len() > MAX_JOURNAL_BYTES {
        return Err(TOO_LARGE);
    }
    Ok(raw)
}

// eci_jobs.py: def _view(job, progress=None) using dict(progress)
fn wrong_pair_length(index: usize, length: usize) -> ! {
    panic!("ValueError: dictionary update sequence element #{index} has length {length}; 2 is required")
}

// eci_jobs.py: def _view(job, progress=None) using dict(progress)
fn progress_pair(index: usize, item: &Value) -> (Value, Value) {
    match item {
        Array(items) => match items.as_slice() {
            [key, value] => (key.clone(), value.clone()),
            _ => wrong_pair_length(index, items.len()),
        },
        Value::Object(entries) => match entries.as_slice() {
            [(key, _), (value, _)] => (s(key), s(value)),
            _ => wrong_pair_length(index, entries.len()),
        },
        Value::String(text) => {
            let mut chars = json::text::characters(text);
            match (chars.next(), chars.next(), chars.next()) {
                (Some(key), Some(value), None) => (Value::String(key), Value::String(value)),
                _ => wrong_pair_length(index, json::text::codepoints(text).count()),
            }
        }
        _ => panic!(
            "TypeError: cannot convert dictionary update sequence element #{index} to a sequence"
        ),
    }
}

// eci_jobs.py: def _view(job, progress=None) using dict(progress)
fn progress_dict(progress: &Value) -> Value {
    use crate::inference_stats::type_name;
    let items = match progress {
        Value::Object(_) => return progress.clone(),
        Array(items) => items,
        Value::String(_) => wrong_pair_length(0, 1),
        _ => panic!(
            "TypeError: '{}' object is not iterable",
            type_name(progress)
        ),
    };
    let mut entries: Vec<(Value, Value)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let (key, value) = progress_pair(index, item);
        if matches!(key, Array(_) | Value::Object(_)) {
            panic!("TypeError: unhashable type: '{}'", type_name(&key));
        }
        if let Some((_, previous)) = entries
            .iter_mut()
            .find(|(k, _)| crate::fleet_state::equal(k, &key))
        {
            *previous = value;
        } else {
            entries.push((key, value));
        }
    }
    let mut result = Vec::with_capacity(entries.len());
    for (mut key, value) in entries {
        let name = match key {
            Value::String(ref mut name) => std::mem::take(name),
            _ => json::dumps(&key, json::DUMPS_COMPACT).into(),
        };
        result.push((name, value));
    }
    Value::Object(result)
}

// eci_jobs.py: def _view(job, progress=None) using copy.deepcopy
pub(crate) fn copyable(value: &Value, remaining: usize) -> bool {
    let mut pending = vec![(value, remaining)];
    while let Some((value, remaining)) = pending.pop() {
        if remaining == 0 {
            return false;
        }
        match value {
            Array(items) => pending.extend(items.iter().map(|v| (v, remaining - 1))),
            Value::Object(entries) => {
                pending.extend(entries.iter().map(|(_, v)| (v, remaining - 1)))
            }
            _ => {}
        }
    }
    true
}

pub(crate) const STATUS_COPY_DEPTH: usize = 498;

// eci_jobs.py: def _view(job, progress=None)
pub fn view(job: &Value, progress: Option<&Value>) -> JobResult<Value> {
    view_at(job, progress, 499)
}

// eci_jobs.py: def _view(job, progress=None)
pub(super) fn view_at(
    job: &Value,
    progress: Option<&Value>,
    copy_depth: usize,
) -> JobResult<Value> {
    if !copyable(job, copy_depth) {
        return Err(Refused::new(
            "recursion",
            "maximum recursion depth exceeded",
        ));
    }
    let mut out=subset(job,"job_id state attempt request submitted_at updated_at started_at ended_at cancel_requested reason result");
    let state = at(job, "state").as_str();
    out.set(
        "progress",
        progress
            .filter(|p| p.truthy() && state == Some("running"))
            .map_or(Null, progress_dict),
    );
    out.set(
        "resumable",
        Bool(
            state.is_some_and(|s| RESUMABLE.contains(&s))
                && count(at(job, "attempt")) < MAX_ATTEMPTS,
        ),
    );
    Ok(out)
}

// eci_jobs.py: def read_status(state_dir)
pub(super) fn listing(
    snapshot: &Replay,
    progress: Option<&Value>,
    owner: Option<bool>,
    copy_depth: usize,
) -> JobResult<Value> {
    let mut result = Value::object(vec![
        (
            "status",
            s(if snapshot.problem.is_some() {
                "unknown"
            } else {
                "ok"
            }),
        ),
        ("reason", snapshot.problem.map_or(Null, s)),
    ]);
    if let Some(owner) = owner {
        result.set("owner", Bool(owner));
        result.set("gate", s("closed"));
    }
    let jobs: Vec<_> = pairs(&snapshot.jobs)
        .iter()
        .filter(|_| snapshot.problem.is_none())
        .map(|(_, j)| view_at(j, progress, copy_depth))
        .collect::<JobResult<_>>()?;
    let active = jobs
        .iter()
        .find(|j| at(j, "state") == &s("running"))
        .map_or(Null, |j| at(j, "job_id").clone());
    result.set("jobs", Array(jobs));
    result.set("active", active);
    Ok(result)
}

// eci_jobs.py: def read_status(state_dir)
pub fn read_status(state_dir: &Path) -> JobResult<Value> {
    let snapshot = match read_journal(&state_dir.join("jobs.jsonl")) {
        Ok(raw) => replay(&raw),
        Err(problem) => Replay::failed(problem),
    };
    listing(&snapshot, None, None, STATUS_COPY_DEPTH)
}
