//! Protocol-adapter boundary for foreground native relays.

use super::Result;
use super::{
    PrecedingTurn, Resume,
    acp::{AcpConfig, AcpRelay},
    claude::ClaudeRelay,
    codex::CodexRelay,
    error,
    reader::{Filter, Observation},
};
use crate::usage::{Coverage, Outcome, Tokens};
use canonic_mcp_kit::elicitation::{Form, Relay, Request, Response};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Instant};

pub(super) const UNSUPPORTED: &str = "Cannot relay this native request or elicitation capability";
pub(super) const INVALID: &str = "Cannot relay the invalid or unsupported input definition";
pub(super) const MISMATCH: &str = "Native request does not match this execution";
pub(super) const MAX_TEXT_BYTES: usize = 64 * 1024;

/// Native protocol and launch parameters for one provider.
#[derive(Clone, Copy)]
pub(super) enum AdapterConfig {
    Codex,
    Claude,
    Acp(AcpConfig),
}

impl From<crate::terminal::Provider> for AdapterConfig {
    fn from(p: crate::terminal::Provider) -> Self {
        use crate::terminal::Provider;
        match p {
            Provider::Codex => Self::Codex,
            Provider::Claude => Self::Claude,
            Provider::Gemini => Self::Acp(AcpConfig::gemini()),
            Provider::Agy => Self::Acp(AcpConfig::agy()),
            Provider::CopilotCli => Self::Acp(AcpConfig::copilot_cli()),
            Provider::Opencode => Self::Acp(AcpConfig::opencode()),
        }
    }
}
impl AdapterConfig {
    pub(super) fn launch_arguments(self, model: Option<&str>) -> Vec<String> {
        match self {
            Self::Codex => CodexRelay::launch_arguments(),
            Self::Claude => ClaudeRelay::launch_arguments(model),
            Self::Acp(config) => config
                .launch_args
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect(),
        }
    }

    pub(super) fn filter(self) -> Filter {
        match self {
            Self::Codex => Filter::Codex,
            Self::Claude => Filter::Claude,
            Self::Acp(_) => Filter::Acp,
        }
    }

    pub(super) fn build(self, start: ProtocolStart) -> Box<dyn RelayProtocol> {
        match self {
            Self::Codex => Box::new(CodexRelay::new(start)),
            Self::Claude => Box::new(ClaudeRelay::new(start)),
            Self::Acp(config) => Box::new(AcpRelay::new(config, start)),
        }
    }
}

pub struct ProtocolStart {
    pub prompt: String,
    pub model: Option<String>,
    pub resume: Option<String>,
    pub preceding: Option<PrecedingTurn>,
    pub checkout: PathBuf,
    pub measure: bool,
}

#[derive(PartialEq, Eq)]
pub(super) enum Reply {
    Mcp,
    CodexCommand,
    ClaudePermission(Value),
    AcpPermission {
        allow: String,
        reject: Option<String>,
    },
}

#[derive(PartialEq, Eq)]
pub(super) struct Source {
    pub(super) id: Value,
    pub(super) reply: Reply,
}

/// Shared host I/O and turn state exposed to a [`RelayProtocol`] step.
pub(super) struct Context<'a> {
    pub(super) send_frame: &'a mut dyn FnMut(&Value) -> Result<()>,
    pub(super) observation: &'a Observation,
    pub(super) questions: &'a mut Relay<Source>,
    pub(super) text: &'a mut String,
    pub(super) ended_at: &'a mut Option<Instant>,
}

impl Context<'_> {
    pub(super) fn send(&mut self, frame: &Value) -> Result<()> {
        (self.send_frame)(frame)
    }

    pub(super) fn observation(&self) -> &Observation {
        self.observation
    }

    pub(super) fn withdraw(&mut self, id: &Value) {
        self.questions.withdraw(|source| &source.id == id);
    }

    pub(super) fn set_text(&mut self, text: &Value) {
        if let Some(text) = text.as_str() {
            text[..text.floor_char_boundary(MAX_TEXT_BYTES)].clone_into(self.text);
        }
    }

    pub(super) fn append_text(&mut self, chunk: &str) {
        let remaining = MAX_TEXT_BYTES.saturating_sub(self.text.len());
        if remaining > 0 {
            let end = chunk.floor_char_boundary(chunk.len().min(remaining));
            self.text.push_str(&chunk[..end]);
        }
    }

    pub(super) fn mark_ended(&mut self, at: Instant) {
        self.questions.withdraw(|_| true);
        *self.ended_at = Some(at);
    }
}

/// Per-protocol state machine driving one foreground native turn.
pub(super) trait RelayProtocol: Send {
    fn initialize(&mut self, client: &super::Client) -> Value;
    fn request_id<'a>(&self, frame: &'a Value) -> Option<&'a Value>;
    fn parse_request(
        &self,
        frame: &Value,
        id: &Value,
        execution: &str,
        url_id: &str,
    ) -> std::result::Result<(Source, Request), &'static str>;
    fn format_response(&self, source: Source, response: &Response) -> Value;
    fn format_error(&self, id: &Value, reason: &str) -> Value;
    /// Processes one inbound non-request frame. Returns `Some(outcome)` when
    /// the turn is complete and no further frames are needed.
    fn handle_frame(
        &mut self,
        frame: &Value,
        at: Instant,
        ctx: &mut Context<'_>,
    ) -> Result<Option<Outcome>>;
    /// Handles protocol-specific deadlines (such as Codex history verification).
    fn on_tick(&mut self, _now: Instant, _ctx: &mut Context<'_>) -> Result<Option<Outcome>> {
        Ok(None)
    }
    /// Returns `Some(outcome)` if a peer disconnect settles the turn cleanly
    /// (for example while optional post-turn usage history is pending).
    fn on_disconnect(&mut self) -> Option<Outcome> {
        None
    }
    /// Returns `true` if a parent stop signal during optional post-turn
    /// verification should still preserve the already-completed outcome.
    fn finish_on_stop(&mut self) -> Option<Outcome> {
        None
    }
    fn progress(&self) -> &'static str;
    fn resumable(&self, obs: &Observation) -> Option<Resume>;
    fn finish_usage(
        &mut self,
        outcome: Outcome,
        obs: &Observation,
    ) -> (Tokens, Coverage, Option<String>);
}

pub(super) fn bind_session(expected: &mut Option<String>, session: &Value) -> Result<String> {
    let id = session.as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= 512
            && !id.starts_with('-')
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    });
    let Some(id) = id.filter(|id| expected.as_deref().is_none_or(|want| *id == want)) else {
        return Err(error(
            "agent_protocol",
            "The agent did not confirm the expected session ID",
        ));
    };
    Ok(expected.take().unwrap_or_else(|| id.to_owned()))
}

pub(super) fn mcp_request(
    execution: &str,
    host: &str,
    server: &str,
    params: &Value,
    url_id: &str,
    detail: Option<&Value>,
) -> std::result::Result<Request, &'static str> {
    let mut params = params.clone();
    let message = params["message"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or(INVALID)?;
    let mut message = format!(
        "{host} · execution {execution} · MCP server {}\n{message}",
        json!(server)
    );
    if let Some(detail) = detail {
        use std::fmt::Write as _;
        let _ = write!(message, "\nTool arguments: {detail}");
    }
    params["message"] = json!(message);
    Request::from_params(&params, Some(url_id)).map_err(|_| INVALID)
}

pub(super) fn confirmation(
    execution: &str,
    title: &str,
    message: &str,
    reply: Reply,
) -> std::result::Result<(Request, Reply), &'static str> {
    let form =
        Form::new(json!({"type":"object","properties":{}})).expect("empty confirmation form");
    let question = Request::form(&format!("{title} · execution {execution}\n{message}"), form)
        .map_err(|_| INVALID)?;
    Ok((question, reply))
}
