use super::{Context, id, invalid};
use crate::Result;
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};
use unicode_segmentation::UnicodeSegmentation;

/// Tie order for equal delivery times.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Completion,
    Notification,
    Message,
}

/// One queued run and its current message. Mark a reservation in flight
/// as held until its owner settles it. Keep opaque attachment references
/// with the text during edits and steering.
pub struct Message {
    pub run: String,
    pub ordinal: u64,
    pub position: Option<u64>,
    pub requested_ms: u64,
    pub lane: Lane,
    pub text: String,
    pub attachments: Vec<Value>,
    pub held: bool,
}

fn order(message: &Message) -> (u64, u64) {
    (message.position.unwrap_or(message.ordinal), message.ordinal)
}

/// Merge the three independently ordered lanes, comparing only their heads.
/// Ordinals break ties within a lane. Use the same order for dispatch and reads.
#[must_use]
pub fn delivery_order(messages: &[Message]) -> Vec<&Message> {
    let mut lanes = [Lane::Completion, Lane::Notification, Lane::Message].map(|lane| {
        let mut rows: Vec<_> = messages.iter().filter(|m| m.lane == lane).collect();
        rows.sort_by_key(|m| order(m));
        VecDeque::from(rows)
    });
    let mut ordered = Vec::with_capacity(messages.len());
    while let Some(row) = lanes
        .iter_mut()
        .filter(|lane| !lane.is_empty())
        .min_by_key(|lane| lane[0].requested_ms)
        .and_then(VecDeque::pop_front)
    {
        ordered.push(row);
    }
    ordered
}

// The wire format keeps dependent marks, split Thai and Lao vowels and
// Sinhala conjuncts with their base even across a Unicode grapheme break.
fn joins(left: &str, next: char) -> bool {
    use unicode_general_category::{GeneralCategory as Category, get_general_category};
    if matches!(
        get_general_category(next),
        Category::NonspacingMark | Category::SpacingMark | Category::EnclosingMark
    ) {
        return true;
    }
    let mut prior = left.chars().rev();
    let last = prior.next();
    match next {
        '\u{0e32}' => last == Some('\u{0e4d}'),
        '\u{0eb2}' => last == Some('\u{0ecd}'),
        '\u{0d9a}'..='\u{0dc6}' => {
            matches!(
                (last, prior.next()),
                (Some('\u{0dca}'), Some('\u{200d}')) | (Some('\u{200d}'), Some('\u{0dca}'))
            ) && matches!(prior.next(), Some('\u{0d9a}'..='\u{0dc6}'))
        }
        _ => false,
    }
}

fn prefix(text: &str, limit: usize) -> &str {
    let Some((cut, next)) = text.char_indices().nth(limit) else {
        return text;
    };
    let sample = &text[..cut + next.len_utf8()];
    let end = sample
        .grapheme_indices(true)
        .rev()
        .find(|(i, cluster)| {
            cluster
                .chars()
                .next()
                .is_some_and(|c| !joins(&text[..*i], c))
        })
        .map_or(0, |(i, _)| i);
    // Even a single oversized cluster must make progress.
    &text[..if end == 0 { cut } else { end }]
}

fn entry(message: &Message, limit: usize) -> Value {
    let text = prefix(&message.text, limit);
    json!({"queuedRunId":message.run,"text":text,"truncated":text.len() < message.text.len()})
}

fn page(messages: &[Message], args: &Value) -> Result<Value> {
    let start = args
        .get("cursor")
        .map(|v| v.as_u64().ok_or_else(invalid))
        .transpose()?
        .unwrap_or(0);
    let limit = args
        .get("limit")
        .map(|v| v.as_i64().ok_or_else(invalid))
        .transpose()?
        .unwrap_or(20)
        .clamp(1, 100);
    let start = usize::try_from(start)
        .unwrap_or(usize::MAX)
        .min(messages.len());
    let end = start
        .saturating_add(usize::try_from(limit).map_err(|_| invalid())?)
        .min(messages.len());
    let rows = delivery_order(messages);
    let items: Vec<_> = rows[start..end].iter().map(|m| entry(m, 1000)).collect();
    Ok(json!({"items":items,"nextCursor":(end < rows.len()).then_some(end)}))
}

/// Commit against the same queue and active turn under the target lock.
/// A steer transfers the whole message to the host's steering outbox.
pub enum Change<'a> {
    Edit {
        message: &'a Message,
        text: &'a str,
    },
    Cancel(&'a Message),
    Reorder {
        message: &'a Message,
        before: Option<&'a str>,
    },
    Steer {
        message: &'a Message,
        target: &'a str,
    },
}

fn reorder(messages: &[Message], index: usize, before: Option<&str>) -> Result<Vec<usize>> {
    let mut positions: Vec<_> = messages
        .iter()
        .enumerate()
        .filter(|(i, m)| *i != index && m.lane == Lane::Message)
        .map(|(i, _)| i)
        .collect();
    positions.sort_by_key(|i| order(&messages[*i]));
    let at = if let Some(run) = before {
        positions
            .iter()
            .position(|i| messages[*i].run == run && !messages[*i].held)
            .ok_or_else(invalid)?
    } else {
        positions.len()
    };
    positions.insert(at, index);
    Ok(positions)
}

/// Handle `t3_queue` against current queued messages only. Supply the active
/// run ID only when the provider can accept a steer. The commit callback
/// must admit the command exactly once and return its sequence. Report an
/// uncertain delivery by reconciling with the host before further operations.
///
/// # Errors
/// Rejects stale, unauthorized, ambiguous or held mutations. An admission
/// failure leaves local state unchanged.
pub fn queue(
    context: &Context<'_>,
    messages: &mut Vec<Message>,
    active: Option<&str>,
    args: &Value,
    commit: impl FnOnce(Change<'_>) -> Result<u64>,
) -> Result<Value> {
    let action = context.authorize(
        args,
        &[
            "queuedRunId",
            "text",
            "beforeRunId",
            "targetRunId",
            "cursor",
            "limit",
        ],
    )?;
    let mut ids = BTreeSet::new();
    if messages
        .iter()
        .any(|m| !super::valid(&m.run) || !ids.insert(m.run.as_str()))
    {
        return Err(invalid());
    }
    if action == "list" {
        return page(messages, args);
    }
    let run = id(&args["queuedRunId"])?;
    let index = messages
        .iter()
        .position(|m| m.run == run)
        .ok_or_else(invalid)?;
    let message = &messages[index];
    if action == "read" {
        return Ok(entry(message, 16_000));
    }
    if message.held || message.lane != Lane::Message || active == Some(run) {
        return Err(invalid());
    }
    let sequence = match action {
        "edit" => {
            let text = args["text"].as_str().ok_or_else(invalid)?;
            let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
            if text.encode_utf16().count() > 100_000
                || (message.attachments.is_empty()
                    && (trimmed.is_empty() || trimmed.eq_ignore_ascii_case("/logout")))
            {
                return Err(invalid());
            }
            let sequence = commit(Change::Edit { message, text })?;
            text.clone_into(&mut messages[index].text);
            sequence
        }
        "reorder" => {
            let before = match args.get("beforeRunId").ok_or_else(invalid)? {
                Value::Null => None,
                value => Some(id(value)?),
            };
            let positions = reorder(messages, index, before)?;
            let sequence = commit(Change::Reorder { message, before })?;
            for (position, i) in (1_u64..).zip(positions) {
                messages[i].position = Some(position);
            }
            sequence
        }
        "promote_to_steer" => {
            let target = id(&args["targetRunId"])?;
            if Some(target) != active {
                return Err(invalid());
            }
            let sequence = commit(Change::Steer { message, target })?;
            messages.remove(index);
            sequence
        }
        "cancel" => {
            let sequence = commit(Change::Cancel(message))?;
            messages.remove(index);
            sequence
        }
        _ => return Err(invalid()),
    };
    Ok(json!({"sequence":sequence}))
}
