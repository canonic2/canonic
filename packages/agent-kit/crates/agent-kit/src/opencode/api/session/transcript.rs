//! Private session transfer and Markdown projection. The product chooses
//! every disclosure. No URLs, attachments or tools are opened.
use super::{Error, Request, Response, Session, identifier};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Invalid {
    #[error("invalid or ambiguous session transcript")]
    Transcript,
    #[error("transcript exceeds the selected byte budget")]
    Limit,
}

/// Payloads are independent. Allowing ordinary text does not include
/// file data, native reasoning records, tool input or session metadata.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Session,
    User,
    Assistant,
    Reasoning,
    Tool,
    Attachments,
    Skill,
    Instructions,
    Shell,
    Compaction,
    Agent,
    Model,
    Location,
    Idle,
    Details,
    Other,
}

impl Kind {
    fn heading(self) -> &'static str {
        match self {
            Self::Session => "Session",
            Self::User => "User",
            Self::Assistant => "Assistant",
            Self::Reasoning => "Reasoning",
            Self::Tool => "Tool",
            Self::Attachments => "Attachments",
            Self::Skill => "Skill",
            Self::Instructions => "Instructions",
            Self::Shell => "Shell",
            Self::Compaction => "Compaction",
            Self::Agent => "Agent change",
            Self::Model => "Model change",
            Self::Location => "Location change",
            Self::Idle => "Outcome",
            Self::Details => "Details",
            Self::Other => "Other record",
        }
    }
}

/// Only explicit text fields are rendered as text. Other payloads are
/// structured JSON. The index refers to the original ordered message list.
pub struct Fragment<'a> {
    pub message: Option<usize>,
    pub kind: Kind,
    pub value: &'a Value,
}

pub enum Disclosure {
    Omit,
    Include,
    Replace(String),
}

pub struct Transcript {
    data: Value,
}

impl Session<'_> {
    /// Request an export with the caller's redaction preference. Treat
    /// even server-sanitized data as private until independently reviewed.
    ///
    /// # Errors
    /// Refuses transfer errors or inconsistent message identities.
    pub fn transcript(
        &self,
        sanitize: bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Transcript, Error> {
        Transcript::new(self.export(sanitize, send)?).map_err(|_| Error::Response)
    }
}

impl Transcript {
    /// Wrap a projected session transfer. Validate the full versioned
    /// `SessionTransfer.Data` contract first for untrusted JSON.
    ///
    /// # Errors
    /// Requires session and message IDs, distinct messages and a type
    /// for every record. Unknown record types remain private data.
    pub fn new(data: Value) -> Result<Self, Invalid> {
        identifier(&data["info"]["id"], "ses").map_err(|_| Invalid::Transcript)?;
        let mut seen = BTreeSet::new();
        for message in data["messages"].as_array().ok_or(Invalid::Transcript)? {
            let id = identifier(&message["id"], "msg_").map_err(|_| Invalid::Transcript)?;
            if !seen.insert(id) || message["type"].as_str().is_none_or(str::is_empty) {
                return Err(Invalid::Transcript);
            }
        }
        Ok(Self { data })
    }

    /// Original private JSON, including opaque records, for lossless transfer.
    #[must_use]
    pub fn data(&self) -> &Value {
        &self.data
    }

    #[must_use]
    pub fn into_data(self) -> Value {
        self.data
    }

    /// Render in message and content order. Headings are static. Fence
    /// even reviewed content so embedded markup remains literal. The
    /// caller bounds the original transfer and selects an output limit.
    ///
    /// # Errors
    /// Refuses invalid message shapes or an excessive output. No partial
    /// transcript is returned.
    pub fn markdown(
        &self,
        limit: usize,
        mut review: impl FnMut(Fragment<'_>) -> Disclosure,
    ) -> Result<String, Invalid> {
        let mut document = Document {
            value: String::new(),
            limit,
        };
        document.append("# Session transcript\n")?;
        document.add(
            Fragment {
                message: None,
                kind: Kind::Session,
                value: &self.data["info"],
            },
            &mut review,
        )?;
        for (index, message) in self.data["messages"]
            .as_array()
            .ok_or(Invalid::Transcript)?
            .iter()
            .enumerate()
        {
            let mut emit = |kind, value: &Value| {
                document.add(
                    Fragment {
                        message: Some(index),
                        kind,
                        value,
                    },
                    &mut review,
                )
            };
            project(message, &mut emit)?;
        }
        Ok(document.value)
    }
}

fn project(
    message: &Value,
    emit: &mut impl FnMut(Kind, &Value) -> Result<(), Invalid>,
) -> Result<(), Invalid> {
    let kind = match message["type"].as_str() {
        Some("user") => {
            emit(Kind::User, text(message)?)?;
            for key in ["files", "agents", "skills"] {
                if let Some(value) = message.get(key) {
                    emit(Kind::Attachments, &serde_json::json!({(key):value}))?;
                }
            }
            return details(message, &["text", "files", "agents", "skills"], emit);
        }
        Some("assistant") => {
            for part in message["content"].as_array().ok_or(Invalid::Transcript)? {
                match part["type"].as_str() {
                    Some("text") => {
                        emit(Kind::Assistant, text(part)?)?;
                        if part.as_object().is_some_and(|o| o.len() > 2) {
                            details(part, &["text"], emit)?;
                        }
                    }
                    Some("reasoning") => emit(Kind::Reasoning, part)?,
                    Some("tool") => emit(Kind::Tool, part)?,
                    _ => emit(Kind::Other, part)?,
                }
            }
            return details(message, &["content"], emit);
        }
        Some("agent-switched") => Kind::Agent,
        Some("model-switched") => Kind::Model,
        Some("location-switched") => Kind::Location,
        Some("system" | "synthetic") => Kind::Instructions,
        Some("skill") => Kind::Skill,
        Some("shell") => Kind::Shell,
        Some("compaction") => Kind::Compaction,
        Some("idle") => Kind::Idle,
        _ => Kind::Other,
    };
    emit(kind, message)
}

fn text(value: &Value) -> Result<&Value, Invalid> {
    value
        .get("text")
        .filter(|v| v.is_string())
        .ok_or(Invalid::Transcript)
}

fn details(
    input: &Value,
    skip: &[&str],
    emit: &mut impl FnMut(Kind, &Value) -> Result<(), Invalid>,
) -> Result<(), Invalid> {
    let fields = input
        .as_object()
        .ok_or(Invalid::Transcript)?
        .iter()
        .filter(|(key, _)| !skip.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    emit(Kind::Details, &Value::Object(fields))
}

struct Document {
    value: String,
    limit: usize,
}

impl Document {
    fn append(&mut self, text: &str) -> Result<(), Invalid> {
        if text.len() > self.limit.saturating_sub(self.value.len()) {
            return Err(Invalid::Limit);
        }
        self.value.push_str(text);
        Ok(())
    }

    fn add(
        &mut self,
        fragment: Fragment<'_>,
        review: &mut impl FnMut(Fragment<'_>) -> Disclosure,
    ) -> Result<(), Invalid> {
        let kind = fragment.kind;
        let value = fragment.value;
        let (content, language) = match review(fragment) {
            Disclosure::Omit => return Ok(()),
            Disclosure::Replace(value) => (value, "text"),
            Disclosure::Include if matches!(kind, Kind::User | Kind::Assistant) => (
                value.as_str().ok_or(Invalid::Transcript)?.to_owned(),
                "text",
            ),
            Disclosure::Include => (
                serde_json::to_string_pretty(value).map_err(|_| Invalid::Transcript)?,
                "json",
            ),
        };
        let mut longest = 2;
        let mut run = 0;
        for byte in content.bytes() {
            if byte == b'`' {
                run += 1;
                longest = longest.max(run);
            } else {
                run = 0;
            }
        }
        if content.len() > self.limit.saturating_sub(self.value.len()) {
            return Err(Invalid::Limit);
        }
        let fence = "`".repeat(longest + 1);
        self.append(&format!("\n## {}\n\n{fence}{language}\n", kind.heading()))?;
        self.append(&content)?;
        self.append(&format!("\n{fence}\n"))
    }
}
