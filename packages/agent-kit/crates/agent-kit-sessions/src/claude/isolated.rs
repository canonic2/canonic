//! A tool-free conversation that sees only what the application sends it.
use super::{ClaudeCode, ClaudeDecoder, ClaudeOptions, Event, SystemPrompt, Turn};
use crate::{Error, InputMode, Limits, NativeProcess};
use serde_json::json;
use std::time::Duration;

/// Replaces the CLI's own system prompt, which describes tools and a workspace
/// this conversation doesn't have.
const INSTRUCTIONS: &str = "Answer using only the supplied content.";

/// One native conversation without tools, settings, project files, skills,
/// MCP servers or a saved transcript. The CLI still states basic facts such as
/// the date, operating system, model and its empty temporary directory.
/// Dropping the conversation stops the process.
pub struct IsolatedConversation {
    process: Option<NativeProcess>,
}

impl ClaudeCode {
    /// Open a new conversation in an empty private directory. Empty
    /// instructions select a short neutral system prompt. A missing model
    /// leaves the choice to the account. Aliases such as `sonnet` are accepted.
    ///
    /// # Errors
    /// Fails on an invalid model or login, a private file error or a failed launch.
    pub async fn open_isolated(
        &self,
        instructions: &str,
        model: Option<&str>,
    ) -> Result<IsolatedConversation, Error> {
        if model.is_some_and(|model| !self.accepts_isolated_model(model)) {
            return Err(Error::Configuration);
        }
        let instructions = if instructions.trim().is_empty() {
            INSTRUCTIONS
        } else {
            instructions
        };
        let options = ClaudeOptions {
            system_prompt: SystemPrompt::Replace(instructions.to_owned()),
            model: model.map(str::to_owned),
            // Several questions share the process. Without tools, each takes one turn.
            stream_input: true,
            max_turns: None,
            ..ClaudeOptions::restricted()
        };
        Ok(IsolatedConversation {
            process: Some(self.launch(&options).await?),
        })
    }

    /// Whether [`Self::open_isolated`] accepts this model ID or alias.
    #[must_use]
    pub fn accepts_isolated_model(&self, model: &str) -> bool {
        let alias =
            (1..=32).contains(&model.len()) && model.bytes().all(|b| b.is_ascii_lowercase());
        alias || self.connection.accepts_model(model)
    }
}

impl IsolatedConversation {
    /// Send one message and wait for the complete answer. Later questions see
    /// the earlier ones. A failed or cancelled question ends the conversation.
    ///
    /// # Errors
    /// Fails on an ended conversation, an invalid result, a size limit or the timeout.
    pub async fn ask(&mut self, text: &str, timeout: Duration) -> Result<String, Error> {
        let process = self.process.take().ok_or(Error::Process)?;
        if timeout.is_zero() {
            return Err(Error::Timeout);
        }
        let mut input = json!({
            "type": "user",
            "message": {"role": "user", "content": text},
            "parent_tool_use_id": null,
        })
        .to_string()
        .into_bytes();
        input.push(b'\n');
        let limits = Limits {
            timeout: Some(timeout),
            ..Limits::default()
        };
        let exchange = process.exchange(input, InputMode::Interactive, limits)?;
        let mut turn = Turn::new(exchange, ClaudeDecoder::default());
        let mut answer = String::new();
        loop {
            match turn.next_event().await? {
                Event::Text(delta) => answer.push_str(&delta),
                Event::Done { block, .. } => {
                    if let Some(text) = block.as_ref().and_then(|block| block["text"].as_str()) {
                        answer.push_str(text);
                    }
                    self.process = turn.into_process();
                    return Ok(answer);
                }
            }
        }
    }
}
