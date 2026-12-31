//! ACP content and session parameters and lossless update classification.

use super::{invalid, unsupported};
use crate::relay::Result;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(super) fn id(value: &str) -> Result<&str> {
    if value.trim().is_empty() || value.len() > 1024 || value.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(value)
}

fn value(item: &Value) -> Result<&str> {
    id(item["value"].as_str().ok_or_else(invalid)?)
}

pub(super) fn choices(option: &Value) -> Result<Vec<&str>> {
    use std::collections::BTreeSet;
    let mut choices = Vec::new();
    for entry in option["options"].as_array().ok_or_else(invalid)? {
        if let Some(group) = entry.get("options") {
            if entry.get("value").is_some() {
                return Err(invalid());
            }
            for child in group.as_array().ok_or_else(invalid)? {
                choices.push(value(child)?);
            }
        } else {
            choices.push(value(entry)?);
        }
    }
    if choices.iter().collect::<BTreeSet<_>>().len() != choices.len() {
        return Err(invalid());
    }
    Ok(choices)
}

pub(super) fn directory(path: &Path) -> Result<&str> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    path.to_str()
        .filter(|s| !s.contains('\0'))
        .ok_or_else(invalid)
}

/// Load replays history. Resume attaches without replay. Fork creates a branch.
#[derive(Clone, Copy)]
pub enum Open<'a> {
    New,
    Load(&'a str),
    Resume(&'a str),
    Fork(&'a str),
}

/// Only pass explicitly authorized directories and reviewed MCP definitions.
/// Agents may persist access or share server configuration across sessions.
pub struct Session<'a> {
    pub cwd: &'a Path,
    pub servers: &'a [Value],
    /// Omission and an explicit empty list have different meanings.
    pub additional_directories: Option<&'a [PathBuf]>,
}

impl Session<'_> {
    pub(super) fn params(&self, caps: &Value, v2: bool) -> Result<Value> {
        if v2 && !caps["session"].is_object() {
            return Err(unsupported());
        }
        let mut names = std::collections::BTreeSet::new();
        for server in self.servers {
            let name = id(server["name"].as_str().ok_or_else(invalid)?)?;
            if !names.insert(name) {
                return Err(invalid());
            }
            if v2 {
                let kind = server["type"].as_str().ok_or_else(invalid)?;
                if !caps["session"]["mcp"][kind].is_object() {
                    return Err(unsupported());
                }
                match kind {
                    "stdio" => {
                        directory(Path::new(server["command"].as_str().ok_or_else(invalid)?))?;
                    }
                    "http" if server["url"].is_string() => {}
                    _ => return Err(invalid()),
                }
                continue;
            }
            match server.get("type").and_then(Value::as_str) {
                None | Some("stdio") if server["command"].is_string() => {}
                Some(kind @ ("http" | "sse")) if server["url"].is_string() => {
                    if caps["mcpCapabilities"][kind] != true {
                        return Err(unsupported());
                    }
                }
                _ => return Err(invalid()),
            }
        }
        let mut params = json!({"cwd":directory(self.cwd)?, "mcpServers":self.servers});
        if let Some(dirs) = self.additional_directories {
            let group = if v2 { "session" } else { "sessionCapabilities" };
            if !caps[group]["additionalDirectories"].is_object() {
                return Err(unsupported());
            }
            let mut paths = Vec::new();
            for dir in dirs {
                let path = directory(dir)?;
                if path.contains(['*', '?']) {
                    return Err(invalid());
                }
                paths.push(path);
            }
            params["additionalDirectories"] = json!(paths);
        }
        Ok(params)
    }
}

/// Caller-owned content. Binary data must already be base64 encoded.
pub enum Content<'a> {
    Text(&'a str),
    /// Text with an explicit audience, independent of the visible user message.
    Context(&'a str),
    Image {
        mime: &'a str,
        data: &'a str,
    },
    Audio {
        mime: &'a str,
        data: &'a str,
    },
    Link {
        uri: &'a str,
        name: &'a str,
    },
    Resource {
        uri: &'a str,
        text: &'a str,
    },
    Blob {
        uri: &'a str,
        mime: &'a str,
        data: &'a str,
    },
    /// Preserve caller-supplied annotations and extension fields.
    Block(&'a Value),
}

impl Content<'_> {
    pub(super) fn encode(&self, caps: &Value, v2: bool) -> Result<Value> {
        let block = match self {
            Self::Text(text) => json!({"type":"text","text":text}),
            Self::Context(text) => {
                json!({"type":"text","text":text,"annotations":{"audience":["assistant"]}})
            }
            Self::Image { mime, data } => json!({"type":"image","mimeType":mime,"data":data}),
            Self::Audio { mime, data } => json!({"type":"audio","mimeType":mime,"data":data}),
            Self::Link { uri, name } => json!({"type":"resource_link","uri":uri,"name":name}),
            Self::Resource { uri, text } => {
                json!({"type":"resource","resource":{"uri":uri,"text":text}})
            }
            Self::Blob { uri, mime, data } => {
                json!({"type":"resource","resource":{"uri":uri,"mimeType":mime,"blob":data}})
            }
            Self::Block(block) => (*block).clone(),
        };
        let required = match block["type"].as_str().ok_or_else(invalid)? {
            "resource" => "embeddedContext",
            kind @ ("image" | "audio") => kind,
            "text" | "resource_link" => return Ok(block),
            other if v2 => other,
            _ => return Ok(block),
        };
        let available = if v2 {
            caps["session"]["prompt"][required].is_object()
        } else {
            caps["promptCapabilities"][required] == true
        };
        if !available {
            return Err(unsupported());
        }
        Ok(block)
    }
}

/// Common update types. The original payload is always available.
#[derive(Debug, PartialEq, Eq)]
pub enum UpdateKind {
    State,
    ReplayComplete,
    Child,
    Terminal,
    PeerMessage,
    User,
    Message,
    Thought,
    Tool,
    ToolChange,
    Plan,
    Commands,
    Mode,
    Config,
    Session,
    Usage,
    Compaction,
    Summary,
    Other,
}

/// A single update including metadata, tool inputs, diffs and extension fields.
pub struct Update {
    pub session: String,
    pub kind: UpdateKind,
    pub data: Value,
}

impl Update {
    pub(super) fn parse(mut params: Value) -> Result<Self> {
        let session = id(params["sessionId"].as_str().ok_or_else(invalid)?)?.to_owned();
        Self::from_parts(session, params["update"].take())
    }

    /// # Errors
    /// Rejects malformed session updates.
    pub fn from_parts(session: String, data: Value) -> Result<Self> {
        let kind = match data["sessionUpdate"].as_str().ok_or_else(invalid)? {
            "state_update" => UpdateKind::State,
            "replay_complete" => UpdateKind::ReplayComplete,
            "subagent_update" => UpdateKind::Child,
            "terminal_update" | "terminal_output_chunk" => UpdateKind::Terminal,
            "session_message" | "session_message_chunk" => UpdateKind::PeerMessage,
            "user_message_chunk" | "user_message" => UpdateKind::User,
            "agent_message_chunk" | "agent_message" => UpdateKind::Message,
            "agent_thought_chunk" | "agent_thought" => UpdateKind::Thought,
            "tool_call" => UpdateKind::Tool,
            "tool_call_update" | "tool_call_content_chunk" => UpdateKind::ToolChange,
            "plan" | "plan_update" | "plan_removed" => UpdateKind::Plan,
            "available_commands_update" => UpdateKind::Commands,
            "current_mode_update" => UpdateKind::Mode,
            "config_option_update" => UpdateKind::Config,
            "session_info_update" => UpdateKind::Session,
            "usage_update" | "token_usage" => UpdateKind::Usage,
            "compaction_update" => UpdateKind::Compaction,
            "compaction_summary_chunk" => UpdateKind::Summary,
            _ => UpdateKind::Other,
        };
        Ok(Self {
            session,
            kind,
            data,
        })
    }

    /// Plain text and embedded text resources in this update, in wire
    /// order and without a display limit. Select the appropriate kind and
    /// session first. Keep thoughts separate from user-visible replies.
    pub fn text_blocks(&self) -> impl Iterator<Item = &str> {
        let content = &self.data["content"];
        let blocks = content
            .as_array()
            .map_or_else(|| std::slice::from_ref(content), Vec::as_slice);
        blocks
            .iter()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => block["text"].as_str(),
                "resource" => block["resource"]["text"].as_str(),
                _ => None,
            })
    }

    /// Provider-reported child metadata. Never treat this as authorization.
    #[must_use]
    pub fn child(&self) -> Option<&Value> {
        self.data["_meta"].get("opencode/child-session")
    }
}
