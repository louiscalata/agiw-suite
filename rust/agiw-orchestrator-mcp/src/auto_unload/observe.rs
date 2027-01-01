use super::*;
use crate::py_int::PyInt;

pub(super) struct Track {
    model: Option<String>,
    last_active: f64,
    last_seen: f64,
    ttl: Option<String>,
}

#[derive(Clone)]
pub(super) struct Candidate {
    pub model: String,
    pub instance: String,
    pub idle: f64,
    pub eta: i128,
    pub blocked: Option<&'static str>,
    pub tight: bool,
}

impl Candidate {
    // auto_unload.py: def _observe(self, snapshot, mono, threshold, normal)
    pub(super) fn value(&self) -> Value {
        Value::object(vec![
            ("model", Value::string(&self.model)),
            ("instanceId", Value::string(&self.instance)),
            (
                "idleSeconds",
                Value::Integer(PyInt::from_f64(self.idle).lexeme()),
            ),
            ("eta", Value::integer(self.eta)),
            ("blocked", optional(self.blocked)),
        ])
    }
}

#[derive(Default)]
struct Inventory<'a> {
    lists: HashMap<&'a str, Vec<&'a [Value]>>,
    ttl: HashMap<(&'a str, &'a str), Option<&'a str>>,
    embedding: HashSet<&'a str>,
}

impl Inventory<'_> {
    // auto_unload.py: def _instance_confirmed(lists, key, instance)
    fn instance_confirmed(&self, key: &str, instance: &str) -> bool {
        self.lists.get(key).is_some_and(|lists| {
            lists.len() == 1 && lists[0].iter().any(|id| string(id) == Some(instance))
        })
    }
}

// auto_unload.py: def _inventory(rows)
fn inventory(rows: &[Value]) -> Inventory<'_> {
    let mut result = Inventory::default();
    for row in rows {
        if string(field(row, "host")) != Some("mac") {
            continue;
        }
        let Some(key) = string(field(row, "modelKey")) else {
            continue;
        };
        if let Some(ids) = array(field(row, "loadedInstanceIds")) {
            result.lists.entry(key).or_default().push(ids);
        }
        let metadata = field(row, "metadata");
        if names_embedding(field(metadata, "type")) {
            result.embedding.insert(key);
        }
        for item in array(field(metadata, "loadedInstances")).unwrap_or_default() {
            if let Some(id) = string(field(item, "id")) {
                let ttl = match field(item, "remainingTtlSeconds") {
                    Value::Integer(text) if !text.starts_with('-') => Some(text.as_str()),
                    _ => None,
                };
                result.ttl.entry((key, id)).or_insert(ttl);
            }
        }
    }
    result
}

// auto_unload.py: def _protected(self, row, protect)
fn protected(row: &Value, protect: &HashSet<String>) -> bool {
    ["modelKey", "id", "instanceId"]
        .into_iter()
        .filter_map(|key| string(field(row, key)))
        .any(|name| {
            let folded = casefold(name);
            protect.contains(&folded)
                || folded.rsplit_once(':').is_some_and(|(base, suffix)| {
                    (1..=4).contains(&suffix.len())
                        && suffix.bytes().all(|b| b.is_ascii_digit())
                        && protect.contains(base)
                })
        })
}

fn known_idle(row: &Value) -> bool {
    number(field(row, "ageSeconds")).is_some_and(|age| (0.0..=FRESH_SECONDS).contains(&age))
        && string(field(row, "state")) == Some("idle")
        && matches!(field(row, "queued"), Value::Integer(s) if s == "0")
}

impl Engine {
    pub(super) fn interrupt_idle(&mut self, snapshot: &Value, mono: f64) {
        for row in array(field(snapshot, "models")).unwrap_or_default() {
            if string(field(row, "host")) != Some("mac")
                || string(field(row, "source")) != Some("lms-ps")
            {
                continue;
            }
            if let Some(track) = string(field(row, "id")).and_then(|id| self.tracks.get_mut(id)) {
                if !known_idle(row) || track.model.as_deref() != model_id(field(row, "modelKey")) {
                    track.last_active = track.last_active.max(mono);
                }
            }
        }
    }

    // auto_unload.py: def _observe(self, snapshot, mono, threshold, normal)
    pub(super) fn observe(
        &mut self,
        snapshot: &Value,
        mono: f64,
        threshold: i128,
        normal: i128,
    ) -> Result<Vec<Candidate>, Error> {
        let rows = array(field(snapshot, "models")).expect("live model inventory");
        let protect = self.protect_list().iter().map(|s| casefold(s)).collect();
        let inventory = inventory(rows);
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for row in rows {
            if string(field(row, "host")) != Some("mac")
                || string(field(row, "source")) != Some("lms-ps")
                || field(row, "loaded") != &Value::Bool(true)
            {
                continue;
            }
            let Some(instance) = model_id(field(row, "id")) else {
                continue;
            };
            if !seen.insert(instance) {
                continue;
            }
            let key = model_id(field(row, "modelKey"));
            let state = field(row, "state");
            let queued = field(row, "queued");
            let known_idle = known_idle(row);
            let track = self.tracks.entry(instance.to_owned()).or_insert(Track {
                model: None,
                last_active: mono,
                last_seen: mono,
                ttl: None,
            });
            if track.model.as_deref() != key {
                track.model = key.map(str::to_owned);
                track.last_active = mono;
                track.ttl = None;
            }
            let ttl = key.and_then(|k| inventory.ttl.get(&(k, instance)).copied().flatten());
            let refreshed = ttl
                .zip(track.ttl.as_deref())
                .is_some_and(|(now, previous)| (now.len(), now) > (previous.len(), previous));
            track.ttl = ttl.map(str::to_owned);
            if !known_idle || refreshed || mono - track.last_seen > OBSERVATION_GAP_SECONDS {
                track.last_active = mono;
            }
            track.last_seen = mono;
            if protected(row, &protect) {
                continue;
            }
            let embedding = key.is_some_and(|k| {
                inventory.embedding.contains(k) || names_embedding(field(row, "modelKey"))
            }) || names_embedding(field(row, "id"));
            let limit = if embedding { normal } else { threshold };
            let idle = (mono - track.last_active).max(0.0);
            let blocked = if !known_idle {
                hashable(state)?;
                if matches!(string(state), Some("generating" | "busy" | "processing"))
                    || (nonnegative(queued) && queued.truthy())
                {
                    Some("busy")
                } else {
                    Some("activity or queue state unknown")
                }
            } else if string(field(row, "instanceId")) != Some(instance) {
                Some("loaded-instance id unknown")
            } else if let Some(key) = key {
                if !inventory.instance_confirmed(key, instance) {
                    Some("instance not confirmed by LM Studio inventory")
                } else if [instance, &format!("key:{key}")].iter().any(|id| {
                    self.cooldown
                        .get(*id)
                        .is_some_and(|at| mono - at < COOLDOWN_SECONDS)
                }) {
                    Some("auto-unloaded less than 2 min ago")
                } else {
                    None
                }
            } else {
                Some("model key unknown")
            };
            if !idle.is_finite() {
                return Err(Error {
                    code: "OVERFLOWERROR",
                    message: "cannot convert float infinity to integer".into(),
                });
            }
            candidates.push(Candidate {
                model: key.unwrap_or(instance).to_owned(),
                instance: instance.to_owned(),
                idle: idle.trunc(),
                eta: (limit as f64 - idle).max(0.0).ceil() as i128,
                blocked,
                tight: limit < normal,
            });
        }
        self.tracks.retain(|id, _| seen.contains(id.as_str()));
        candidates.sort_by(|a, b| {
            b.idle
                .total_cmp(&a.idle)
                .then_with(|| a.instance.cmp(&b.instance))
        });
        Ok(candidates)
    }
}
