use crate::eci_fast_check::values::{get, int, number, without};
use crate::fleet_state::equal;
use crate::inference_collect::{iso, Outcome, ProbeError};
use crate::inference_stats::{record, records, required, type_name};
use crate::json::PyStr;
use crate::json::Value::{self, Array, Bool, Float, Integer, Null, Object};
use crate::live_feed_sources::OverlayActivity;
use crate::py_int::PyInt;
use crate::server::router_run_inventory;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub type Paths = Vec<(String, Vec<PathBuf>)>;
pub type Fingerprint = (i128, u64, u64);
pub type Fingerprints = Vec<(String, Vec<Option<Fingerprint>>)>;

const THREAD_FRAMES: usize = 3;
const SAMPLE_FRAMES: usize = THREAD_FRAMES + 1;
const OVERLAY_FRAMES: usize = SAMPLE_FRAMES + 1;

// live_feed.py: def _paths()
pub fn paths(home: &Path) -> Paths {
    let state = home.join(".local/state");
    let router = state.join("codemode-router");
    vec![
        ("jobs".into(), vec![state.join("chami-dispatch/jobs.jsonl")]),
        (
            "headless".into(),
            vec![state.join("codemode-online/mode.json")],
        ),
        (
            "router".into(),
            vec![
                router.join("active.json"),
                router.join("archive"),
                router.join("checkpoints"),
                state.join("codemode-nisi/pending.json"),
                router.join("active"),
                router.join("notes"),
                router.join("locks"),
                router.join("policy.json"),
                router.join("install-fence.json"),
            ],
        ),
    ]
}

// live_feed.py: def fingerprint(path)
pub fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let st = path.symlink_metadata().ok()?;
    let nanos = i128::from(st.mtime()) * 1_000_000_000 + i128::from(st.mtime_nsec());
    Some((nanos, st.size(), st.ino()))
}

// live_feed.py: def shift_ages(value, delta)
fn arithmetic(left: &Value, right: &Value, subtract: bool) -> Outcome<Value> {
    if ![left, right]
        .iter()
        .all(|v| matches!(v, Integer(_) | Float(_) | Bool(_)))
    {
        let op = if subtract { "-" } else { "+" };
        return Err(ProbeError {
            code: "TYPEERROR",
            message: format!(
                "unsupported operand type(s) for {op}: '{}' and '{}'",
                type_name(left),
                type_name(right)
            )
            .into(),
        });
    }
    if !matches!(left, Float(_)) && !matches!(right, Float(_)) {
        let whole = |v: &Value| match v {
            Bool(b) => PyInt::from_i128(i128::from(*b)),
            _ => int(v),
        };
        let (x, y) = (whole(left), whole(right));
        return Ok(Integer(
            if subtract { x.sub(&y) } else { x.add(&y) }.lexeme(),
        ));
    }
    let float = |v: &Value| match v {
        Bool(b) => Ok(f64::from(*b)),
        _ => number(v).map_err(|e| ProbeError {
            code: e.code,
            message: e.message.into(),
        }),
    };
    let (x, y) = (float(left)?, float(right)?);
    Ok(Float(if subtract { x - y } else { x + y }))
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn check_recursion(frames: usize) -> Outcome<()> {
    if frames > 1000 {
        return Err(ProbeError {
            code: "RECURSIONERROR",
            message: "maximum recursion depth exceeded".into(),
        });
    }
    Ok(())
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn copy_snapshot(snapshot: &Value) -> Outcome<Value> {
    const DEEPCOPY_FRAMES: usize = 2;
    let mut pending = vec![(snapshot, OVERLAY_FRAMES)];
    while let Some((value, caller_frames)) = pending.pop() {
        let frames = caller_frames + DEEPCOPY_FRAMES;
        check_recursion(frames)?;
        match value {
            Array(items) => pending.extend(items.iter().rev().map(|v| (v, frames))),
            Object(fields) => pending.extend(fields.iter().rev().map(|(_, v)| (v, frames))),
            _ => {}
        }
    }
    Ok(snapshot.clone())
}

// live_feed.py: def shift_ages(value, delta)
pub fn shift_ages<'a>(value: &'a mut Value, delta: &Value) -> Outcome<&'a mut Value> {
    let mut pending = vec![(None::<&PyStr>, &mut *value, OVERLAY_FRAMES)];
    while let Some((name, item, caller_frames)) = pending.pop() {
        if let Some(name) = name {
            let expires = name == "expiresInSeconds";
            if (expires || name == "ageSeconds" || name.ends_with("AgeSeconds"))
                && matches!(item, Integer(_) | Float(_))
            {
                let mut result = arithmetic(item, delta, expires)?;
                if let (true, Integer(_), Float(n)) = (expires, &*item, &result) {
                    if n.is_nan() {
                        return Err(ProbeError {
                            code: "VALUEERROR",
                            message: "cannot convert float NaN to integer".into(),
                        });
                    }
                    if n.is_infinite() {
                        return Err(ProbeError {
                            code: "OVERFLOWERROR",
                            message: "cannot convert float infinity to integer".into(),
                        });
                    }
                    result = Integer(PyInt::from_f64(*n).lexeme());
                }
                *item = result;
                continue;
            }
        }
        let frames = caller_frames + 1;
        check_recursion(frames)?;
        match item {
            Object(fields) => {
                for (name, child) in fields.iter_mut().rev() {
                    pending.push((Some(name), child, frames));
                }
            }
            Array(items) => pending.extend(items.iter_mut().rev().map(|v| (None, v, frames))),
            _ => {}
        }
    }
    Ok(value)
}

// live_feed.py: def _replace_sources(sources, fresh)
fn source_id(source: &Value) -> Outcome<&Value> {
    record(source)?;
    let id = get(source, "id");
    if matches!(id, Array(_) | Object(_)) {
        return Err(ProbeError {
            code: "TYPEERROR",
            message: format!("unhashable type: '{}'", type_name(id)).into(),
        });
    }
    Ok(id)
}

// live_feed.py: def _replace_sources(sources, fresh)
pub fn replace_sources(sources: &Value, fresh: &[Value]) -> Outcome<Value> {
    let ids = fresh.iter().map(source_id).collect::<Outcome<Vec<_>>>()?;
    let mut rows = Vec::new();
    for source in records(sources)? {
        let id = source_id(source)?;
        if !ids.iter().any(|other| equal(id, other)) {
            rows.push(source.clone());
        }
    }
    rows.extend_from_slice(fresh);
    Ok(Array(rows))
}

pub trait Sources: OverlayActivity {
    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn pair_snapshot(&mut self, now: &Value, refresh: bool) -> Outcome<Option<Value>>;
    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn pair_source(&mut self, pair: &Value) -> Outcome<Option<Value>>;
    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn windows_jobs(&mut self, now: &Value) -> Outcome<(Value, Value)>;
    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn windows_headless(&mut self, now: &Value) -> Outcome<Value>;
    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn observe_router(&mut self, now: &Value) -> Outcome<Value>;
    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn pipeline(&mut self, now: &Value, router: &Value) -> Outcome<(Value, Value)>;
    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn online_code_mode(&mut self, now: &Value, observed: &Value, router: &Value)
        -> Outcome<Value>;
    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn mark_live_route(
        &mut self,
        pipeline: &mut Value,
        source: &mut Value,
        mode: &mut Value,
    ) -> Outcome<()>;
    // server.py: def sample(store, stop, feed=None, ...)
    fn collect_activity(&mut self, evidence: Option<&Value>) -> Outcome<Value>;
}

pub struct LiveFeed<'a> {
    paths: Box<dyn Fn() -> Outcome<Paths> + 'a>,
    baseline: Fingerprints,
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn withdraw_claims(pair: &mut Value) -> Outcome<()> {
    pair.set("state", Value::string("unknown"));
    pair.set("reason", Value::string("cache-unavailable"));
    pair.set(
        "detail",
        Value::string("Cached PAIR readings are unavailable; current state unknown"),
    );
    let nodes = get(pair, "nodes");
    if nodes.truthy() {
        let mut rows = match nodes {
            Array(rows) => rows.clone(),
            Object(_) | Value::String(_) => {
                return Err(ProbeError {
                    code: "ATTRIBUTEERROR",
                    message: "'str' object has no attribute 'update'".into(),
                })
            }
            _ => {
                return Err(ProbeError {
                    code: "TYPEERROR",
                    message: format!("'{}' object is not iterable", type_name(nodes)).into(),
                })
            }
        };
        for row in &mut rows {
            if !matches!(row, Object(_)) {
                return Err(ProbeError {
                    code: "ATTRIBUTEERROR",
                    message: format!("'{}' object has no attribute 'update'", type_name(row))
                        .into(),
                });
            }
            row.set("residencyReason", Value::string("cache-unavailable"));
            row.set("pairClaimModelCount", Null);
            row.set("pairClaimLoadedCount", Null);
            row.set("pairClaimLoadedModels", Null);
        }
        pair.set("nodes", Array(rows));
    }
    Ok(())
}

impl<'a> LiveFeed<'a> {
    // live_feed.py: def __init__(self, paths=_paths)
    pub fn new(paths: impl Fn() -> Outcome<Paths> + 'a) -> Self {
        Self {
            paths: Box::new(paths),
            baseline: Vec::new(),
        }
    }

    // live_feed.py: def __init__(self, paths=_paths)
    pub fn from_home(home: &'a Path) -> Self {
        Self::new(move || Ok(paths(home)))
    }

    // live_feed.py: def fingerprints(self)
    pub fn fingerprints(&self) -> Outcome<Fingerprints> {
        Ok((self.paths)()?
            .into_iter()
            .map(|(group, paths)| (group, paths.iter().map(|path| fingerprint(path)).collect()))
            .collect())
    }

    // live_feed.py: def set_baseline(self, prints)
    pub fn set_baseline(&mut self, prints: Fingerprints) {
        self.baseline = prints;
    }

    // live_feed.py: def changed(self)
    pub fn changed(&self) -> Outcome<(Vec<String>, Fingerprints)> {
        let prints = self.fingerprints()?;
        let groups = prints
            .iter()
            .filter(|entry| !self.baseline.contains(entry))
            .map(|(name, _)| name.clone())
            .collect();
        Ok((groups, prints))
    }

    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    pub fn overlay(
        &self,
        snapshot: &Value,
        groups: &[String],
        now: Option<&Value>,
        readers: &mut impl Sources,
    ) -> Outcome<Value> {
        let now = now.cloned().unwrap_or_else(|| {
            Float(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("clock after epoch")
                    .as_secs_f64(),
            )
        });
        self.overlay_with_delta(snapshot, groups, now, readers)
            .map(|(data, _)| data)
    }

    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    pub(crate) fn overlay_with_delta(
        &self,
        snapshot: &Value,
        groups: &[String],
        now: Value,
        readers: &mut impl Sources,
    ) -> Outcome<(Value, Value)> {
        let mut data = copy_snapshot(snapshot)?;
        let delta = arithmetic(&now, required(&data, "sampledAt")?, true)?;
        if matches!(&delta, Integer(n) if n.starts_with('-'))
            || matches!(delta, Float(n) if n < 0.0)
        {
            return Err(ProbeError {
                code: "VALUEERROR",
                message: "snapshot is from the future".into(),
            });
        }
        shift_ages(&mut data, &delta)?;
        if !data.contains_key("liveGroups") && !data.contains_key("fullSampledAt") {
            data.set("fullSampledAt", required(&data, "sampledAt")?.clone());
        }
        data.set("sampledAt", now.clone());
        data.set("observedAt", iso(&now)?);
        let mut sources = data
            .get("sources")
            .cloned()
            .unwrap_or_else(|| Array(vec![]));
        if let Some(old @ Object(_)) = data.get("pair") {
            let pair = match readers.pair_snapshot(&now, false)? {
                Some(pair) => pair,
                None => {
                    let mut pair = old.clone();
                    withdraw_claims(&mut pair)?;
                    pair
                }
            };
            if let Some(row) = readers.pair_source(&pair)? {
                sources = replace_sources(&sources, &[row])?;
            }
            data.set("pair", pair);
        }
        let changed = |group| groups.iter().any(|g| g == group);
        if changed("jobs") {
            let (jobs, row) = readers.windows_jobs(&now)?;
            data.set("windowsJobs", jobs);
            sources = replace_sources(&sources, &[row])?;
        }
        if changed("headless") {
            if let Some(worker @ Object(_)) = data.get("windowsWorker") {
                let mut worker = worker.clone();
                worker.set("headless", readers.windows_headless(&now)?);
                data.set("windowsWorker", worker);
            }
        }
        if changed("router") {
            let router = readers.observe_router(&now)?;
            let (mut pipeline, mut row) = readers.pipeline(&now, &router)?;
            let mut mode = readers.online_code_mode(&now, get(&data, "observedAt"), &router)?;
            readers.mark_live_route(&mut pipeline, &mut row, &mut mode)?;
            data.set("pipeline", pipeline);
            data.set("onlineCodeMode", mode);
            // Inventory checks the marked pipeline against its refreshed router source.
            data.set("sources", replace_sources(&sources, &[row])?);
            let inventory = router_run_inventory(&data, &readers.last_router_observation())?;
            let activity = readers.collect_overlay_activity(&now, &inventory)?;
            data.set("activity", without(&activity, "sources"));
            sources = replace_sources(
                get(&data, "sources"),
                records(required(&activity, "sources")?)?,
            )?;
        }
        data.set("sources", sources);
        let mut groups = groups.to_vec();
        groups.sort();
        data.set(
            "liveGroups",
            Array(groups.into_iter().map(Value::string).collect()),
        );
        Ok((data, delta))
    }
}
