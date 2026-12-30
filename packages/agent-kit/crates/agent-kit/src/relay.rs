//! One native coding-agent turn, including session binding and one-shot questions.
//! The caller owns process I/O, cancellation, authorization and persistence.
mod acp;
mod adapter;
mod claude;
mod codex;
mod deferred;
mod launch;
mod reader;
#[cfg(test)]
mod tests;
mod usage;
use crate::{
    terminal::Provider,
    usage::{Coverage, Outcome, Tokens},
};
pub use acp::AcpConfig;
pub(crate) use adapter::AdapterConfig;
pub use adapter::ProtocolStart;
use adapter::{Context, RelayProtocol, Source};
use canonic_mcp_kit::elicitation::Relay;
pub use canonic_mcp_kit::elicitation::{Request, Requests, Response};
pub use claude::{ClaudeInputs, ClaudePlans, ClaudeQuestions};
pub use codex::{CodexInputs, CodexTool, HistoryImport};
pub(crate) use deferred::Inbox;
pub use deferred::{DeferredQuestion, Delivery, QuestionItem};
pub use launch::{Launch, LaunchOptions};
use reader::Observation;
pub use reader::{FRAME_BYTES, Monitor, Reader, Received};
use serde_json::Value;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// How long Codex usage history may take to answer before the turn goes on
/// without a usage baseline. It bounds that optional read, never the turn.
const HISTORY_LIMIT: Duration = Duration::from_secs(2);
/// The latest native request IDs kept to refuse a repeated one. A turn may ask
/// any number of questions.
pub const RECENT_REQUESTS: usize = 128;
/// The declined requests a result lists; the total counts the rest.
const LISTED_DECLINES: usize = 16;
/// The longest request name a result repeats from the agent.
const NAME_BYTES: usize = 128;

/// Why the provider is waiting for input. An empty form alone does not
/// identify a native approval. This classification never authorizes a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    Approval,
    Question,
}

/// The next input to present. Only the opaque key can settle it.
#[derive(Clone, Copy)]
pub struct PendingInput<'a> {
    pub key: &'a str,
    pub kind: InputKind,
    pub request: &'a Request,
}

impl PendingInput<'_> {
    /// The provider and operation context included in the elicitation.
    #[must_use]
    pub fn message(&self) -> String {
        self.request.as_value()["params"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub code: String,
    pub message: String,
}
pub type Result<T> = std::result::Result<T, Error>;
pub(crate) fn error(code: &str, message: &str) -> Error {
    Error {
        code: code.into(),
        message: message.into(),
    }
}
impl From<crate::terminal::Error> for Error {
    fn from(value: crate::terminal::Error) -> Self {
        Self {
            code: value.code.into(),
            message: value.message,
        }
    }
}
impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        error("io_error", &value.to_string())
    }
}

pub struct Client<'a> {
    pub name: &'a str,
    pub version: &'a str,
}
pub struct PrecedingTurn {
    pub id: String,
    pub counters: Tokens,
}
/// Native continuation data. Bind it to the originating account and workspace.
pub struct Resume {
    pub kind: String,
    pub session: String,
    pub preceding: Option<PrecedingTurn>,
}

/// A foreground integration. Custom ACP agents gain no implicit terminal,
/// registration, workspace trust or connected-control capabilities.
#[derive(Clone, Copy)]
pub enum Integration {
    Builtin(Provider),
    Acp(AcpConfig),
}

impl From<Provider> for Integration {
    fn from(provider: Provider) -> Self {
        Self::Builtin(provider)
    }
}

impl From<AcpConfig> for Integration {
    fn from(config: AcpConfig) -> Self {
        Self::Acp(config)
    }
}

impl Integration {
    pub(crate) fn protocol(self) -> AdapterConfig {
        match self {
            Self::Builtin(provider) => provider.integration().protocol,
            Self::Acp(config) => AdapterConfig::Acp(config),
        }
    }
}

#[must_use]
pub fn launch_arguments(provider: impl Into<Integration>, model: Option<&str>) -> Vec<String> {
    provider.into().protocol().launch_arguments(model)
}

/// A native request that the relay could not offer to the caller.
#[derive(Debug, serde::Serialize)]
pub struct DeclinedRequest {
    /// Bounded protocol method or tool name, without argument values.
    pub request: String,
    pub reason: &'static str,
}

/// What the agent asked for, in its own protocol's terms.
fn request_name(frame: &Value) -> String {
    let request = &frame["request"];
    let name = frame["method"]
        .as_str()
        .or_else(|| request["subtype"].as_str())
        .unwrap_or("unknown");
    let mut name = match request["tool_name"].as_str() {
        Some(tool) => format!("{name} {tool}"),
        None => name.to_owned(),
    };
    name.truncate(name.floor_char_boundary(NAME_BYTES));
    name
}

/// Default retained answer size, independent of the native frame limit.
pub const DEFAULT_TEXT_BYTES: usize = 64 * 1024;

/// Keep a prefix. If a scalar straddles the boundary, never fill the gap
/// with later text from the same answer.
struct AnswerText {
    value: String,
    limit: usize,
    truncated: bool,
}

impl AnswerText {
    fn new(limit: usize) -> Self {
        Self {
            value: String::new(),
            limit,
            truncated: false,
        }
    }

    fn append(&mut self, chunk: &str) {
        if self.truncated {
            return;
        }
        let remaining = self.limit.saturating_sub(self.value.len());
        let end = chunk.floor_char_boundary(chunk.len().min(remaining));
        self.value.push_str(&chunk[..end]);
        self.truncated = end < chunk.len();
    }
}

/// A state machine for one private connection. Stop driving it on error.
pub struct Turn {
    protocol: Box<dyn RelayProtocol>,
    pub(crate) inbox: Inbox,
    observation: Observation,
    execution: String,
    seen: VecDeque<Value>,
    declined: Vec<DeclinedRequest>,
    declined_total: usize,
    questions: Relay<Source>,
    text: AnswerText,
    ended_at: Option<Instant>,
    outcome: Option<Outcome>,
}

impl Turn {
    /// Start the reader before sending the returned initialization message.
    #[must_use]
    pub fn start(
        provider: impl Into<Integration>,
        client: &Client<'_>,
        execution: String,
        start: ProtocolStart,
    ) -> (Self, Reader, Value) {
        Self::begin(
            provider.into().protocol(),
            client,
            execution,
            start,
            None,
            codex::Options::default(),
            None,
        )
    }

    /// Start Codex with explicit native thread instructions. The user input
    /// remains a separate turn. Use the same instructions when resuming.
    #[must_use]
    pub fn start_codex(
        client: &Client<'_>,
        execution: String,
        start: ProtocolStart,
        base_instructions: String,
    ) -> (Self, Reader, Value) {
        Self::begin(
            AdapterConfig::Codex(CodexInputs::NONE),
            client,
            execution,
            start,
            Some(base_instructions),
            codex::Options::default(),
            None,
        )
    }

    fn begin(
        config: AdapterConfig,
        client: &Client<'_>,
        execution: String,
        start: ProtocolStart,
        base_instructions: Option<String>,
        codex: codex::Options,
        acp: Option<std::sync::Arc<crate::acp::Setup>>,
    ) -> (Self, Reader, Value) {
        let filter = config.filter();
        let measure = start.measure;
        let observation = Observation::new(filter, measure);
        let reader = Reader {
            source: observation.clone(),
            filter,
            measure,
            monitor: None,
        };
        let mut protocol = config.build(start, base_instructions, codex, acp);
        let init = protocol.initialize(client);
        (
            Self {
                protocol,
                inbox: Inbox::default(),
                observation,
                execution,
                seen: VecDeque::new(),
                declined: Vec::new(),
                declined_total: 0,
                questions: Relay::default(),
                text: AnswerText::new(DEFAULT_TEXT_BYTES),
                ended_at: None,
                outcome: None,
            },
            reader,
            init,
        )
    }
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text.value
    }

    /// Whether the retained answer is a prefix of a larger answer.
    #[must_use]
    pub fn text_truncated(&self) -> bool {
        self.text.truncated
    }
    #[must_use]
    pub fn progress(&self) -> &'static str {
        self.protocol.progress()
    }
    /// Outstanding startup failures on this turn's bound Codex thread.
    #[must_use]
    pub fn mcp_startup_failures(&self) -> &[crate::codex::startup::Failure] {
        self.protocol.mcp_startup_failures()
    }
    /// The first 16 declines, including a decline whose reply failed to send.
    #[must_use]
    pub fn declined_requests(&self) -> &[DeclinedRequest] {
        &self.declined
    }
    /// Total declines, including any beyond the retained list.
    #[must_use]
    pub fn declined_total(&self) -> usize {
        self.declined_total
    }
    #[must_use]
    pub fn questions(&self) -> Option<Requests> {
        self.questions.requests()
    }
    #[must_use]
    pub fn first_question(&self) -> Option<(&str, &Request)> {
        self.pending_input().map(|input| (input.key, input.request))
    }

    /// Oldest live request with its native origin, before any presentation or clipping.
    #[must_use]
    pub fn pending_input(&self) -> Option<PendingInput<'_>> {
        let (key, source, request) = self.questions.first()?;
        let kind = source.reply.kind();
        Some(PendingInput { key, kind, request })
    }
    /// Consume a validated answer once. A withdrawn or repeated key yields no reply.
    pub fn settle(&mut self, key: &str, response: &Response) -> Option<Value> {
        self.questions
            .settle(key)
            .map(|source| self.protocol.format_response(source, response))
    }
    #[must_use]
    pub fn ended_at(&self) -> Option<Instant> {
        self.ended_at
    }
    #[must_use]
    pub fn resumable(&self) -> Option<Resume> {
        if self.outcome != Some(Outcome::Completed) {
            return None;
        }
        self.protocol.resumable(&self.observation)
    }
    pub fn finish_usage(&mut self, outcome: Outcome) -> (Tokens, Coverage, Option<String>) {
        self.protocol.finish_usage(outcome, &self.observation)
    }
    /// Retire any unanswered requests. A disconnect never changes a completed result.
    pub fn on_disconnect(&mut self) -> Option<Outcome> {
        self.questions.withdraw(|_| true);
        self.outcome = self.outcome.or_else(|| self.protocol.on_disconnect());
        self.outcome
    }
    pub fn finish_on_stop(&mut self) -> Option<Outcome> {
        self.questions.withdraw(|_| true);
        self.outcome = self.outcome.or_else(|| self.protocol.finish_on_stop());
        self.outcome
    }
    /// Pass a received frame, or None for a timer tick. Only optional history reads expire.
    ///
    /// # Errors
    /// Unsupported input is declined and the turn continues. Returns an error
    /// for repeated requests, protocol failures and failed writes. Stop driving the turn after an error.
    pub fn advance(
        &mut self,
        frame: Option<&Value>,
        at: Instant,
        mut send: impl FnMut(&Value) -> Result<()>,
    ) -> Result<Option<Outcome>> {
        if self.outcome.is_some() {
            return Ok(self.outcome);
        }
        if frame.is_some_and(|message| self.inbox.acknowledge(message)) {
            return Ok(None);
        }
        if let Some(frame) = frame
            && let Some(id) = self.protocol.request_id(frame).cloned()
        {
            self.offer(frame, &id, &mut send)?;
            return Ok(None);
        }
        let mut ctx = Context {
            inbox: &mut self.inbox,
            send_frame: &mut send,
            observation: &self.observation,
            questions: &mut self.questions,
            text: &mut self.text,
            ended_at: &mut self.ended_at,
        };
        self.outcome = match frame {
            Some(frame) => self.protocol.handle_frame(frame, at, &mut ctx)?,
            None => self.protocol.on_tick(at, &mut ctx)?,
        };
        if self.outcome.is_some() {
            self.questions.withdraw(|_| true);
        }
        Ok(self.outcome)
    }
    fn offer(
        &mut self,
        frame: &Value,
        id: &Value,
        send: &mut dyn FnMut(&Value) -> Result<()>,
    ) -> Result<()> {
        if self.seen.contains(id) {
            return Err(error(
                "agent_protocol",
                &format!("Native request ID repeated by {}", request_name(frame)),
            ));
        }
        if self.seen.len() == RECENT_REQUESTS {
            self.seen.pop_front();
        }
        self.seen.push_back(id.clone());
        let mut nonce = [0; 16];
        let question = getrandom::fill(&mut nonce)
            .map(|()| format!("{:032x}", u128::from_be_bytes(nonce)))
            .map_err(|_| "Cannot create input identity")
            .and_then(|url_id| {
                self.protocol
                    .parse_request(frame, id, &self.execution, &url_id)
            });
        let result = question.and_then(|(source, question)| {
            self.questions
                .offer(source, question)
                .map_err(|_| "Relay input capacity is exhausted")
        });
        if let Err(reason) = result {
            self.declined_total = self.declined_total.saturating_add(1);
            if self.declined.len() < LISTED_DECLINES {
                self.declined.push(DeclinedRequest {
                    request: request_name(frame),
                    reason,
                });
            }
            let reply = self.protocol.format_error(id, reason);
            send(&reply)?;
        }
        Ok(())
    }
}
