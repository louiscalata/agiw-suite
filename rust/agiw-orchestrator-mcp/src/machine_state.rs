use crate::json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const CLOCK_SKEW_SECONDS: f64 = 1.0;
pub const PEER_FUTURE_SKEW: f64 = 2.0;
pub const FRESH_SECONDS: [(&str, f64); 3] = [("mac", 3.0), ("windows", 30.0), ("linux", 30.0)];
pub const TRUST_LEVELS: [&str; 4] = ["local", "authenticated", "share-reported", "unverified"];
pub const UNKNOWN_REASONS: [&str; 18] = [
    "not_observed",
    "unavailable",
    "timeout",
    "refused",
    "non_json",
    "oversize",
    "schema_invalid",
    "stale",
    "clock_skew",
    "host_key_mismatch",
    "share_unmounted",
    "asleep",
    "untrusted",
    "unverified",
    "not_connected",
    "identity_mismatch",
    "read_error",
    "not_configured",
];
pub const EXPECTED_PEER_PLATFORMS: [&str; 1] = ["windows"];

// machine_state.py: def finite_number(value)
pub fn finite_number(value: &Value) -> bool {
    match value {
        Value::Integer(v) => v.parse::<f64>().is_ok_and(f64::is_finite),
        Value::Float(v) => v.is_finite(),
        _ => false,
    }
}

// machine_state.py: def platform_name(value)
pub fn platform_name(value: &Value) -> Value {
    match value {
        Value::String(v) if v == "mac" || v == "macos" => Value::string("mac"),
        Value::String(v) if FRESH_SECONDS.iter().any(|(key, _)| *key == v) => value.clone(),
        _ => Value::Null,
    }
}

// machine_state.py: def utc_iso(seconds)
pub fn utc_iso(seconds: f64) -> String {
    assert!(
        seconds.is_finite() && (-62_135_596_800.0..253_402_300_800.0).contains(&seconds),
        "datetime timestamp out of range"
    );
    let whole = seconds.floor();
    let micros = (seconds.rem_euclid(1.0) * 1_000_000.0).round_ties_even() as i64;
    let carry = i64::from(micros == 1_000_000);
    let micros = if carry == 1 { 0 } else { micros };
    let c = crate::civil_time::from_unix_seconds(whole as i64 + carry);
    let base = format!(
        "{}T{:02}:{:02}:{:02}",
        c.day_text(),
        c.hour,
        c.minute,
        c.second
    );
    if micros == 0 {
        format!("{base}Z")
    } else {
        format!("{base}.{micros:06}Z")
    }
}

// machine_state.py: def utc_iso_milliseconds(ts: float) -> str
pub fn utc_iso_milliseconds(ts: f64) -> String {
    assert!(
        ts.is_finite() && (-62_135_596_800.0..253_402_300_800.0).contains(&ts),
        "gmtime argument out of range"
    );
    let sec = ts.floor() as i64;
    let c = crate::civil_time::from_unix_seconds(sec);
    format!(
        "{}T{:02}:{:02}:{:02}.{:03}Z",
        c.day_text(),
        c.hour,
        c.minute,
        c.second,
        (ts.rem_euclid(1.0) * 1000.0) as i64
    )
}

// machine_state.py: def find_jaryo_root(source_file: str | Path) -> Path
pub fn find_jaryo_root(source_file: &Path) -> PathBuf {
    let source = if source_file.is_absolute() {
        source_file.to_path_buf()
    } else {
        std::env::current_dir().expect("cwd").join(source_file)
    };
    let source = resolve_path(&source);
    let here = source.parent().unwrap_or(Path::new("/"));
    for candidate in [
        here.join("jaryo"),
        here.parent().unwrap_or(Path::new("/")).join("jaryo"),
        here.parent()
            .unwrap_or(Path::new("/"))
            .parent()
            .unwrap_or(Path::new("/"))
            .join("jaryo"),
    ] {
        if candidate.join("tokens.json").is_file() {
            return candidate;
        }
    }
    here.join("jaryo")
}

// machine_state.py: def observation_age(report, now)
pub fn observation_age(report: &Value, now: f64) -> Option<Value> {
    if let Some(stamp) = report
        .get("observedAt")
        .filter(|v| !matches!(v, Value::Null))
    {
        let Value::String(stamp) = stamp else {
            return None;
        };
        let observed = parse_iso_timestamp(stamp)?;
        let age = now - observed;
        return age.is_finite().then_some(Value::Float(age));
    }
    let age = report.get("ageSeconds")?;
    match age {
        Value::Float(v) if v.is_finite() => Some(Value::Float(*v)),
        Value::Integer(v) => v
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(|_| Value::Integer(v.clone())),
        _ => None,
    }
}

// machine_state.py: def observation_age(report, now)
fn parse_iso_timestamp(s: &str) -> Option<f64> {
    let s = s
        .strip_suffix('Z')
        .map(|v| format!("{v}+00:00"))
        .unwrap_or_else(|| s.to_string());
    let split = s
        .char_indices()
        .skip(10)
        .find(|(_, c)| *c == '+' || *c == '-')?
        .0;
    let (date, zone) = s.split_at(split);
    let mut dt = date.split('T');
    let d = dt.next()?;
    let t = dt.next()?;
    if dt.next().is_some() {
        return None;
    }
    let mut dp = d.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let mo: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() {
        return None;
    }
    let mut tp = t.split(':');
    let h: i64 = tp.next()?.parse().ok()?;
    let min: i64 = tp.next()?.parse().ok()?;
    let sec: f64 = tp.next()?.parse().ok()?;
    if tp.next().is_some() || h > 23 || min > 59 || !(0.0..60.0).contains(&sec) {
        return None;
    }
    let mut zp = zone[1..].split(':');
    let oh: i64 = zp.next()?.parse().ok()?;
    let om: i64 = zp.next()?.parse().ok()?;
    if zp.next().is_some() || oh > 23 || om > 59 {
        return None;
    }
    let days = days_from_civil(y, mo, day)?;
    let local = (days * 86400 + h * 3600 + min * 60) as f64 + sec;
    let offset = (oh * 3600 + om * 60) as f64 * if zone.starts_with('-') { -1.0 } else { 1.0 };
    Some(local - offset)
}
// machine_state.py: def observation_age(report, now)
fn days_from_civil(y: i64, m: u32, d: u32) -> Option<i64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    Some(era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468)
}

// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
pub fn machine_summary(
    host: Value,
    platform: &Value,
    report: Option<&Value>,
    now: f64,
    trust: &str,
    reason: Option<&str>,
    fresh_seconds: Option<&Value>,
) -> Value {
    let platform = platform_name(platform);
    let p = match &platform {
        Value::String(s) => Some(s.clone()),
        _ => None,
    };
    let window = fresh_seconds
        .filter(|v| finite_number(v) && number(Some(v)).is_some_and(|n| n > 0.0))
        .cloned()
        .or_else(|| {
            p.as_deref().and_then(|s| {
                FRESH_SECONDS
                    .iter()
                    .find(|(k, _)| *k == s)
                    .map(|(_, v)| Value::Float(*v))
            })
        });
    let normalized_trust = if TRUST_LEVELS.contains(&trust) {
        trust
    } else {
        "unverified"
    };
    let mut fields = vec![
        ("id", host.clone()),
        ("host", host),
        ("platform", platform),
        ("state", Value::string("unknown")),
        (
            "reasonCode",
            Value::string(
                reason
                    .filter(|r| UNKNOWN_REASONS.contains(r))
                    .unwrap_or("not_observed"),
            ),
        ),
        ("trust", Value::string(normalized_trust)),
        ("observedAt", Value::Null),
        ("ageSeconds", Value::Null),
        ("freshForSeconds", window.clone().unwrap_or(Value::Null)),
        ("modelsComplete", Value::Bool(false)),
        ("loadedCount", Value::Null),
        ("busyCount", Value::Null),
        ("promptTokensPerSecond", Value::Null),
        ("generationTokensPerSecond", Value::Null),
        ("handsOff", Value::Null),
    ];
    let Some(report @ Value::Object(_)) = report else {
        return Value::object(fields);
    };
    let observed = report.get("observedAt").cloned().unwrap_or(Value::Null);
    let age = observation_age(report, now);
    fields
        .iter_mut()
        .find(|(k, _)| *k == "observedAt")
        .expect("field")
        .1 = observed;
    fields
        .iter_mut()
        .find(|(k, _)| *k == "ageSeconds")
        .expect("field")
        .1 = age.as_ref().map_or(Value::Null, |a| {
        if numeric(a).is_some_and(|n| n <= 0.0) {
            Value::Float(0.0)
        } else {
            a.clone()
        }
    });
    let mut why = reason.map(|r| {
        if UNKNOWN_REASONS.contains(&r) {
            r
        } else {
            "unavailable"
        }
    });
    if why.is_none() {
        why = Some(if p.is_none() || age.is_none() || !now.is_finite() {
            "schema_invalid"
        } else if age.as_ref().and_then(numeric).unwrap_or(0.0) < -PEER_FUTURE_SKEW {
            "clock_skew"
        } else if window
            .as_ref()
            .and_then(numeric)
            .is_some_and(|w| age.as_ref().and_then(numeric).unwrap_or(0.0) > w)
        {
            "stale"
        } else if normalized_trust == "unverified"
            || (p.as_deref() != Some("windows") && normalized_trust == "share-reported")
        {
            "untrusted"
        } else if !matches!(report.get("health"),Some(Value::String(h)) if ["ok","degraded","down"].contains(&h.as_str()))
        {
            "schema_invalid"
        } else {
            let health = as_str(report.get("health")).expect("validated health");
            let down = health == "down";
            set(
                &mut fields,
                "state",
                Value::string(if down { "down" } else { "up" }),
            );
            set(
                &mut fields,
                "reasonCode",
                Value::string(match health {
                    "down" => "reported_down",
                    "degraded" => "reported_degraded",
                    _ => "observed",
                }),
            );
            if !down {
                for key in ["promptTokensPerSecond", "generationTokensPerSecond"] {
                    if let Some(v) = report
                        .get(key)
                        .filter(|v| finite_number(v) && number(Some(v)).is_some_and(|n| n >= 0.0))
                    {
                        set(&mut fields, key, v.clone());
                    }
                }
            }
            if let Some(Value::Bool(v)) = report.get("handsOff") {
                set(&mut fields, "handsOff", Value::Bool(*v));
            }
            if matches!(report.get("modelsComplete"), Some(Value::Bool(true))) {
                if let Some(Value::Array(models)) = report.get("models") {
                    if models.iter().all(|m| {
                        matches!(as_str(m.get("loadedState")), Some("loaded" | "inactive"))
                    }) && !down
                    {
                        set(&mut fields, "modelsComplete", Value::Bool(true));
                        let loaded: Vec<&Value> = models
                            .iter()
                            .filter(|m| as_str(m.get("loadedState")) == Some("loaded"))
                            .collect();
                        set(
                            &mut fields,
                            "loadedCount",
                            Value::integer(loaded.len() as i128),
                        );
                        if loaded.iter().all(|m| {
                            matches!(
                                as_str(m.get("activity")),
                                Some("idle" | "busy" | "generating")
                            )
                        }) {
                            let busy = loaded
                                .iter()
                                .filter(|m| {
                                    matches!(as_str(m.get("activity")), Some("busy" | "generating"))
                                })
                                .count();
                            set(&mut fields, "busyCount", Value::integer(busy as i128));
                        }
                    }
                }
            }
            return Value::object(fields);
        });
    }
    fields
        .iter_mut()
        .find(|(k, _)| *k == "reasonCode")
        .expect("field")
        .1 = Value::string(why.unwrap_or("schema_invalid"));
    Value::object(fields)
}

// machine_state.py: def _local_model_counts(models, cli_live)
pub fn local_model_counts(models: &[Value], cli_live: bool) -> Vec<Value> {
    let mut groups: Vec<(Value, Vec<&Value>)> = Vec::new();
    for (i, m) in models.iter().enumerate() {
        let k = m
            .get("modelKey")
            .filter(|v| v.truthy())
            .or_else(|| m.get("id").filter(|v| v.truthy()))
            .cloned()
            .unwrap_or_else(|| Value::integer(i as i128));
        if let Some((_, rs)) = groups.iter_mut().find(|(key, _)| *key == k) {
            rs.push(m)
        } else {
            groups.push((k, vec![m]));
        }
    }
    groups.into_iter().map(|(_,rows)|{let loaded:Vec<&Value>=rows.iter().copied().filter(|r|matches!(r.get("loaded"),Some(Value::Bool(true)))).collect();let ls=if !loaded.is_empty(){"loaded"}else if rows.iter().all(|r|matches!(r.get("loaded"),Some(Value::Bool(false)))){"inactive"}else{"unknown"};let cli:Vec<&Value>=loaded.iter().copied().filter(|r|cli_live&&as_str(r.get("source"))==Some("lms-ps")).collect();let act=if cli.iter().any(|r|matches!(as_str(r.get("state")),Some("busy"|"generating"))){"busy"}else if !cli.is_empty()&&cli.iter().all(|r|as_str(r.get("state"))==Some("idle")){let instances:Vec<Value>=cli.iter().map(|r|r.get("instanceId").filter(|v|v.truthy()).or_else(||r.get("id")).cloned().unwrap_or(Value::Null)).collect();let covered=loaded.iter().all(|r|(as_str(r.get("source"))==Some("lms-ps")&&r.get("loadedInstanceIds").is_none_or(|v|matches!(v,Value::Null)))||matches!(r.get("loadedInstanceIds"),Some(Value::Array(ids)) if !ids.is_empty()&&ids.iter().all(|id|instances.contains(id))));if covered{"idle"}else{"unknown"}}else{"unknown"};Value::object(vec![("loadedState",Value::string(ls)),("activity",Value::string(act))])}).collect()
}

// machine_state.py: def local_summary(snapshot)
pub fn local_summary(snapshot: &Value) -> Value {
    let now = number(snapshot.get("sampledAt")).expect("snapshot sampledAt");
    let sources = array(snapshot.get("sources"));
    let mut by_id: HashMap<String, &Value> = HashMap::new();
    for s in &sources {
        if let Some(id) = as_str(s.get("id")) {
            by_id.insert(id.into(), s);
        }
    }
    let live: Vec<&Value> = ["lmstudio-api", "lms-ps"]
        .iter()
        .filter_map(|id| by_id.get(*id).copied())
        .filter(|s| as_str(s.get("state")) == Some("live"))
        .collect();
    if live.is_empty() {
        return machine_summary(
            Value::string("mac"),
            &Value::string("mac"),
            None,
            now,
            "local",
            Some(
                by_id
                    .get("lmstudio-api")
                    .and_then(|s| as_str(s.get("reasonCode")).or(Some("unavailable")))
                    .unwrap_or("unavailable"),
            ),
            None,
        );
    }
    let mut models: Vec<Value> = array(snapshot.get("models"))
        .into_iter()
        .filter(|m| as_str(m.get("host")) == Some("mac"))
        .cloned()
        .collect();
    models.extend(
        array(snapshot.get("localInstanceObservations"))
            .into_iter()
            .filter(|m| as_str(m.get("host")) == Some("mac"))
            .cloned(),
    );
    let mut ages: Vec<Value> = live
        .iter()
        .map(|s| s.get("ageSeconds").cloned().unwrap_or(Value::Float(0.0)))
        .collect();
    ages.extend(
        models
            .iter()
            .map(|m| m.get("ageSeconds").cloned().unwrap_or(Value::Null)),
    );
    let age = if ages
        .iter()
        .all(|a| finite_number(a) && number(Some(a)).is_some_and(|v| v >= 0.0))
    {
        ages.iter().filter_map(|a| number(Some(a))).reduce(f64::max)
    } else {
        None
    };
    let complete=by_id.iter().filter(|(id,_)|["lmstudio-api","lms-ps"].contains(&id.as_str())).all(|(_,s)|s.get("modelsComplete").is_none_or(|v|matches!(v,Value::Bool(true))))&&models.iter().all(|m|!matches!((m.get("metadata").and_then(|x|x.get("loadedInstances")),m.get("metadata").and_then(|x|x.get("loadedInstanceCount"))),(Some(Value::Array(xs)),count) if count.and_then(|n|number(Some(n)))!=Some(xs.len() as f64)));
    let mut report = Value::object(vec![
        ("health", Value::string("ok")),
        ("ageSeconds", age.map_or(Value::Null, Value::Float)),
        ("modelsComplete", Value::Bool(complete)),
        (
            "models",
            Value::Array(local_model_counts(
                &models,
                by_id
                    .get("lms-ps")
                    .is_some_and(|s| as_str(s.get("state")) == Some("live")),
            )),
        ),
    ]);
    if let Some(a) = age {
        report.set("observedAt", Value::string(&format_datetime(now - a)));
    }
    machine_summary(
        Value::string("mac"),
        &Value::string("mac"),
        Some(&report),
        now,
        "local",
        None,
        None,
    )
}

// machine_state.py: def machines_summary(snapshot, peers)
pub fn machines_summary(snapshot: &Value, peers: &[Value]) -> Vec<Value> {
    let now = number(snapshot.get("sampledAt")).expect("sampledAt");
    let mut rows = vec![local_summary(snapshot)];
    let mut seen = vec![("mac".to_string(), Value::string("mac"))];
    for entry in peers {
        let source = entry.get("source").unwrap_or(&Value::Null);
        let p = platform_name(source.get("platform").unwrap_or(&Value::Null));
        let Some(platform) = as_str(Some(&p)) else {
            continue;
        };
        let Some(host) = as_str(source.get("host")).filter(|s| !s.is_empty()) else {
            continue;
        };
        let identity = source
            .get("node")
            .filter(|v| v.truthy())
            .cloned()
            .unwrap_or_else(|| Value::string(host));
        if seen
            .iter()
            .any(|(sp, si)| sp == platform && si == &identity)
        {
            continue;
        }
        seen.push((platform.into(), identity.clone()));
        let reason = if matches!(as_str(source.get("state")), Some("live" | "recorded")) {
            None
        } else {
            as_str(source.get("reasonCode"))
        };
        let fallback = Value::object(vec![
            (
                "ageSeconds",
                source.get("ageSeconds").cloned().unwrap_or(Value::Null),
            ),
            (
                "observedAt",
                source.get("observedAt").cloned().unwrap_or(Value::Null),
            ),
        ]);
        let feed = entry
            .get("feed")
            .filter(|v| !matches!(v, Value::Null))
            .unwrap_or(&fallback);
        let mut row = machine_summary(
            Value::string(host),
            &p,
            Some(feed),
            now,
            as_str(source.get("trust")).unwrap_or("unverified"),
            reason,
            None,
        );
        row.set("id", identity);
        for key in [
            "label",
            "reportedHost",
            "diagnostics",
            "diagnosticsTruncated",
        ] {
            if let Some(v) = source.get(key) {
                row.set(key, v.clone())
            }
        }
        rows.push(row)
    }
    for p in EXPECTED_PEER_PLATFORMS {
        if !rows.iter().any(|r| as_str(r.get("platform")) == Some(p)) {
            rows.push(machine_summary(
                Value::string(p),
                &Value::string(p),
                None,
                now,
                "unverified",
                None,
                None,
            ))
        }
    }
    rows
}

// machine_state.py: def expire_machines(rows, now)
pub fn expire_machines(rows: &mut [Value], now: f64) -> &[Value] {
    for row in rows.iter_mut() {
        let age = observation_age(row, now);
        let own = row
            .get("freshForSeconds")
            .filter(|v| finite_number(v) && number(Some(v)).is_some_and(|x| x > 0.0))
            .and_then(|v| number(Some(v)));
        let p = platform_name(row.get("platform").unwrap_or(&Value::Null));
        let limit = own.or_else(|| {
            as_str(Some(&p))
                .and_then(|s| FRESH_SECONDS.iter().find(|(k, _)| *k == s).map(|(_, v)| *v))
        });
        let age_num = age.as_ref().and_then(numeric);
        let why = if age_num.is_none() || limit.is_none() {
            Some("schema_invalid")
        } else if age_num.is_some_and(|a| a < -PEER_FUTURE_SKEW) {
            Some("clock_skew")
        } else if age_num.zip(limit).is_some_and(|(a, l)| a > l) {
            Some("stale")
        } else {
            None
        };
        if as_str(row.get("state")) != Some("unknown") {
            if let Some(w) = why {
                row.set("state", Value::string("unknown"));
                row.set("reasonCode", Value::string(w));
                row.set("modelsComplete", Value::Bool(false));
                for k in [
                    "loadedCount",
                    "busyCount",
                    "promptTokensPerSecond",
                    "generationTokensPerSecond",
                    "handsOff",
                ] {
                    row.set(k, Value::Null)
                }
            }
        }
        row.set(
            "ageSeconds",
            age.map_or(Value::Null, |v| {
                if numeric(&v).is_some_and(|n| n <= 0.0) {
                    Value::Float(0.0)
                } else {
                    v
                }
            }),
        )
    }
    rows
}

// machine_state.py: def finite_number(value)
fn number(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    match value {
        Value::Float(v) => Some(*v),
        Value::Integer(s) => s.parse().ok(),
        _ => None,
    }
}
// machine_state.py: def observation_age(report, now)
fn numeric(value: &Value) -> Option<f64> {
    match value {
        Value::Float(v) => Some(*v),
        Value::Integer(s) => s.parse().ok(),
        _ => None,
    }
}
// machine_state.py: def find_jaryo_root(source_file: str | Path)
fn resolve_path(path: &Path) -> PathBuf {
    let mut probe = path.to_path_buf();
    let mut rest = Vec::new();
    while !probe.exists() {
        let Some(name) = probe.file_name() else { break };
        rest.push(name.to_os_string());
        if !probe.pop() {
            break;
        }
    }
    let mut base = probe.canonicalize().unwrap_or(probe);
    for part in rest.iter().rev() {
        if part == ".." {
            base.pop();
        } else if part != "." {
            base.push(part)
        }
    }
    base
}
// machine_state.py: def local_summary(snapshot)
fn array(value: Option<&Value>) -> Vec<&Value> {
    match value {
        Some(Value::Array(v)) => v.iter().collect(),
        _ => Vec::new(),
    }
}
// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
fn as_str(value: Option<&Value>) -> Option<&str> {
    match value {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
fn set(fields: &mut [(&str, Value)], key: &str, value: Value) {
    fields
        .iter_mut()
        .find(|(k, _)| *k == key)
        .expect("known field")
        .1 = value
}
// machine_state.py: def local_summary(snapshot)
fn format_datetime(ts: f64) -> String {
    let s = ts.floor() as i64;
    let c = crate::civil_time::from_unix_seconds(s);
    format!(
        "{}T{:02}:{:02}:{:02}+00:00",
        c.day_text(),
        c.hour,
        c.minute,
        c.second
    )
}
