//! What readers can say about records the journal lost: why, and since when.
use super::{Path, State, error_path, fs};
use canonic_registry_kit::timestamp::format_utc;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

/// The journal ends in a write that never finished and no later write recovered.
pub(super) fn interrupted() -> Value {
    warning(
        "interrupted_write",
        "The last history write was interrupted, so its record is missing.",
        None,
    )
}

/// The journal holds records this reader cannot verify.
pub(in crate::review) fn unreadable() -> Value {
    warning(
        "unreadable_history",
        "Shield could not read all of the saved history, so entries are missing here.",
        None,
    )
}

/// The warning for a failure this generation recorded earlier. One bounded
/// probe: the journal is not opened, listed or decoded. Absence does not
/// establish that the history is complete.
pub(in crate::review) fn recorded(directory: &Path, state: &State) -> Option<Value> {
    let metadata = fs::symlink_metadata(error_path(directory, state).ok()?).ok()?;
    // An empty record dates from its failure. One with bytes holds a torn write
    // that a later append recovered, so its times can be later than the loss.
    let first = (metadata.len() == 0)
        .then(|| metadata.modified().ok())
        .flatten();
    Some(warning(
        "records_not_saved",
        "Some decisions or outcomes were not saved. Saved entries are still accurate.",
        first.and_then(utc).as_deref(),
    ))
}

/// `null` bounds are unknown. The journal does not know which kind of record a
/// failed write held, and nothing records when writes recovered.
fn warning(reason: &str, message: &str, from: Option<&str>) -> Value {
    json!({"reason":reason,"message":message,
        "affected":{"from":from,"to":null,"records":"unknown"}})
}

fn utc(time: SystemTime) -> Option<String> {
    Some(format_utc(time.duration_since(UNIX_EPOCH).ok()?.as_secs()))
}
