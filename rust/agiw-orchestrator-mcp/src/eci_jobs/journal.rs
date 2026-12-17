use super::*;

const DAMAGED: &str = "The job journal is damaged; no job state is trusted.";
const UNREADABLE: &str = "The job journal cannot be read.";
const TOO_LARGE: &str = "The job journal exceeds its size limit.";

// eci_jobs.py: def _entry_line(body)
pub fn entry_line(body: &Value) -> (Vec<u8>, Value) {
    let mut entry = body.clone();
    entry.set("sha256", s(&fast::digest(body)));
    let mut line = fast::canonical(&entry).into_bytes();
    line.push(b'\n');
    (line, entry)
}

// eci_jobs.py: def _parse_entry(line)
pub fn parse_entry(line: &[u8]) -> Option<Value> {
    if !adapter::within_depth(line, 990) {
        return None;
    }
    let entry = json::decode(std::str::from_utf8(line).ok()?, json::LOADS_UNIQUE).ok()?;
    let Value::String(hash) = get(&entry, "sha256") else {
        return None;
    };
    let body = without(&entry, "sha256");
    tuning::ensure_finite(&body).ok()?;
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
        if !RESUMABLE.contains(&text(at(previous, "state")))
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
    if review != &s(&review_digest(id, attempt, at(&job, "request"))) {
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
        let from = text(at(&job, "state"));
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

// eci_jobs.py: def replay(raw)
pub fn replay(raw: &[u8]) -> Replay {
    let damaged = || Replay {
        problem: Some(DAMAGED),
        ..Replay::default()
    };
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
                || at(&entry, "skipped_sha256") != &s(&sha256::hexdigest(&state.tail))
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

// eci_jobs.py: def _view(job, progress=None)
pub fn view(job: &Value, progress: Option<&Value>) -> Value {
    let mut out=subset(job,"job_id state attempt request submitted_at updated_at started_at ended_at cancel_requested reason result");
    let state = text(at(job, "state"));
    out.set(
        "progress",
        progress
            .filter(|p| p.truthy() && state == "running")
            .cloned()
            .unwrap_or(Null),
    );
    out.set(
        "resumable",
        Bool(RESUMABLE.contains(&state) && count(at(job, "attempt")) < MAX_ATTEMPTS),
    );
    out
}

// eci_jobs.py: def read_status(state_dir)
pub(super) fn listing(
    snapshot: &Replay,
    progress: Option<&Value>,
    owner: Option<bool>,
    open: bool,
) -> Value {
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
        result.set("gate", s(if open { "open" } else { "closed" }));
    }
    let jobs: Vec<_> = pairs(&snapshot.jobs)
        .iter()
        .filter(|_| snapshot.problem.is_none())
        .map(|(_, j)| view(j, progress))
        .collect();
    let active = jobs
        .iter()
        .find(|j| at(j, "state") == &s("running"))
        .map_or(Null, |j| at(j, "job_id").clone());
    result.set("jobs", Array(jobs));
    result.set("active", active);
    result
}

// eci_jobs.py: def read_status(state_dir)
pub fn read_status(state_dir: &Path) -> Value {
    let snapshot = match read_journal(&state_dir.join("jobs.jsonl")) {
        Ok(raw) => replay(&raw),
        Err(problem) => Replay {
            problem: Some(problem),
            ..Replay::default()
        },
    };
    listing(&snapshot, None, None, false)
}
