use crate::json::{PyStr, Value};
use crate::mem_guard_common::{bytes_or_none, clean_text, gb, int_in, number, py_unicode};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

const LLM_TOKENS: &[&str] = &["lm studio", "lmstudio", "bionic", "llama", "mlx"];
const BROWSER_TOKENS: &[&str] = &["safari", "webkit", "chrome", "firefox"];

// mem_guard_consumers.py: def group_of(comm)
pub fn group_of(comm: &str) -> &'static str {
    let low = comm.to_lowercase();
    let base = low.rsplit('/').next().expect("basename");
    if low.contains("/coresimulator/") {
        "ios-simulator"
    } else if base == "lms" || LLM_TOKENS.iter().any(|&token| low.contains(token)) {
        "llm-server"
    } else if low.contains("codex") {
        "codex"
    } else if low.contains("claude") {
        "claude"
    } else if BROWSER_TOKENS.iter().any(|&token| low.contains(token)) {
        "browser"
    } else {
        "other"
    }
}

// mem_guard_consumers.py: def _weight(row)
pub fn weight(row: &Value) -> i128 {
    ["residentBytes", "loadedModelBytes", "gpuAllocBytes"]
        .map(|key| int_in(row.get(key), i128::MIN, i128::MAX).unwrap_or(0))
        .into_iter()
        .max()
        .expect("three weight fields")
}

// mem_guard_consumers.py: def _loaded_mac_models(models)
fn loaded_on_mac(model: &Value) -> bool {
    model.get("loaded") == Some(&Value::Bool(true))
        && !model
            .get("representedByInstances")
            .is_some_and(Value::truthy)
        && model
            .get("host")
            .is_none_or(|host| matches!(host, Value::String(s) if s == "mac"))
}

// mem_guard_consumers.py: def _loaded_model_ids(models)
pub fn loaded_model_ids(models: Option<&[Value]>) -> Vec<String> {
    models
        .unwrap_or_default()
        .iter()
        .filter(|model| loaded_on_mac(model))
        .map(|model| clean_text(model.get("id"), 120))
        .filter(|name| !name.is_empty())
        .take(8)
        .collect()
}

// mem_guard_consumers.py: def _loaded_mac_models(models)
pub fn loaded_mac_models(models: &[Value]) -> (usize, Option<i128>) {
    let mut count = 0;
    let mut total = Some(0);
    for model in models.iter().filter(|model| loaded_on_mac(model)) {
        count += 1;
        let size = bytes_or_none(model.get("sizeBytes")).filter(|&size| size != 0);
        total = total.zip(size).map(|(sum, size)| sum + size);
    }
    (count, total)
}

// mem_guard_consumers.py: def group_consumers(rows, *, models=None, simulators=None, gpu_alloc_bytes=None, top_other=3)
pub fn group_consumers(
    rows: &[(i128, i128, String)],
    models: Option<&[Value]>,
    simulators: Option<&[PyStr]>,
    gpu_alloc_bytes: Option<&Value>,
    top_other: i128,
) -> Vec<Value> {
    decorate_consumers(
        &group_rows(rows, top_other),
        models,
        simulators,
        gpu_alloc_bytes,
    )
}

// mem_guard_consumers.py: def decorate_consumers(base, *, models=None, simulators=None, gpu_alloc_bytes=None)
pub fn decorate_consumers(
    base: &[Value],
    models: Option<&[Value]>,
    simulators: Option<&[PyStr]>,
    gpu_alloc_bytes: Option<&Value>,
) -> Vec<Value> {
    let mut out = base.to_vec();
    let devices = simulators.unwrap_or_default();
    for row in &mut out {
        match row.get("group").expect("grouped row") {
            Value::String(group) if group == "ios-simulator" && !devices.is_empty() => {
                let names = PyStr::join(&devices[..devices.len().min(3)], ", ");
                let label = PyStr::from("iOS Simulators (") + &names + ")";
                row.set(
                    "devices",
                    Value::Array(devices.iter().map(Value::string).collect()),
                );
                row.set("label", Value::string(crate::json::text::take(&label, 80)));
            }
            Value::String(group) if group == "llm-server" => {
                if let Some(models) = models {
                    let loaded = loaded_model_ids(Some(models));
                    if !loaded.is_empty() {
                        row.set(
                            "models",
                            Value::Array(loaded.into_iter().map(Value::string).collect()),
                        );
                    }
                    let (count, total) = loaded_mac_models(models);
                    row.set("loadedModelCount", Value::integer(count as i128));
                    if count != 0 {
                        row.set(
                            "loadedModelBytes",
                            total.map_or(Value::Null, Value::integer),
                        );
                    }
                } else if let Some(gpu) = bytes_or_none(gpu_alloc_bytes).filter(|&n| n != 0) {
                    row.set("gpuAllocBytes", Value::integer(gpu));
                }
            }
            _ => {}
        }
    }
    out.sort_by_key(|row| Reverse(weight(row)));
    out
}

// mem_guard_consumers.py: def _group_rows(rows, top_other=3)
pub fn group_rows(rows: &[(i128, i128, String)], top_other: i128) -> Vec<Value> {
    let mut groups = Vec::new();
    let mut others = Vec::new();
    let mut indices = HashMap::new();
    for (_, rss, comm) in rows {
        let group = group_of(comm);
        let label = match group {
            "ios-simulator" => "iOS Simulators".to_string(),
            "llm-server" => "Local LLM server".to_string(),
            "codex" => "Codex".to_string(),
            "claude" => "Claude".to_string(),
            "browser" => "Browsers".to_string(),
            "other" => {
                let name = comm.rsplit('/').next().expect("basename");
                let name = clean_text(Some(&Value::string(name)), 60);
                if name.is_empty() {
                    "unknown".to_string()
                } else {
                    name
                }
            }
            _ => unreachable!("unknown group"),
        };
        let dest = if group == "other" {
            &mut others
        } else {
            &mut groups
        };
        let index = *indices.entry((group, label.clone())).or_insert_with(|| {
            dest.push((group, label, 0i128, 0i128));
            dest.len() - 1
        });
        let (_, _, resident, count) = &mut dest[index];
        *resident += rss;
        *count += 1;
    }
    others.sort_by_key(|row| Reverse(row.2));
    groups.extend(
        others
            .into_iter()
            .take(usize::try_from(top_other.max(0)).unwrap_or(usize::MAX)),
    );
    let mut out: Vec<_> = groups
        .into_iter()
        .map(|(group, label, resident, count)| {
            Value::object(vec![
                ("group", Value::string(group)),
                ("label", Value::string(label)),
                ("residentBytes", Value::integer(resident)),
                ("processCount", Value::integer(count)),
            ])
        })
        .collect();
    out.sort_by_key(|row| Reverse(weight(row)));
    out
}

// mem_guard_consumers.py: def describe_consumer(row)
pub fn describe_consumer(row: &Value) -> PyStr {
    let label = py_unicode(row.get("label"));
    let resident = number(row.get("residentBytes"));
    let mut text = label + " about " + gb(resident).as_str();
    if let Some(count) = int_in(row.get("loadedModelCount"), 1, 1 << 16) {
        let plural = if count == 1 { "" } else { "s" };
        let size = match bytes_or_none(row.get("loadedModelBytes")) {
            Some(n) => format!("{} file size", gb(Some(n as f64))),
            None => "size unknown".to_string(),
        };
        text.push_str(&format!(" ({count} loaded model{plural}, {size})"));
    }
    if row.get("gpuAllocBytes").is_some_and(Value::truthy) {
        let gpu = gb(number(row.get("gpuAllocBytes")));
        text.push_str(&format!(" (+ Mac GPU allocation {gpu}, all apps)"));
    }
    text
}

// mem_guard_consumers.py: def _route_roles(route_pair)
fn casefold(text: &str) -> String {
    let mut folded = String::new();
    for ch in text.chars() {
        match ch {
            '\u{131}' => folded.push(ch),
            '\u{1e9e}' => folded.push_str("ss"),
            '\u{13a0}'..='\u{13f5}' | '\u{13f8}'..='\u{13fd}' | '\u{ab70}'..='\u{abbf}' => {
                folded.extend(ch.to_uppercase());
            }
            _ => folded.extend(ch.to_uppercase().flat_map(char::to_lowercase)),
        }
    }
    folded
}

// mem_guard_consumers.py: def _route_roles(route_pair)
pub fn route_roles(route_pair: Option<&Value>) -> HashMap<String, &'static str> {
    let mut roles = HashMap::new();
    if let Some(Value::Object(pairs)) = route_pair {
        for (name, role) in pairs {
            let role = match role {
                Value::String(s) if s == "author" => "author",
                Value::String(s) if s == "reviewer" => "reviewer",
                _ => continue,
            };
            let key = casefold(&clean_text(Some(&Value::string(name)), 120));
            if !key.is_empty() {
                roles.insert(key, role);
            }
        }
    }
    roles
}

// mem_guard_consumers.py: def _route_candidates(models)
pub fn route_candidates<'a>(models: impl IntoIterator<Item = &'a Value>) -> HashSet<PyStr> {
    models
        .into_iter()
        .filter(|model| loaded_on_mac(model))
        .map(|model| {
            py_unicode(
                model
                    .get("modelKey")
                    .filter(|key| key.truthy())
                    .or_else(|| model.get("id")),
            )
        })
        .filter(|id| !id.to_lowercase().contains("embed"))
        .collect()
}

// mem_guard_consumers.py: def suggestions(consumers, models=None, paused_count=0, *, route_pair=None, route_live=False)
pub fn suggestions(
    consumers: &[Value],
    models: Option<&[Value]>,
    paused_count: usize,
    route_pair: Option<&Value>,
    route_live: bool,
) -> Vec<String> {
    let roles = route_roles(route_pair);
    let mut untagged = Vec::new();
    let mut tagged = Vec::new();
    for row in consumers {
        if matches!(row.get("group"), Some(Value::String(s)) if s == "ios-simulator") {
            untagged.push((
                weight(row),
                "Shut down unused iOS Simulators (`xcrun simctl shutdown all`)".to_string(),
            ));
        }
    }
    let models = models.unwrap_or_default();
    for model in models {
        if !loaded_on_mac(model)
            || !matches!(model.get("state"), Some(Value::String(s)) if s == "idle")
        {
            continue;
        }
        let name = clean_text(model.get("id"), 120);
        if name.is_empty() {
            continue;
        }
        let size = bytes_or_none(model.get("sizeBytes")).unwrap_or(0);
        let text = format!("Unload idle model {name} from the monitor");
        if route_live {
            tagged.push((
                size,
                text + " (a Nisi route is running: unloading can stop it)",
            ));
        } else if let Some(role) = roles.get(&casefold(&name)) {
            let remaining =
                route_candidates(models.iter().filter(|other| !std::ptr::eq(*other, model)));
            let effect = if remaining.len() >= 2 {
                "Mac edit routes switch to another loaded model"
            } else {
                "Mac edit routes stop until it is reloaded"
            };
            tagged.push((size, format!("{text} (Nisi {role}: {effect})")));
        } else {
            untagged.push((size, text));
        }
    }
    untagged.sort_by_key(|item| Reverse(item.0));
    tagged.sort_by_key(|item| Reverse(item.0));
    let mut tips: Vec<_> = untagged
        .into_iter()
        .chain(tagged)
        .map(|(_, text)| text)
        .collect();
    if paused_count != 0 {
        let plural = if paused_count == 1 { "" } else { "s" };
        tips.push(format!("{paused_count} background job{plural} paused"));
    }
    tips
}
