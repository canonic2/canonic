//! Native command hooks and Codex app-server items. Event payloads may contain
//! private content. Extract metadata before recording observations.
mod identity;
pub use identity::{Agent, Outcome, model_label};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod codex;

#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Client {
    Claude,
    Codex,
}

impl Client {
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        [Self::Claude, Self::Codex]
            .into_iter()
            .find(|client| client.id() == id)
    }
    /// The registration host associated with this native event stream.
    #[must_use]
    pub const fn host(self) -> &'static crate::hosts::Surface {
        match self {
            Self::Claude => &crate::agents::claude::HOST,
            Self::Codex => &crate::agents::codex::HOST,
        }
    }

    /// Canonical host ID used by native events and configuration.
    #[must_use]
    pub const fn id(self) -> &'static str {
        self.host().registration.id
    }

    /// The event stream name is its canonical host ID.
    #[must_use]
    pub fn name(self) -> &'static str {
        self.id()
    }
}

#[derive(Deserialize)]
pub struct Event {
    pub session_id: String,
    pub prompt_id: Option<String>,
    pub turn_id: Option<String>,
    pub hook_event_name: String,
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
    pub tool_use_id: Option<String>,
    pub tool_name: Option<String>,
    // Tool schemas vary. Only the matching tool's metadata is projected.
    #[serde(default)]
    pub tool_input: Value,
    #[serde(default)]
    pub tool_response: Value,
    pub model: Option<String>,
    pub to_model: Option<String>,
    pub duration_ms: Option<u64>,
    pub is_interrupt: Option<bool>,
    pub transcript_path: Option<std::path::PathBuf>,
    pub agent_transcript_path: Option<std::path::PathBuf>,
}

#[must_use]
pub fn identifier(value: &str) -> Option<&str> {
    model_label(value).then_some(value)
}

/// Session and turn lifecycle facts decoded from a provider hook. A stop
/// callback is an observation. The same child can run again later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity<'a> {
    SessionEnd,
    Model(Option<&'a str>),
    Turn(TurnEvent),
    Subagent {
        id: &'a str,
        stopped: bool,
        kind: Option<&'a str>,
        model: Option<&'a str>,
    },
    Tool,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnEvent {
    Submitted,
    Interrupted,
    Stopped,
}

pub enum Tool<'a> {
    Skill(&'a str),
    Mcp { server: &'a str, tool: &'a str },
}
/// Exact transcript paths reported by a Claude Code hook. The host authenticates
/// the hook before passing these paths to the transcript reader.
pub struct Transcript<'a> {
    pub main: &'a std::path::Path,
    pub path: &'a std::path::Path,
    pub agent: Option<&'a str>,
}

/// A Codex lifecycle hook that can be enriched from thread history.
pub struct CodexHistory<'a> {
    pub session: &'a str,
    /// A turn stop can supply completed calls and explicit child links.
    pub include_items: bool,
}

impl Event {
    #[must_use]
    pub fn starts_session(&self) -> bool {
        self.hook_event_name == "SessionStart"
    }

    /// A subagent callback may still supply just the main transcript.
    /// Associate an agent ID only with its explicit transcript path.
    #[must_use]
    pub fn claude_transcript(&self) -> Option<Transcript<'_>> {
        let main = self.transcript_path.as_deref()?;
        let (agent, path) = self
            .agent_transcript_path
            .as_deref()
            .map_or((None, main), |path| (self.agent_id.as_deref(), path));
        Some(Transcript { main, path, agent })
    }

    /// Return the session to observe on a lifecycle boundary. Per-tool callbacks
    /// need no history read.
    #[must_use]
    pub fn codex_history(&self) -> Option<CodexHistory<'_>> {
        let include_items = match self.hook_event_name.as_str() {
            "SessionStart" | "Interrupt" | "SessionEnd" => false,
            "Stop" => true,
            _ => return None,
        };
        Some(CodexHistory {
            session: identifier(&self.session_id)?,
            include_items,
        })
    }

    #[must_use]
    pub fn tool_id(&self) -> Option<&str> {
        self.tool_use_id.as_deref().and_then(identifier)
    }

    /// Native identifiers are meaningful only in the enclosing session.
    #[must_use]
    pub fn agent(&self) -> Option<&str> {
        self.agent_id.as_deref().and_then(identifier)
    }

    #[must_use]
    pub fn activity(&self) -> Activity<'_> {
        match self.hook_event_name.as_str() {
            "SessionEnd" => Activity::SessionEnd,
            "SessionStart" | "PostModelSwitch" => Activity::Model(
                self.to_model
                    .as_deref()
                    .or(self.model.as_deref())
                    .and_then(identifier),
            ),
            "UserPromptSubmit" => Activity::Turn(TurnEvent::Submitted),
            "Interrupt" => Activity::Turn(TurnEvent::Interrupted),
            "Stop" => Activity::Turn(TurnEvent::Stopped),
            name @ ("SubagentStart" | "SubagentStop") => {
                self.agent()
                    .map_or(Activity::Other, |id| Activity::Subagent {
                        id,
                        stopped: name == "SubagentStop",
                        kind: self.agent_type.as_deref().and_then(identifier),
                        model: self.model.as_deref().and_then(identifier),
                    })
            }
            "PostToolUse" | "PostToolUseFailure" => Activity::Tool,
            _ => Activity::Other,
        }
    }

    pub fn prompt(&self, host: Client) -> Option<&str> {
        match host {
            Client::Claude => self.prompt_id.as_deref(),
            Client::Codex => self.turn_id.as_deref(),
        }
        .and_then(identifier)
    }
    #[must_use]
    pub fn tool(&self, host: Client) -> Option<Tool<'_>> {
        let name = self.tool_name.as_deref()?;
        if host == Client::Claude && name == "Skill" {
            return Some(Tool::Skill(identifier(self.tool_input["skill"].as_str()?)?));
        }
        let (server, tool) = name.strip_prefix("mcp__")?.split_once("__")?;
        Some(Tool::Mcp {
            server: identifier(server)?,
            tool: identifier(tool)?,
        })
    }

    #[must_use]
    pub fn tool_outcome(&self, host: Client) -> Outcome {
        let failed = self.hook_event_name == "PostToolUseFailure"
            || (host == Client::Codex && self.tool_response["isError"] == true);
        if failed && self.is_interrupt == Some(true) {
            Outcome::Interrupted
        } else if failed {
            Outcome::Failed
        } else {
            Outcome::Completed
        }
    }
}

/// Metadata from an app-server item carrying explicit parent and child identities.
pub struct Spawn<'a> {
    pub call: &'a str,
    pub turn: &'a str,
    pub receivers: Vec<&'a str>,
    pub outcome: Outcome,
}
pub fn codex_spawn<'a>(row: &'a Value, session: &str) -> Option<Spawn<'a>> {
    let item = &row["item"];
    if item["type"] != "collabAgentToolCall"
        || row.get("threadId").is_some_and(|parent| parent != session)
        || item["tool"] != "spawnAgent"
        || item["senderThreadId"].as_str() != Some(session)
    {
        return None;
    }
    Some(Spawn {
        call: identifier(item["id"].as_str()?)?,
        turn: identifier(row["turnId"].as_str()?)?,
        receivers: item["receiverThreadIds"]
            .as_array()
            .filter(|ids| ids.len() <= 32)?
            .iter()
            .filter_map(Value::as_str)
            .filter_map(identifier)
            .filter(|receiver| *receiver != session)
            .collect(),
        outcome: match item["status"].as_str() {
            Some("completed") => Outcome::Completed,
            Some("failed") => Outcome::Failed,
            Some("interrupted") => Outcome::Interrupted,
            _ => Outcome::Incomplete,
        },
    })
}

/// An MCP call observed in Codex history. Its result is untrusted application data.
pub struct McpCall<'a> {
    pub call: &'a str,
    pub turn: &'a str,
    pub server: &'a str,
    pub tool: &'a str,
    pub outcome: Outcome,
    pub result: &'a Value,
}
#[must_use]
pub fn codex_mcp(row: &Value) -> Option<McpCall<'_>> {
    let item = &row["item"];
    if item["type"] != "mcpToolCall" {
        return None;
    }
    Some(McpCall {
        call: identifier(item["id"].as_str()?)?,
        turn: identifier(row["turnId"].as_str()?)?,
        server: identifier(item["server"].as_str()?)?,
        tool: identifier(item["tool"].as_str()?)?,
        outcome: match item["status"].as_str() {
            Some("completed") => Outcome::Completed,
            Some("failed") => Outcome::Failed,
            _ => Outcome::Incomplete,
        },
        result: &item["result"],
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn subagent_hooks_bind_an_id_only_to_a_child_transcript() {
        let mut event: Event = serde_json::from_value(json!({
            "hook_event_name":"SubagentStop", "session_id":"session", "agent_id":"child",
            "transcript_path":"/data/session.jsonl"
        }))
        .unwrap();
        let main = event.claude_transcript().unwrap();
        assert_eq!(main.path, main.main);
        assert!(main.agent.is_none());
        event.agent_transcript_path = Some("/data/session/subagents/agent-child.jsonl".into());
        let child = event.claude_transcript().unwrap();
        assert_ne!(child.main, child.path);
        assert_eq!(child.agent, Some("child"));
        assert!(matches!(
            event.activity(),
            Activity::Subagent {
                id: "child",
                stopped: true,
                ..
            }
        ));
    }

    #[test]
    fn only_a_turn_stop_requests_codex_items() {
        let mut event: Event = serde_json::from_value(json!({
            "hook_event_name":"PostToolUse", "session_id":"thread"
        }))
        .unwrap();
        assert!(event.codex_history().is_none());
        event.hook_event_name = "Interrupt".into();
        assert!(!event.codex_history().unwrap().include_items);
        event.hook_event_name = "Stop".into();
        assert!(event.codex_history().unwrap().include_items);
    }

    #[test]
    fn child_links_are_bounded_and_require_the_actual_sender() {
        let mut row = json!({"turnId":"turn","item":{"id":"call","type":"collabAgentToolCall","tool":"spawnAgent","status":"interrupted","senderThreadId":"sender","receiverThreadIds":["child",1,"invalid child"]}});
        assert!(codex_spawn(&row, "other").is_none());
        let launch = codex_spawn(&row, "sender").expect("known sender");
        assert_eq!(launch.receivers, ["child"]);
        assert_eq!(launch.outcome, Outcome::Interrupted);
        row["item"]["receiverThreadIds"] = json!(vec!["receiver"; 33]);
        assert!(codex_spawn(&row, "sender").is_none());
    }
}
