//! Explicit project and model references in desktop-compatible prompts.
//! The app admits targets and reviews the final payload before disclosure.
//! Nothing here resolves a name, changes model selection or opens a path.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid catalog mention or inconsistent prompt presentation")]
pub struct Invalid;

/// Private identity as selected, including its label at selection time.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Target {
    Model {
        provider: String,
        id: String,
        name: String,
    },
    Project {
        id: String,
        name: String,
        directory: String,
    },
}

/// Offset of the selected @ in the editor, in UTF-16 code units.
#[derive(Clone, PartialEq, Eq)]
pub struct Pick {
    pub offset: usize,
    pub target: Target,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    start: usize,
    display_start: usize,
    target: Target,
}

impl Target {
    fn labels(&self) -> Result<(String, String), Invalid> {
        let (name, id, scope) = match self {
            Self::Model { name, id, provider } => (name, id, provider),
            Self::Project {
                name,
                id,
                directory,
            } => (name, id, directory),
        };
        if [name, id, scope]
            .iter()
            .any(|v| v.trim().is_empty() || v.chars().any(char::is_control))
        {
            return Err(Invalid);
        }
        let expanded = match self {
            Self::Model { .. } => format!("@{scope}/{id}"),
            Self::Project { .. } => format!("@project:{name} ({scope})"),
        };
        Ok((format!("@{name}"), expanded))
    }
}

enum Edit {
    Catalog(usize),
    Attached(&'static str, usize),
}

fn number(value: &Value) -> Result<usize, Invalid> {
    value
        .as_u64()
        .and_then(|n| n.try_into().ok())
        .ok_or(Invalid)
}

fn attached(body: &Value, edits: &mut Vec<(usize, Edit)>) -> Result<(), Invalid> {
    for key in ["files", "agents", "skills"] {
        if let Some(values) = body.get(key) {
            for (index, value) in values.as_array().ok_or(Invalid)?.iter().enumerate() {
                if let Some(mark) = value.get("mention") {
                    edits.push((number(&mark["start"])?, Edit::Attached(key, index)));
                }
            }
        }
    }
    Ok(())
}

// Consume a gap once, refusing any boundary inside a surrogate pair.
fn copy_gap(rest: &mut &str, output: &mut String, units: usize) -> Result<(), Invalid> {
    let mut remaining = units;
    while remaining != 0 {
        let c = rest.chars().next().ok_or(Invalid)?;
        remaining = remaining.checked_sub(c.len_utf16()).ok_or(Invalid)?;
        output.push(c);
        *rest = &rest[c.len_utf8()..];
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Direction {
    Send,
    Edit,
}

fn rewrite(body: &mut Value, records: &mut [Record], direction: Direction) -> Result<(), Invalid> {
    let mut edits = Vec::new();
    attached(body, &mut edits)?;
    for (index, record) in records.iter().enumerate() {
        let offset = match direction {
            Direction::Send => record.display_start,
            Direction::Edit => record.start,
        };
        edits.push((offset, Edit::Catalog(index)));
    }
    edits.sort_unstable_by_key(|e| e.0);
    let Value::String(source) = body["text"].take() else {
        return Err(Invalid);
    };
    let mut rest = source.as_str();
    let mut result = String::with_capacity(source.len());
    let (mut consumed, mut written) = (0, 0);
    for (offset, edit) in edits {
        let gap = offset.checked_sub(consumed).ok_or(Invalid)?;
        copy_gap(&mut rest, &mut result, gap)?;
        written += gap;
        let (before, after) = match edit {
            Edit::Catalog(index) => {
                let record = &mut records[index];
                let (label, expanded) = record.target.labels()?;
                match direction {
                    Direction::Send => {
                        record.start = written;
                        (label, expanded)
                    }
                    Direction::Edit if record.display_start == written => (expanded, label),
                    Direction::Edit => return Err(Invalid),
                }
            }
            Edit::Attached(key, index) => {
                let mark = &mut body[key][index]["mention"];
                let text = mark["text"].as_str().ok_or(Invalid)?.to_owned();
                let units = text.encode_utf16().count();
                if units == 0 || number(&mark["end"])?.checked_sub(offset) != Some(units) {
                    return Err(Invalid);
                }
                mark["start"] = written.into();
                mark["end"] = (written + units).into();
                (text.clone(), text)
            }
        };
        rest = rest.strip_prefix(&before).ok_or(Invalid)?;
        result.push_str(&after);
        consumed = offset + before.encode_utf16().count();
        written += after.encode_utf16().count();
    }
    result.push_str(rest);
    body["text"] = result.into();
    Ok(())
}

pub(super) fn check_attachments(body: &mut Value) -> Result<(), Invalid> {
    rewrite(body, &mut [], Direction::Send)
}

/// Expand only explicit picks in an editor draft. Existing file, skill and
/// agent mention offsets must refer to its current display text. Inspect the
/// result before calling [`super::api::session::Input::admit`].
///
/// # Errors
/// Rejects conflicting presentation metadata, invalid or overlapping
/// spans, stale labels, ambiguous positions and malformed identities.
pub fn expand(mut draft: Value, picks: Vec<Pick>) -> Result<Value, Invalid> {
    if draft["metadata"].get("catalogMentions").is_some() {
        return Err(Invalid);
    }
    if picks.is_empty() {
        return Ok(draft);
    }
    let display = draft["text"].as_str().ok_or(Invalid)?.to_owned();
    if draft.get("metadata").is_none() {
        draft["metadata"] = json!({});
    }
    let meta = draft["metadata"].as_object_mut().ok_or(Invalid)?;
    if meta.get("displayText").is_some_and(|s| s != &display) {
        return Err(Invalid);
    }
    for key in ["comments", "attachments"] {
        if !meta.entry(key).or_insert_with(|| json!([])).is_array() {
            return Err(Invalid);
        }
    }
    meta.insert("displayText".into(), display.into());
    let mut records: Vec<_> = picks
        .into_iter()
        .map(|pick| Record {
            display_start: pick.offset,
            start: 0,
            target: pick.target,
        })
        .collect();
    records.sort_unstable_by_key(|r| r.display_start);
    rewrite(&mut draft, &mut records, Direction::Send)?;
    draft["metadata"]["catalogMentions"] = serde_json::to_value(records).map_err(|_| Invalid)?;
    Ok(draft)
}

/// Recover a queued payload for editing. Returns the draft and the original
/// picks. Recheck each identity against the app's policy before resending.
/// Preserve the original payload separately for reconciliation.
///
/// # Errors
/// Rejects inconsistent identities, spans or additional unaccounted text
/// transformations. Use the original payload for custom presentations.
pub fn reopen(mut payload: Value) -> Result<(Value, Vec<Pick>), Invalid> {
    let meta = payload
        .get_mut("metadata")
        .and_then(Value::as_object_mut)
        .ok_or(Invalid)?;
    if ["comments", "attachments"]
        .iter()
        .any(|key| meta.get(*key).is_some_and(|v| !v.is_array()))
    {
        return Err(Invalid);
    }
    let display = meta.remove("displayText").ok_or(Invalid)?;
    let raw = meta.remove("catalogMentions").ok_or(Invalid)?;
    let mut records: Vec<Record> = serde_json::from_value(raw).map_err(|_| Invalid)?;
    if records.is_empty()
        || records
            .windows(2)
            .any(|pair| pair[0].start >= pair[1].start)
    {
        return Err(Invalid);
    }
    rewrite(&mut payload, &mut records, Direction::Edit)?;
    if payload["text"] != display {
        return Err(Invalid);
    }
    let picks = records
        .into_iter()
        .map(|record| Pick {
            offset: record.display_start,
            target: record.target,
        })
        .collect();
    Ok((payload, picks))
}
