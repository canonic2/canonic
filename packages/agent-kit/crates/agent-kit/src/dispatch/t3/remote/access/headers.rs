//! Optional T3 request headers. Only mode limits affect access. Display
//! hints and question cursors are private to an authenticated peer.
use super::{Denial, Grant, Interaction, Mode, Modes, Scope, Summary};
use crate::dispatch::t3::links::SEGMENT;
use percent_encoding::{percent_decode_str, utf8_percent_encode};
use std::time::Instant;

const MODES: &str = "t3-mode-limit";
const SENDER: &str = "t3-sender-thread";
const LABEL: &str = "t3-link-label";
const CURSOR: &str = "t3-question-cursor";

pub struct Sender {
    pub environment: String,
    pub thread: String,
    pub title: String,
}

#[derive(Default)]
pub struct Hints {
    pub sender: Option<Sender>,
    pub label: Option<String>,
    pub cursor: Option<String>,
}

fn modes(raw: &str) -> Result<Modes, Denial> {
    let (runtime, interaction) = raw.trim().split_once('/').ok_or(Denial::Invalid)?;
    let read = |value: &str| serde_json::Value::String(value.to_owned());
    Ok(Modes {
        runtime: serde_json::from_value(read(runtime)).map_err(|_| Denial::Invalid)?,
        interaction: serde_json::from_value(read(interaction)).map_err(|_| Denial::Invalid)?,
    })
}

fn decode(value: &str) -> Option<String> {
    if value.len() > 8192
        || value.split('%').skip(1).any(|part| {
            part.as_bytes()
                .get(..2)
                .is_none_or(|pair| !pair.iter().all(u8::is_ascii_hexdigit))
        })
    {
        return None;
    }
    let text = percent_decode_str(value).decode_utf8().ok()?;
    if text.trim().is_empty() || text.contains(char::is_control) {
        return None;
    }
    Some(text.into_owned())
}

fn sender(raw: &str) -> Option<Sender> {
    let mut parts = raw.trim().split('/');
    let mut field = || decode(parts.next()?).filter(|s| s.len() <= 1024);
    let sender = Sender {
        environment: field()?,
        thread: field()?,
        title: field()?,
    };
    parts.next().is_none().then_some(sender)
}

fn cursor(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= 4096 && raw.bytes().all(|b| b.is_ascii_graphic())
}

/// Derive the scope on an authenticated connection. Supply all occurrences
/// of each header before combining values. Malformed optional display
/// metadata does not prevent the underlying operation.
///
/// # Errors
/// Rejects ambiguous headers, malformed mode restrictions and inactive grants.
pub fn read<'a, 'b>(
    grant: &'a Grant,
    now: Instant,
    policy: Option<&Summary>,
    fields: impl IntoIterator<Item = (&'b str, &'b str)>,
) -> Result<(Scope<'a>, Hints), Denial> {
    let mut limit = None;
    let mut hints = Hints::default();
    let mut seen = [false; 4];
    for (key, value) in fields {
        let Some(index) = [MODES, SENDER, LABEL, CURSOR]
            .iter()
            .position(|name| key.eq_ignore_ascii_case(name))
        else {
            continue;
        };
        if index != 0 && grant.link.is_none() {
            continue;
        }
        if std::mem::replace(&mut seen[index], true) {
            return Err(Denial::Invalid);
        }
        match index {
            0 => {
                if value.len() > 128 {
                    return Err(Denial::Invalid);
                }
                limit = Some(modes(value)?);
            }
            1 => hints.sender = sender(value),
            2 => hints.label = decode(value).map(|v| v.trim().chars().take(100).collect()),
            _ => hints.cursor = cursor(value).then(|| value.to_owned()),
        }
    }
    Ok((grant.scope(now, policy, limit)?, hints))
}

fn encode(value: &str) -> Result<String, Denial> {
    if value.trim().is_empty() || value.len() > 1024 || value.contains(char::is_control) {
        return Err(Denial::Invalid);
    }
    Ok(utf8_percent_encode(value, SEGMENT).to_string())
}

/// Prepare a narrower request for a peer on a host-selected connection.
/// Call only after write approval. Read-only callers cannot forward write
/// authority by choosing a low runtime mode.
///
/// # Errors
/// Refuses unrepresentable or invalid sender fields and cursors.
pub fn write(limit: Modes, hints: &Hints) -> Result<Vec<(&'static str, String)>, Denial> {
    let runtime = match limit.runtime {
        Mode::ApprovalRequired => "approval-required",
        Mode::AutoAcceptEdits => "auto-accept-edits",
        Mode::Auto => "auto",
        Mode::FullAccess => "full-access",
    };
    let interaction = match limit.interaction {
        Interaction::Default => "default",
        Interaction::Plan => "plan",
    };
    let mut fields = vec![(MODES, format!("{runtime}/{interaction}"))];
    if let Some(sender) = &hints.sender {
        fields.push((
            SENDER,
            format!(
                "{}/{}/{}",
                encode(&sender.environment)?,
                encode(&sender.thread)?,
                encode(&sender.title)?
            ),
        ));
    }
    if let Some(label) = &hints.label {
        fields.push((
            LABEL,
            encode(&label.trim().chars().take(100).collect::<String>())?,
        ));
    }
    if let Some(value) = &hints.cursor {
        if !cursor(value) {
            return Err(Denial::Invalid);
        }
        fields.push((CURSOR, value.clone()));
    }
    Ok(fields)
}
