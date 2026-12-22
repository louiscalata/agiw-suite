use super::*;

pub struct DatasetSink {
    directory: PathBuf,
    now: Now,
    lock: Mutex<()>,
}

// eci_jobs.py: def __call__(self, record)
fn metadata(path: &Path) -> Result<Option<fs::Metadata>, JobError> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(JobError::io(e, path)),
    }
}

// eci_jobs.py: def __call__(self, record)
fn snapshot(info: &fs::Metadata) -> (u64, i64, i64) {
    (info.len(), info.mtime(), info.mtime_nsec())
}

// eci_jobs.py: def __call__(self, record)
fn document(path: &Path, info: Option<&fs::Metadata>) -> Result<Value, JobError> {
    let Some(info) = info else {
        return Ok(Value::object(vec![
            ("schema_version", num(1)),
            ("runs", Array(vec![])),
            ("items", Array(vec![])),
            ("fast_checks", Array(vec![])),
        ]));
    };
    if !info.is_file() || info.nlink() != 1 || info.len() > tuning::MAX_DATASET_BYTES {
        return Err(JobError::validation(
            "dataset.json must be a bounded regular file",
        ));
    }
    let doc = tuning::parse_json(&tuning::read_text(path, false)?, true)?;
    if get(&doc, "schema_version") != &num(1)
        || !matches!(get(&doc, "runs"), Array(_))
        || !matches!(get(&doc, "items"), Array(_))
        || doc
            .get("fast_checks")
            .is_some_and(|v| !matches!(v, Array(_)))
    {
        return Err(JobError::validation(
            "expected normalized dataset version 1",
        ));
    }
    Ok(doc)
}

// eci_jobs.py: def __call__(self, record)
fn publish(
    path: &Path,
    payload: &[u8],
    id: &Value,
    before: Option<&fs::Metadata>,
) -> Result<(), JobError> {
    let (temporary, mut stream) = loop {
        let temporary = path.with_file_name(format!(
            ".dataset-{}.json",
            crate::urandom::token_hex(4).map_err(JobError::entropy)?
        ));
        match OpenOptions::new()
            .create_new(true)
            .mode(0o600)
            .write(true)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(JobError::io(e, &temporary)),
        }
    };
    let replace = || {
        stream
            .write_all(payload)
            .and_then(|_| stream.sync_all())
            .map_err(|e| JobError::io(e, &temporary))?;
        drop(stream);
        const SINK_FRAMES: usize = 2;
        let data = tuning::ingest_at(
            std::slice::from_ref(&temporary),
            None,
            true,
            tuning::utc_now,
            SINK_FRAMES + 1,
        )?;
        if !array(at(&data, "fast_checks"))
            .iter()
            .any(|row| at(row, "record_id") == id)
        {
            return Err(JobError::validation(
                "the record was rejected by dataset validation",
            ));
        }
        if metadata(path)?.as_ref().map(snapshot) != before.map(snapshot) {
            return Err(JobError::validation(
                "dataset.json changed during ingestion; retry",
            ));
        }
        fs::rename(&temporary, path).map_err(|e| JobError::io(e, &temporary))
    };
    let result = replace();
    if result.is_err() {
        if let Err(error) = fs::remove_file(&temporary) {
            if error.kind() != ErrorKind::NotFound {
                return Err(JobError::io(error, &temporary));
            }
        }
    }
    result
}

impl DatasetSink {
    // eci_jobs.py: def __init__(self, directory, now=_utc_now)
    pub fn new(directory: &Path) -> Result<Self, JobError> {
        Self::with_clock(directory, Arc::new(utc_now))
    }

    // eci_jobs.py: def __init__(self, directory, now=_utc_now)
    pub fn with_clock(directory: &Path, now: Now) -> Result<Self, JobError> {
        if !valid_path(directory) {
            return Err(JobError::new(
                "ValueError",
                "dataset directory must be an absolute path without parent segments",
            ));
        }
        Ok(Self {
            directory: directory.to_owned(),
            now,
            lock: Mutex::new(()),
        })
    }

    // eci_jobs.py: def __call__(self, record)
    pub fn ingest(&self, record: &Value) -> Result<&'static str, JobError> {
        let record = fast::validate_record(record)?;
        let _guard = self.lock.lock().unwrap();
        let path = self
            .directory
            .canonicalize()
            .map_err(|e| JobError::io(e, &self.directory))?
            .join("dataset.json");
        let before = metadata(&path)?;
        let mut doc = document(&path, before.as_ref())?;
        let mut checks = doc
            .get("fast_checks")
            .map(array)
            .unwrap_or_default()
            .to_vec();
        let id = at(record, "record_id");
        for row in &checks {
            if get(row, "record_id") == id {
                tuning::ensure_finite(row)?;
                if fast::canonical(row) == fast::canonical(record) {
                    return Ok("present");
                }
                return Err(JobError::validation(
                    "a different record already uses this record id",
                ));
            }
        }
        checks.push(record.clone());
        let runs = array(at(&doc, "runs"));
        let computed = runs
            .iter()
            .filter(|row| get(row, "status") == &s("COMPUTED"))
            .count();
        let pairs = |n: usize| n * n.saturating_sub(1) / 2;
        if runs.len() + checks.len() > tuning::MAX_DATASET_RUNS
            || pairs(computed) + pairs(checks.len()) > tuning::MAX_DATASET_COMPARISON_PAIRS
        {
            return Err(JobError::validation(
                "the dataset would exceed the comparison limit",
            ));
        }
        doc.set("fast_checks", Array(checks));
        doc.set("ingested_at", stamp(self.now.as_ref()));
        tuning::ensure_finite(&doc)?;
        let mut payload = json::dumps(&doc, tuning::INDENT).into_bytes();
        payload.push(b'\n');
        if payload.len() as u64 > tuning::MAX_DATASET_BYTES {
            return Err(JobError::validation(
                "the dataset would exceed the size limit",
            ));
        }
        publish(&path, &payload, id, before.as_ref())?;
        Ok("added")
    }
}
