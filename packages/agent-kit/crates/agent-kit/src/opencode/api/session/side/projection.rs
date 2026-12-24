//! Optional display projections. These do not change stored history,
//! grant access, or mark a turn complete.
use super::{Error, Value, identifier};
use crate::opencode::api::segment;

pub struct Window<'a> {
    /// Original row index of the first visible message.
    pub offset: usize,
    /// Borrowed, chronological messages for display.
    pub messages: &'a [Value],
    /// False once the side-thread boundary has been loaded.
    pub older: bool,
}

pub(super) fn notice(row: &Value) -> bool {
    row["type"] == "synthetic" && row["metadata"]["notice"] == "side-thread"
}

/// Select the native display range from authorized, oldest-first rows.
/// Stop paging at the first side notice. A staged revert cuts the suffix
/// at the matching message or the first later ID if the boundary is absent.
/// Use the complete source transcript separately for recovery.
///
/// # Errors
/// Refuses invalid identifiers and rows belonging to another session.
pub fn window<'a>(
    session: &str,
    rows: &'a [Value],
    before: Option<&str>,
    older: bool,
) -> Result<Window<'a>, Error> {
    if !session.starts_with("ses") || !segment(session) {
        return Err(Error::Parameters);
    }
    for row in rows {
        identifier(&row["id"], "msg_")?;
        if row.get("sessionID").is_some_and(|id| id != session) {
            return Err(Error::Response);
        }
    }
    let boundary = rows.iter().position(notice);
    let offset = boundary.map_or(0, |i| i + 1);
    let own = &rows[offset..];
    let end = if let Some(id) = before {
        if !id.starts_with("msg_") || !segment(id) {
            return Err(Error::Parameters);
        }
        own.iter()
            .position(|r| r["id"] == id)
            .or_else(|| {
                own.iter()
                    .position(|r| r["id"].as_str().is_some_and(|key| key >= id))
            })
            .unwrap_or(own.len())
    } else {
        own.len()
    };
    Ok(Window {
        offset,
        messages: &own[..end],
        older: older && boundary.is_none(),
    })
}

/// Whether the provider has finished the assistant's text, even when the
/// step is waiting for tools. Pass the optional durable event for an
/// update before the next full snapshot. Never infer tool completion.
#[must_use]
pub fn text_finished(message: &Value, event: Option<&Value>) -> bool {
    if message["type"] != "assistant" {
        return false;
    }
    let time = &message["time"];
    time["completed"].is_number()
        || time["streamed"].is_number()
        || event.is_some_and(|e| {
            let data = &e["data"];
            e["type"] == "session.step.streamed"
                && identifier(&message["id"], "msg_").is_ok()
                && identifier(&message["sessionID"], "ses").is_ok()
                && data["sessionID"] == message["sessionID"]
                && data["assistantMessageID"] == message["id"]
        })
}

/// Return the private suggestion for a handoff permission display.
/// Request metadata overrides tool metadata. If neither supplies text,
/// fall back to the raw tool input. Preserve line breaks for review.
/// A matching string is never sufficient for approval.
#[must_use]
pub fn handoff_message<'a>(
    request: &'a Value,
    tool_metadata: &'a Value,
    input: &'a Value,
) -> Option<&'a str> {
    if request["action"] != "handoff" {
        return None;
    }
    request["metadata"]
        .get("message")
        .unwrap_or(&tool_metadata["message"])
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| input["message"].as_str().filter(|s| !s.is_empty()))
}
