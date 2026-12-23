use crate::json::{self, Value};
use crate::sha256::hexdigest;
use crate::telemetry_live::safe_file;
use crate::telemetry_records::{age, TelemetryError};
use std::cmp::Ordering;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

enum Read {
    Missing,
    Invalid,
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
pub fn canary(root: &Path, uid: u32, now: f64) -> (Value, Value) {
    // telemetry.py: def digest(value: Any) -> str
    fn digest(value: &Value) -> Result<String, Read> {
        // telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
        fn non_finite(value: &Value) -> bool {
            match value {
                Value::Float(number) => !number.is_finite(),
                Value::Array(items) => items.iter().any(non_finite),
                Value::Object(pairs) => pairs.iter().any(|(_, item)| non_finite(item)),
                _ => false,
            }
        }
        if non_finite(value) {
            return Err(Read::Invalid);
        }
        let encoded = json::dumps_unicode(value, json::DUMPS_COMPACT_SORTED);
        let text = encoded.into_string().map_err(|_| Read::Invalid)?;
        Ok(hexdigest(text.as_bytes()))
    }

    let mut summary = Value::object(vec![
        ("enabled", Value::Null),
        ("stateCounts", Value::Null),
        ("outstanding", Value::Null),
        ("latestRecordedTransitionAgeSeconds", Value::Null),
    ]);
    let mut source = Value::object(vec![
        ("id", Value::string("canary-ledger")),
        ("label", Value::string("Canary")),
        ("state", Value::string("unavailable")),
        ("ageSeconds", Value::Null),
        (
            "detail",
            Value::string("Durable Canary ledger unavailable; scheduler status unknown"),
        ),
    ]);
    let outcome = (|| -> Result<(), Read> {
        const MAX_CANARY_STATE: usize = 16 * 1024 * 1024;
        const FIELDS: [&str; 6] = [
            "schema",
            "config",
            "configHash",
            "enabled",
            "events",
            "integrityHash",
        ];
        const STATES: [&str; 6] = ["READY", "CLAIMED", "SENT", "RECEIVED", "VERIFIED", "HELD"];
        let metadata = match std::fs::symlink_metadata(root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(Read::Missing),
            Err(_) => return Err(Read::Invalid),
        };
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || metadata.uid() != uid
            || (metadata.mode() & 0o077u32) != 0
        {
            return Err(Read::Invalid);
        }
        let state = match safe_file(&root.join("state.json"), MAX_CANARY_STATE, uid) {
            Ok(state) => state,
            Err(TelemetryError("FILENOTFOUNDERROR")) => return Err(Read::Missing),
            Err(_) => return Err(Read::Invalid),
        };
        let Value::Object(pairs) = &state else {
            return Err(Read::Invalid);
        };
        let keys_ok = FIELDS
            .iter()
            .all(|field| pairs.iter().any(|(key, _)| key.as_str() == Some(*field)))
            && pairs
                .iter()
                .all(|(key, _)| FIELDS.iter().any(|field| key.as_str() == Some(*field)));
        if !keys_ok {
            return Err(Read::Invalid);
        }
        match state.get("schema") {
            Some(Value::Integer(lexeme)) if lexeme == "1" => {}
            _ => return Err(Read::Invalid),
        }
        let enabled = match state.get("enabled") {
            Some(Value::Bool(flag)) => *flag,
            _ => return Err(Read::Invalid),
        };
        if !matches!(state.get("config"), Some(Value::Object(_)))
            || !matches!(state.get("events"), Some(Value::Object(_)))
        {
            return Err(Read::Invalid);
        }
        let config_digest = digest(state.get("config").ok_or(Read::Invalid)?)?;
        if state.get("configHash").and_then(Value::as_str) != Some(config_digest.as_str()) {
            return Err(Read::Invalid);
        }
        let mut projected = state.clone();
        if let Value::Object(items) = &mut projected {
            items.retain(|(key, _)| key.as_str() != Some("integrityHash"));
        }
        let integrity_digest = digest(&projected)?;
        if state.get("integrityHash").and_then(Value::as_str) != Some(integrity_digest.as_str()) {
            return Err(Read::Invalid);
        }
        let strictly_positive = |lexeme: &str| -> bool {
            !lexeme.is_empty()
                && !lexeme.starts_with('-')
                && lexeme.bytes().all(|byte| byte.is_ascii_digit())
                && lexeme.bytes().any(|byte| byte != b'0')
        };
        let positive_int = |value: Option<&Value>| -> Result<String, Read> {
            match value {
                Some(Value::Integer(lexeme)) if strictly_positive(lexeme) => Ok(lexeme.clone()),
                _ => Err(Read::Invalid),
            }
        };
        let cmp_pos = |left: &str, right: &str| -> Ordering {
            left.len().cmp(&right.len()).then_with(|| left.cmp(right))
        };
        let Some(Value::Object(events)) = state.get("events") else {
            return Err(Read::Invalid);
        };
        let mut counts = [0u64; 6];
        let mut outstanding = 0u64;
        let mut latest: Option<String> = None;
        for (event_id, event) in events {
            if !matches!(event, Value::Object(_)) {
                return Err(Read::Invalid);
            }
            let Some(recorded_id) = event.get("eventId").and_then(Value::as_pystr) else {
                return Err(Read::Invalid);
            };
            if recorded_id != event_id {
                return Err(Read::Invalid);
            }
            let phase = event
                .get("state")
                .and_then(Value::as_str)
                .ok_or(Read::Invalid)?;
            let phase_index = STATES
                .iter()
                .position(|name| *name == phase)
                .ok_or(Read::Invalid)?;
            let mut best = positive_int(event.get("createdAt"))?;
            if matches!(phase, "CLAIMED" | "SENT" | "RECEIVED" | "VERIFIED") {
                let claim = positive_int(event.get("claimAt"))?;
                if cmp_pos(&claim, &best) == Ordering::Greater {
                    best = claim;
                }
            }
            let mut blocks_target = false;
            if phase == "HELD" {
                let held = positive_int(event.get("heldAt"))?;
                blocks_target = match event.get("heldBlocksTarget") {
                    Some(Value::Bool(flag)) => *flag,
                    _ => return Err(Read::Invalid),
                };
                if cmp_pos(&held, &best) == Ordering::Greater {
                    best = held;
                }
            }
            latest = Some(match latest {
                Some(previous) if cmp_pos(&previous, &best) != Ordering::Less => previous,
                _ => best,
            });
            counts[phase_index] = counts[phase_index].checked_add(1).ok_or(Read::Invalid)?;
            if matches!(phase, "CLAIMED" | "SENT" | "RECEIVED")
                || (phase == "HELD" && blocks_target)
            {
                outstanding = outstanding.checked_add(1).ok_or(Read::Invalid)?;
            }
        }
        let integer_le_limit = |lexeme: &str| -> bool {
            let limit = now + 1.0;
            if limit.is_nan() {
                return false;
            }
            if limit.is_infinite() && limit.is_sign_positive() {
                return true;
            }
            if limit < 1.0 {
                return false;
            }
            let bound = format!("{:.0}", limit.trunc());
            match lexeme.len().cmp(&bound.len()) {
                Ordering::Less => true,
                Ordering::Greater => false,
                Ordering::Equal => lexeme <= bound.as_str(),
            }
        };
        let recorded_age = match &latest {
            Some(lexeme) if integer_le_limit(lexeme) => age(&Value::Integer(lexeme.clone()), now),
            _ => None,
        };
        let age_value = match recorded_age {
            Some(seconds) => Value::Float(seconds),
            None => Value::Null,
        };
        let state_counts = Value::object(vec![
            ("READY", Value::integer(counts[0] as i128)),
            ("CLAIMED", Value::integer(counts[1] as i128)),
            ("SENT", Value::integer(counts[2] as i128)),
            ("RECEIVED", Value::integer(counts[3] as i128)),
            ("VERIFIED", Value::integer(counts[4] as i128)),
            ("HELD", Value::integer(counts[5] as i128)),
        ]);
        let status = if enabled { "enabled" } else { "disabled" };
        let detail = format!(
            "Durable ledger {status}; {} recorded events, {outstanding} outstanding. Scheduler and target activity unverified",
            events.len()
        );
        summary.set("enabled", Value::Bool(enabled));
        summary.set("stateCounts", state_counts);
        summary.set("outstanding", Value::integer(outstanding as i128));
        summary.set("latestRecordedTransitionAgeSeconds", age_value.clone());
        source.set("state", Value::string("recorded"));
        source.set("ageSeconds", age_value);
        source.set("detail", Value::string(detail));
        Ok(())
    })();
    if let Err(Read::Invalid) = outcome {
        source.set("state", Value::string("error"));
        source.set(
            "detail",
            Value::string("Canary ledger invalid or unreadable; scheduler status unknown"),
        );
    }
    (summary, source)
}
