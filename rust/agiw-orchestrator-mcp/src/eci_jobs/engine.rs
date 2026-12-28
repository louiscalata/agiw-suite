use super::*;
use std::sync::Condvar;
use std::thread::{self, ThreadId};

pub type Now = Arc<dyn Fn() -> Civil + Send + Sync>;
pub type PlanSize = dyn Fn(&[PathBuf], &Value) -> Result<Value, JobError> + Send + Sync;
pub type Sink = dyn Fn(&Value) -> Result<(), ()> + Send + Sync;

pub struct EngineOptions {
    pub policy: Policy,
    pub targets: Option<Arc<dyn Fn() -> Result<Value, JobError> + Send + Sync>>,
    pub sample_sets: Value,
    pub runner: Option<Arc<Runner>>,
    pub sink: Option<Arc<Sink>>,
    pub now: Now,
    pub clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    pub plan_size: Arc<PlanSize>,
}

impl Default for EngineOptions {
    // eci_jobs.py: def __init__(self, state_dir, *, policy=CLOSED, **options)
    fn default() -> Self {
        let start = Instant::now();
        Self {
            policy: Policy::default(),
            targets: None,
            sample_sets: Value::Object(vec![]),
            runner: None,
            sink: None,
            now: Arc::new(utc_now),
            clock: Arc::new(move || start.elapsed().as_secs_f64()),
            plan_size: Arc::new(default_plan_size),
        }
    }
}

struct EngineLock {
    file: File,
    path: PathBuf,
    pid: u32,
}

impl EngineLock {
    fn current(&self) -> bool {
        let (Ok(held), Ok(current)) = (self.file.metadata(), self.path.symlink_metadata()) else {
            return false;
        };
        self.pid == std::process::id()
            && held.is_file()
            && (held.dev(), held.ino()) == (current.dev(), current.ino())
    }
}

impl Drop for EngineLock {
    fn drop(&mut self) {
        // A child between fork and exec still has a copy of the descriptor.
        if self.pid == std::process::id() {
            let _ = self.file.unlock();
        }
    }
}

#[derive(Default)]
struct State {
    callback_owner: Option<ThreadId>,
    journal: Option<File>,
    owner: Option<Arc<EngineLock>>,
    snapshot: Replay,
    progress: Option<Value>,
    size: usize,
    recovery: Option<Vec<u8>>,
}

// eci_jobs.py: class Engine
pub struct Engine {
    directory: PathBuf,
    options: EngineOptions,
    state: Mutex<State>,
    ready: Condvar,
    running: Mutex<()>,
}

const NOT_RESUMABLE: Refused = Refused {
    code: "not_resumable",
    message: "Only a failed, cancelled or interrupted job can be resumed.",
};

impl State {
    // eci_jobs.py: def _open(self)
    fn open(&mut self, dir: &Path, now: &Now) -> JobResult<()> {
        let path = dir.join("engine.lock");
        let Ok(lock) = fs::create_dir_all(dir).and_then(|_| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .read(true)
                .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
                .open(&path)
        }) else {
            self.snapshot.problem = Some("The job state directory cannot be opened.");
            return Ok(());
        };
        if !lock_file(&lock) {
            self.snapshot.problem = Some("Another engine owns this job state directory.");
            return Ok(());
        }
        self.owner = Some(Arc::new(EngineLock {
            file: lock,
            path,
            pid: std::process::id(),
        }));
        self.check_owner();
        if self.owner.is_none() {
            return Ok(());
        }
        let path = dir.join("jobs.jsonl");
        let raw = match read_journal(&path) {
            Ok(raw) => raw,
            Err(problem) => {
                self.snapshot.problem = Some(problem);
                return Ok(());
            }
        };
        let Ok(file) = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(agiw_posix_sys::O_NOFOLLOW)
            .open(path)
        else {
            self.snapshot.problem = Some("The job journal cannot be opened for appending.");
            return Ok(());
        };
        self.journal = Some(file);
        self.size = raw.len();
        self.recovery = Some(Vec::new());
        let staged = self.stage_recovery(raw, now);
        // Leave staging mode even when replay or a recovery record failed.
        let recovery = self.recovery.take().expect("staged recovery");
        staged?;
        if !recovery.is_empty() {
            self.write(&recovery)?;
        }
        Ok(())
    }

    fn stage_recovery(&mut self, mut raw: Vec<u8>, now: &Now) -> JobResult<()> {
        if !raw.is_empty() && !raw.ends_with(b"\n") {
            self.write(b"\n")?;
            raw.push(b'\n');
        }
        self.snapshot = replay(&raw);
        self.usable()?;
        if !self.snapshot.tail.is_empty() {
            self.repair(now)?;
        }
        let pending: Vec<_> = pairs(&self.snapshot.jobs)
            .iter()
            .filter_map(|(id, j)| {
                let message = match text(at(j, "state")) {
                    "running" => "The engine stopped while the job was running.",
                    "queued" => "The engine stopped before the job started.",
                    _ => return None,
                };
                Some((id.as_str().expect("job id").to_owned(), message))
            })
            .collect();
        for (id, message) in pending {
            self.transition(now, &id, "interrupted", explanation(message))?;
        }
        Ok(())
    }

    fn check_owner(&mut self) {
        if self.owner.as_ref().is_some_and(|lock| !lock.current()) {
            self.journal = None;
            self.owner = None;
            self.snapshot.problem = Some("The job engine lock changed.");
        }
    }

    // eci_jobs.py: def _write(self, payload)
    fn write(&mut self, payload: &[u8]) -> JobResult<()> {
        if let Some(recovery) = &mut self.recovery {
            if self.size + recovery.len() + payload.len() > MAX_JOURNAL_BYTES {
                self.snapshot.problem = Some(journal::TOO_LARGE);
                return Err(Refused::new("journal_unavailable", journal::TOO_LARGE));
            }
            recovery.extend_from_slice(payload);
            return Ok(());
        }
        self.check_owner();
        self.usable()?;
        let stream = self.journal.as_mut().expect("open journal");
        if !matches!(stream.write(payload),Ok(n) if n==payload.len()) || stream.sync_all().is_err()
        {
            let message = "The job journal could not be written; job state is unknown.";
            self.snapshot.problem = Some(message);
            return Err(Refused::new("journal_unavailable", message));
        }
        self.size += payload.len();
        Ok(())
    }

    // eci_jobs.py: def _append(self, job, state, detail, request=None, attempt=None)
    fn header(&self, now: &Now, kind: &str) -> Value {
        Value::object(vec![
            ("v", num(JOURNAL_VERSION)),
            ("seq", num(self.snapshot.seq + 1)),
            ("prev", self.snapshot.prev.clone()),
            ("at", stamp(now.as_ref())),
            ("kind", s(kind)),
        ])
    }

    // eci_jobs.py: def _repair(self, tail)
    fn repair(&mut self, now: &Now) -> JobResult<()> {
        let mut body = self.header(now, "repair");
        body.set("skipped_sha256", s(sha256::hexdigest(&self.snapshot.tail)));
        let (line, entry) = entry_line(&body);
        self.write(&line)?;
        self.snapshot.seq += 1;
        self.snapshot.prev = at(&entry, "sha256").clone();
        self.snapshot.tail.clear();
        Ok(())
    }

    // eci_jobs.py: def _append(self, job, state, detail, request=None, attempt=None)
    fn append(
        &mut self,
        now: &Now,
        id: &str,
        attempt: usize,
        state: &str,
        detail: Value,
    ) -> JobResult<Value> {
        let mut body = self.header(now, "job");
        body.set("job_id", s(id));
        body.set("attempt", num(attempt));
        body.set("state", s(state));
        body.set("detail", detail);
        let (line, entry) = entry_line(&body);
        let before = self.snapshot.jobs.get(id);
        const APPEND_COPY_DEPTH: usize = 497;
        if before.is_some_and(|job| !copyable(job, APPEND_COPY_DEPTH))
            || !copyable(&entry, APPEND_COPY_DEPTH)
        {
            return Err(Refused::new(
                "recursion",
                "maximum recursion depth exceeded",
            ));
        }
        let job = apply(before, &entry).expect("illegal job transition");
        self.write(&line)?;
        self.snapshot.seq += 1;
        self.snapshot.prev = at(&entry, "sha256").clone();
        let result = view_at(&job, self.progress.as_ref(), STATUS_COPY_DEPTH);
        self.snapshot.jobs.set(id, job);
        result
    }

    // eci_jobs.py: def _append(self, job, state, detail, request=None, attempt=None)
    fn transition(&mut self, now: &Now, id: &str, state: &str, detail: Value) -> JobResult<Value> {
        let attempt = count(at(self.known(id)?, "attempt"));
        self.append(now, id, attempt, state, detail)
    }

    // eci_jobs.py: def _usable(self)
    fn usable(&self) -> JobResult<()> {
        if let Some(message) = self.snapshot.problem {
            return Err(Refused::new(
                if self.owner.is_some() {
                    "journal_unavailable"
                } else {
                    "not_owner"
                },
                message,
            ));
        }
        Ok(())
    }

    // eci_jobs.py: def _known(self, job_id)
    fn known(&self, id: &str) -> JobResult<&Value> {
        self.snapshot
            .jobs
            .get(id)
            .ok_or_else(|| Refused::new("unknown_job", "No job has this id."))
    }
}

// eci_jobs.py: def _append(self, job, state, detail, request=None, attempt=None)
fn explanation(message: &str) -> Value {
    Value::object(vec![("reason", s(message))])
}

// eci_jobs.py: def __init__(self, state_dir, *, policy=CLOSED, **options)
fn sample_paths(sets: &Value) -> Result<Value, JobError> {
    let invalid = || JobError::new("ValueError", "sample sets map an id to absolute file paths");
    let mut normalized = Value::Object(vec![]);
    if !sets.truthy() {
        return Ok(normalized);
    }
    let Value::Object(entries) = sets else {
        return Err(JobError::new(
            "AttributeError",
            format!(
                "'{}' object has no attribute 'items'",
                crate::inference_stats::type_name(sets)
            ),
        ));
    };
    for (name, files) in entries {
        let paths = match files {
            Array(items) => items.clone(),
            Value::Object(entries) => entries.iter().map(|(k, _)| s(k)).collect(),
            Value::String(chars) => json::text::characters(chars).map(Value::String).collect(),
            _ => {
                return Err(JobError::new(
                    "TypeError",
                    format!(
                        "'{}' object is not iterable",
                        crate::inference_stats::type_name(files)
                    ),
                ))
            }
        };
        let mut result = vec![];
        for path in &paths {
            let Value::String(p) = path else {
                return Err(JobError::new("TypeError",format!("argument should be a str or an os.PathLike object where __fspath__ returns a str, not '{}'",crate::inference_stats::type_name(path))));
            };
            result.push(s(posix_path::pure_text(p)));
        }
        if !name.as_str().is_some_and(sample_set_id)
            || paths.is_empty()
            || result.iter().any(|value| {
                let path = pytext(value);
                !path.starts_with("/") || path.split('/').any(|part| part == "..")
            })
        {
            return Err(invalid());
        }
        normalized.set(name, Array(result));
    }
    Ok(normalized)
}

impl Engine {
    // eci_jobs.py: def __init__(self, state_dir, *, policy=CLOSED, **options)
    pub fn new(dir: &Path, mut options: EngineOptions) -> Result<Self, JobError> {
        if !valid_path(dir) {
            return Err(JobError::new(
                "ValueError",
                "state directory must be an absolute path without parent segments",
            ));
        }
        options.sample_sets = sample_paths(&options.sample_sets)?;
        if dir.as_os_str().as_encoded_bytes().contains(&0) {
            return Err(JobError::new(
                "ValueError",
                "mkdir: embedded null character in path",
            ));
        }
        let directory = crate::bundle_nisi::pure_path(dir);
        let mut state = State::default();
        if let Err(error) = state.open(&directory, &options.now) {
            if !matches!(error.code, "journal_unavailable" | "not_owner") {
                return Err(JobError::new("RecursionError", error.message));
            }
        }
        Ok(Self {
            directory,
            options,
            state: Mutex::new(state),
            ready: Condvar::new(),
            running: Mutex::new(()),
        })
    }

    // eci_jobs.py: def __init__(self, state_dir, *, policy=CLOSED, **options)
    fn lock(&self) -> MutexGuard<'_, State> {
        let caller = thread::current().id();
        let mut state = self
            .state
            .lock()
            .and_then(|state| {
                self.ready.wait_while(state, |state| {
                    state.callback_owner.is_some_and(|owner| owner != caller)
                })
            })
            .unwrap_or_else(|error| {
                let mut state = error.into_inner();
                *state = State::default();
                state.snapshot.problem = Some("The job state is unknown.");
                self.state.clear_poison();
                self.ready.notify_all();
                state
            });
        state.check_owner();
        state
    }

    // eci_jobs.py: def __init__(self, state_dir, *, policy=CLOSED, **options) using threading.RLock
    fn callback<'a, T>(
        &'a self,
        mut state: MutexGuard<'a, State>,
        call: impl FnOnce() -> T,
    ) -> (MutexGuard<'a, State>, T) {
        let previous = state.callback_owner.replace(thread::current().id());
        drop(state);
        let result = crate::catch_panic(call);
        let mut state = self.lock();
        state.callback_owner = previous;
        if previous.is_none() {
            self.ready.notify_all();
        }
        match result {
            Ok(value) => (state, value),
            Err(panic) => {
                drop(state);
                std::panic::resume_unwind(panic)
            }
        }
    }

    // eci_jobs.py: def normalize_request(request, policy=CLOSED)
    pub fn policy_mut(&mut self) -> &mut Policy {
        &mut self.options.policy
    }

    // eci_jobs.py: def close(self)
    pub fn close(&self) {
        let mut state = self.lock();
        state.journal = None;
        state.owner = None;
        state
            .snapshot
            .problem
            .get_or_insert("The engine is closed.");
    }

    // eci_jobs.py: def status(self)
    pub fn status(&self) -> JobResult<Value> {
        self.status_at(STATUS_COPY_DEPTH)
    }

    // eci_jobs.py: def status(self)
    pub(crate) fn status_at(&self, copy_depth: usize) -> JobResult<Value> {
        let state = self.lock();
        let mut status = listing(
            &state.snapshot,
            state.progress.as_ref(),
            Some(state.owner.is_some()),
            copy_depth,
        )?;
        if state.snapshot.problem.is_none()
            && self.callback(state, || self.options.policy.gate_open()).1
        {
            status.set("gate", s("open"));
        }
        Ok(status)
    }

    // eci_jobs.py: def job(self, job_id)
    pub fn job(&self, id: &str) -> JobResult<Value> {
        self.job_at(id, STATUS_COPY_DEPTH)
    }

    // eci_jobs.py: def job(self, job_id)
    pub(crate) fn job_at(&self, id: &str, copy_depth: usize) -> JobResult<Value> {
        let state = self.lock();
        state.usable()?;
        view_at(state.known(id)?, state.progress.as_ref(), copy_depth)
    }

    // eci_jobs.py: def preview(self, request)
    pub fn preview(&self, request: &Value) -> JobResult<Value> {
        let state = self.lock();
        let normalized = normalize_request(request, &self.options.policy)?;
        let usable = state.usable();
        Ok(self
            .callback(state, || {
                self.preview_attempt(usable, &job_id_for(&normalized), 1, &normalized)
            })
            .1)
    }

    // eci_jobs.py: def preview_resume(self, job_id)
    pub fn preview_resume(&self, id: &str) -> JobResult<Value> {
        let state = self.lock();
        state.usable()?;
        let job = state.known(id)?;
        let attempt = count(at(job, "attempt"));
        if !RESUMABLE.contains(&text(at(job, "state"))) || attempt >= MAX_ATTEMPTS {
            return Err(NOT_RESUMABLE);
        }
        let request = at(job, "request").clone();
        Ok(self
            .callback(state, || {
                self.preview_attempt(Ok(()), id, attempt + 1, &request)
            })
            .1)
    }

    // eci_jobs.py: def _preview(self, job_id, attempt, request)
    fn preview_attempt(
        &self,
        usable: JobResult<()>,
        id: &str,
        attempt: usize,
        request: &Value,
    ) -> Value {
        let mut refusals = vec![];
        let mut refuse = |err: Refused| {
            refusals.push(Value::object(vec![
                ("code", s(err.code)),
                ("message", s(err.message)),
            ]))
        };
        for check in [
            usable,
            self.require_gate(),
            normalize_request(request, &self.options.policy).map(drop),
            self.target(request).map(drop),
            self.context(request),
            self.samples(request).map(|_| ()),
            self.require_parts(),
        ] {
            if let Err(err) = check {
                refuse(err);
            }
        }
        let mut planned = Null;
        let mut max = Null;
        if let Ok(files) = self.samples(request) {
            let planned_size = array(files)
                .iter()
                .map(job_path)
                .collect::<Result<Vec<_>, _>>()
                .and_then(|paths| (self.options.plan_size)(&paths, at(request, "count")));
            match catch_exception(planned_size) {
                Some(n) if fast::numeric(&n, &num(1), None, false, true).is_ok() => {
                    let value = int(&n);
                    max = Value::Integer(value.add(&value).lexeme());
                    planned = n;
                }
                _ => refuse(Refused::new(
                    "samples_unreadable",
                    "The sample set cannot be read or planned.",
                )),
            }
        }
        let effects = Value::object(vec![
            ("target", at(request, "target").clone()),
            ("sample_set", at(request, "sample_set").clone()),
            ("items_per_benchmark", at(request, "count").clone()),
            ("planned_requests", planned),
            ("max_requests", max),
            ("wall_budget_s", at(request, "wall_budget_s").clone()),
            ("starts_model", Bool(false)),
            ("lane_context_tokens", self.advertised_context(request)),
            (
                "writes",
                Array(vec![
                    s("job journal"),
                    s("job output directory"),
                    s("dataset, only for a valid complete record"),
                ]),
            ),
        ]);
        Value::object(vec![
            ("job_id", s(id)),
            ("attempt", num(attempt)),
            ("request", request.clone()),
            ("review_sha256", s(review_digest(id, attempt, request))),
            ("refusals", Array(refusals)),
            ("effects", effects),
        ])
    }

    // eci_jobs.py: def _require_gate(self)
    fn require_gate(&self) -> JobResult<()> {
        if self.options.policy.gate_open() {
            Ok(())
        } else {
            Err(Refused::new("gate_closed", "Check submission is closed."))
        }
    }

    // eci_jobs.py: def _require_parts(self)
    fn require_parts(&self) -> JobResult<()> {
        if self.options.runner.is_some() && self.options.sink.is_some() {
            Ok(())
        } else {
            Err(Refused::new(
                "not_configured",
                "No runner or no dataset sink is configured.",
            ))
        }
    }

    // eci_jobs.py: def _target(self, request)
    fn target(&self, request: &Value) -> JobResult<Value> {
        let lane = self.lane(request).unwrap_or(Null);
        let Value::String(base) = get(&lane, "base") else {
            return Err(Refused::new(
                "unknown_target",
                "The target lane is not in the registry.",
            ));
        };
        if url_split::urlsplit_text(base)
            .and_then(|parts| parts.port())
            .ok()
            .flatten()
            .is_some_and(|port| adapter::PROTECTED_PORTS.contains(&port))
        {
            return Err(Refused::new(
                "protected_port",
                "The target lane uses a protected port.",
            ));
        }
        adapter::validate_base_url_text(base).map_err(|_| {
            Refused::new(
                "invalid_target",
                "The target lane is not a loopback lane address.",
            )
        })?;
        if !at(request, "target")
            .as_str()
            .is_some_and(|target| self.options.policy.allowed_targets.contains(target))
        {
            return Err(Refused::new(
                "target_not_allowed",
                "The target lane is not an allowed check target.",
            ));
        }
        Ok(s(base))
    }

    // eci_jobs.py: def _lane(self, request)
    fn lane(&self, request: &Value) -> Option<Value> {
        let Array(lanes) = &mut catch_exception((self.options.targets.as_ref()?)())? else {
            return None;
        };
        let mut matches = lanes
            .drain(..)
            .filter(|lane| get(lane, "id") == at(request, "target"));
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    // eci_jobs.py: def _advertised_context(self, request)
    fn advertised_context(&self, request: &Value) -> Value {
        let lane = self.lane(request).unwrap_or(Null);
        match get(&lane, "contextTokens") {
            v @ Value::Integer(n) if !n.starts_with('-') => v.clone(),
            _ => Null,
        }
    }

    // eci_jobs.py: def _context(self, request)
    fn context(&self, request: &Value) -> JobResult<()> {
        let Some(lane) = self.lane(request) else {
            return Ok(());
        };
        if let Some(limit) = lane.get("contextTokens") {
            if !matches!(limit, Value::Integer(_))
                || int(at(request, "max_tokens")).compare(&int(limit)).is_gt()
            {
                return Err(Refused::new("context_exceeded","The reviewed max_tokens exceeds the lane's advertised context, or that context is not a valid number."));
            }
        }
        Ok(())
    }

    // eci_jobs.py: def _samples(self, request)
    fn samples(&self, request: &Value) -> JobResult<&Value> {
        self.options
            .sample_sets
            .get(pytext(at(request, "sample_set")))
            .ok_or_else(|| Refused::new("unknown_sample_set", "The sample set is not configured."))
    }

    // eci_jobs.py: def _reviewed(self, review, job_id, attempt, request)
    fn reviewed(review: &Value, id: &str, attempt: usize, request: &Value) -> JobResult<()> {
        if fast::fields(review, "reviewed review_sha256").is_err()
            || at(review, "reviewed") != &Bool(true)
        {
            return Err(Refused::new(
                "not_reviewed",
                "A reviewed submission is required.",
            ));
        }
        if at(review, "review_sha256") != &s(review_digest(id, attempt, request)) {
            return Err(Refused::new(
                "review_mismatch",
                "The review does not match this exact request and attempt.",
            ));
        }
        Ok(())
    }

    // eci_jobs.py: def _admit(self, request)
    fn admit<'a>(
        &'a self,
        state: MutexGuard<'a, State>,
        request: &Value,
    ) -> JobResult<MutexGuard<'a, State>> {
        let (state, decision) = self.callback(state, || {
            self.require_gate()?;
            self.target(request)?;
            self.context(request)?;
            self.samples(request)?;
            self.require_parts()
        });
        decision?;
        if pairs(&state.snapshot.jobs)
            .iter()
            .filter(|(_, j)| text(at(j, "state")) == "queued")
            .count()
            >= MAX_QUEUED
        {
            return Err(Refused::new("queue_full", "The check queue is full."));
        }
        if state.size > MAX_JOURNAL_BYTES - JOURNAL_RESERVE_BYTES {
            return Err(Refused::new("journal_full", "The job journal is full."));
        }
        Ok(state)
    }

    // eci_jobs.py: def submit(self, request, review)
    pub fn submit(&self, request: &Value, review: &Value) -> JobResult<Value> {
        let state = self.lock();
        state.usable()?;
        let normalized = normalize_request(request, &self.options.policy)?;
        let id = job_id_for(&normalized);
        Self::reviewed(review, &id, 1, &normalized)?;
        if let Some(job) = state.snapshot.jobs.get(&id) {
            return view_at(job, state.progress.as_ref(), STATUS_COPY_DEPTH);
        }
        let mut state = self.admit(state, &normalized)?;
        if pairs(&state.snapshot.jobs).len() >= MAX_JOBS {
            return Err(Refused::new(
                "journal_full",
                "The job journal holds its maximum number of jobs.",
            ));
        }
        let detail = Value::object(vec![
            ("request", normalized),
            ("review_sha256", at(review, "review_sha256").clone()),
        ]);
        state.append(&self.options.now, &id, 1, "queued", detail)
    }

    // eci_jobs.py: def resume(self, job_id, review)
    pub fn resume(&self, id: &str, review: &Value) -> JobResult<Value> {
        let state = self.lock();
        state.usable()?;
        let job = state.known(id)?;
        let attempt = count(at(job, "attempt"));
        let request = at(job, "request");
        if RESUMABLE.contains(&text(at(job, "state"))) && attempt < MAX_ATTEMPTS {
            Self::reviewed(review, id, attempt + 1, request)?;
            normalize_request(request, &self.options.policy)?;
            let request = request.clone();
            let mut state = self.admit(state, &request)?;
            return state.append(
                &self.options.now,
                id,
                attempt + 1,
                "queued",
                subset(review, "review_sha256"),
            );
        }
        if attempt > 1 {
            Self::reviewed(review, id, attempt, request)?;
            return view_at(job, state.progress.as_ref(), STATUS_COPY_DEPTH);
        }
        Err(NOT_RESUMABLE)
    }

    // eci_jobs.py: def cancel(self, job_id)
    pub fn cancel(&self, id: &str) -> JobResult<Value> {
        let mut state = self.lock();
        state.usable()?;
        let job = state.known(id)?;
        match text(at(job, "state")) {
            "queued" => state.transition(
                &self.options.now,
                id,
                "cancelled",
                explanation("Cancelled before the job started."),
            ),
            "running" if !at(job, "cancel_requested").truthy() => state.transition(
                &self.options.now,
                id,
                "running",
                Value::object(vec![("cancel_requested", Bool(true))]),
            ),
            "running" | "cancelled" => view_at(job, state.progress.as_ref(), STATUS_COPY_DEPTH),
            _ => Err(Refused::new(
                "not_cancellable",
                "Only a queued or running job can be cancelled.",
            )),
        }
    }

    // eci_jobs.py: def run_next(self)
    fn spec(&self, job: &Value) -> JobResult<Value> {
        let mut request = at(job, "request").clone();
        normalize_request(&request, &self.options.policy)?;
        let base = self.target(&request)?;
        self.context(&request)?;
        let files = self.samples(&request)?.clone();
        let id = at(job, "job_id");
        let output = self.directory.join("runs").join(text(id));
        request.set("base_url", base);
        request.set("sample_files", files);
        request.set(
            "output_dir",
            s(crate::python_str::fsdecode(output.as_os_str())),
        );
        request.set("job_id", id.clone());
        request.set("attempt", at(job, "attempt").clone());
        Ok(request)
    }

    // eci_jobs.py: def run_next(self)
    pub fn run_next(&self) -> JobResult<Value> {
        let running = match self.running.try_lock() {
            Err(TryLockError::WouldBlock) => {
                return Err(Refused::new("busy", "A check is already running."))
            }
            // This mutex holds only the single-run permit.
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Ok(lock) => lock,
        };
        let result = crate::catch_panic(|| self.run());
        if result.is_err() {
            self.close();
        }
        drop(running);
        result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    fn run(&self) -> JobResult<Value> {
        let now = &self.options.now;
        let clock = || frac(&Value::Float((self.options.clock)()));
        // A concurrent close must not admit another engine during the runner.
        let _owner;
        let (spec, started) = {
            let state = self.lock();
            state.usable()?;
            let Some((id, job)) = pairs(&state.snapshot.jobs)
                .iter()
                .find(|(_, j)| text(at(j, "state")) == "queued")
            else {
                return Ok(Null);
            };
            _owner = state.owner.clone();
            let id = id.as_str().expect("job id").to_owned();
            let job = job.clone();
            let (mut state, checked) = self.callback(state, || {
                self.require_gate()?;
                self.require_parts()?;
                Ok(self.spec(&job))
            });
            let spec = match checked? {
                Ok(spec) => spec,
                Err(err) => {
                    return state.transition(
                        now,
                        &id,
                        "failed",
                        failure(&format!("Refused at start: {}", err.code), Null),
                    )
                }
            };
            state.transition(
                now,
                &id,
                "running",
                Value::object(vec![("cancel_requested", Bool(false))]),
            )?;
            let (mut state, started) = self.callback(state, clock);
            state.usable()?;
            state.progress = Some(Value::object(vec![
                ("completed", num(0)),
                ("planned", Null),
            ]));
            (spec, started)
        };
        let id = text(at(&spec, "job_id"));
        let budget = frac(at(&spec, "wall_budget_s"));
        let expired = || clock().sub(&started).compare(&budget).is_ge();
        let should_stop = || {
            if at(self.lock().known(id).unwrap(), "cancel_requested").truthy() {
                Some("cancel")
            } else if expired() {
                Some("budget")
            } else {
                None
            }
        };
        let progress = |completed: &Value, planned: &Value| {
            if matches!(completed,Value::Integer(n) if !n.starts_with('-'))
                && matches!(planned, Value::Integer(_))
                && int(completed).compare(&int(planned)).is_le()
            {
                self.lock().progress = Some(Value::object(vec![
                    ("completed", completed.clone()),
                    ("planned", planned.clone()),
                ]));
            }
        };
        let result = job_path(at(&spec, "output_dir"))
            .and_then(|output| fs::create_dir_all(&output).map_err(|e| JobError::io(e, &output)))
            .and_then(|_| self.options.runner.as_ref().unwrap()(&spec, &should_stop, &progress));
        let mut state = self.lock();
        state.progress = None;
        state.usable()?;
        if matches!(&result,Err(e) if e.class=="KeyboardInterrupt") {
            state.transition(
                now,
                id,
                "interrupted",
                explanation("The runner was interrupted."),
            )?;
            return Err(Refused::new("interrupted", ""));
        }
        let job = state.known(id)?;
        if at(job, "cancel_requested").truthy() {
            return state.transition(
                now,
                id,
                "cancelled",
                explanation("Cancelled while running."),
            );
        }
        let request = at(job, "request").clone();
        let (state, expired) = self.callback(state, expired);
        state.usable()?;
        let (mut state, (next, detail)) =
            self.callback(state, || self.finish(&request, result, expired));
        state.transition(now, id, next, detail)
    }

    // eci_jobs.py: def _finish(self, job, record, failure, stopped, stop)
    fn finish(
        &self,
        request: &Value,
        output: Result<Value, JobError>,
        expired: bool,
    ) -> (&'static str, Value) {
        let record = match output {
            Ok(record) => record,
            Err(error) if error.class == "Stopped" => {
                let message = if expired {
                    "The wall budget ran out."
                } else {
                    "The runner stopped without a request."
                };
                return ("failed", failure(message, Null));
            }
            Err(error) => {
                let message = match (error.class, error.message.as_str()) {
                    ("ValidationError", Some(message)) if reason(&s(message)) == message => message,
                    _ => error.class,
                };
                return (
                    "failed",
                    failure(reason(&s(format!("Runner failed: {message}"))), Null),
                );
            }
        };
        if fast::validate_record(&record).is_err() {
            return (
                "failed",
                failure("The runner returned an invalid record.", Null),
            );
        }
        let benchmarks = array(at(&record, "benchmarks"));
        let result = Value::object(vec![
            ("record_id", at(&record, "record_id").clone()),
            ("post_decision", at(at(&record, "post"), "decision").clone()),
            (
                "benchmarks",
                Array(
                    benchmarks
                        .iter()
                        .map(|b| subset(b, "benchmark planned attempted stop_reason"))
                        .collect(),
                ),
            ),
        ]);
        if !bound(&record, request) {
            return (
                "failed",
                failure("The record does not match the reviewed request.", result),
            );
        }
        if benchmarks
            .iter()
            .any(|b| count(at(b, "attempted")) < count(at(b, "planned")))
        {
            return (
                "failed",
                failure("The check is incomplete; the checkpoint is kept.", result),
            );
        }
        if self.options.sink.as_ref().unwrap()(&record).is_err() {
            return (
                "failed",
                failure(
                    "The record could not be ingested; the dataset is unchanged.",
                    result,
                ),
            );
        }
        ("finished", Value::object(vec![("result", result)]))
    }
}

// eci_jobs.py: def _finish(self, job, record, failure, stopped, stop)
fn failure(message: &str, result: Value) -> Value {
    Value::object(vec![("reason", s(message)), ("result", result)])
}
