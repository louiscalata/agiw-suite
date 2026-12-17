use crate::json::Value;
pub use crate::model_control::journal::{
    finite_time, validate, DurableModelJournal, Identity, JournalError,
};

// durable_model_journal.py: def _unique_pairs(pairs)
pub fn unique_pairs(
    pairs: impl IntoIterator<Item = (String, Value)>,
) -> Result<Value, JournalError> {
    let mut result = Value::Object(Vec::new());
    for (name, value) in pairs {
        if result.contains_key(&name) {
            return Err(JournalError("Duplicate journal key."));
        }
        result.set(&name, value);
    }
    Ok(result)
}

// durable_model_journal.py: def _invalid_constant(_value)
pub fn invalid_constant(_value: &str) -> Result<Value, JournalError> {
    Err(JournalError("Non-finite journal number."))
}
