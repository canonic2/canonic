//! Codex records user input both as events and as response messages.
//! An assistant response closes the scope in which copies can match.
use super::{Message, Result, Role, Value, Window, block, content, field, len, message, title};
use std::collections::BTreeSet;

struct Prompt {
    message: Message,
    event: bool,
    turn: Option<String>,
}

#[derive(Default)]
pub(super) struct Session {
    prompts: Vec<Prompt>,
    bytes: usize,
}

/// Borrow the apparent request after complete leading Codex setup blocks.
/// This is a display hint for user-role content, never proof of authorship
/// or permission to forward the remainder. The original message is intact.
#[must_use]
pub fn codex_request_text(mut text: &str) -> Option<&str> {
    const TAGS: &[&str] = &[
        "environment_context",
        "INSTRUCTIONS",
        "user_instructions",
        "recommended_plugins",
        "image",
        "user_action",
        "in-app-browser-context",
        "external_codex_apps_open_page",
    ];
    loop {
        let start = text.trim_start();
        if start.is_empty() || start.starts_with("<user_shell_command>") {
            return None;
        }
        if let Some((_, _, rest)) = block(start, TAGS) {
            text = rest.trim_start_matches(['\n', '\r']);
        } else if let Some(rest) = start.strip_prefix("## My request for Codex:") {
            text = rest.trim_start_matches(['\n', '\r']);
        } else if start.starts_with("# AGENTS.md instructions")
            || start.starts_with("Codex could not read the local image at ")
        {
            text = start.split_once('\n')?.1;
        } else {
            return Some(text);
        }
    }
}

fn request_title(text: &str) -> Option<String> {
    title(codex_request_text(text)?, &[])
}

impl Session {
    pub(super) fn observe(&mut self, row: &Value, window: &mut Window) -> Result<()> {
        let payload = &row["payload"];
        let (text, event) = match field(row, "type") {
            Some("turn_context") => {
                if let Some(model) = field(payload, "model") {
                    window.model = Some(model.to_owned());
                }
                return Ok(());
            }
            Some("event_msg") if payload["type"] == "user_message" => (
                payload["message"].as_str().unwrap_or_default().to_owned(),
                true,
            ),
            Some("response_item") if payload["type"] == "message" => match field(payload, "role") {
                Some("assistant") => {
                    self.flush(window)?;
                    if let Some(item) = message(row, Role::Assistant, content(&payload["content"]))
                    {
                        window.push(item)?;
                    }
                    return Ok(());
                }
                Some("user") => (content(&payload["content"]), false),
                _ => return Ok(()),
            },
            _ => return Ok(()),
        };
        if let Some(message) = message(row, Role::User, text) {
            let turn = field(
                &payload["internal_chat_message_metadata_passthrough"],
                "turn_id",
            )
            .map(str::to_owned);
            self.bytes = self
                .bytes
                .saturating_add(message.cost())
                .saturating_add(len(turn.as_deref()));
            window.check(self.bytes)?;
            self.prompts.push(Prompt {
                message,
                event,
                turn,
            });
        }
        Ok(())
    }

    pub(super) fn flush(&mut self, window: &mut Window) -> Result<()> {
        // If a provider generated context alongside the matching response
        // copy, prefer the typed event for that entire turn ID. Other
        // response-only prompts and repeated typed events remain visible.
        let typed: BTreeSet<_> = self
            .prompts
            .iter()
            .filter(|p| p.event)
            .map(|p| p.message.text.trim())
            .collect();
        let covered: BTreeSet<_> = self
            .prompts
            .iter()
            .filter(|p| !p.event && typed.contains(p.message.text.trim()))
            .filter_map(|p| p.turn.as_deref())
            .collect();
        let keep: Vec<_> = self
            .prompts
            .iter()
            .map(|p| {
                p.event
                    || (!typed.contains(p.message.text.trim())
                        && !p.turn.as_deref().is_some_and(|id| covered.contains(id)))
            })
            .collect();
        for (prompt, visible) in self.prompts.drain(..).zip(keep) {
            if visible {
                if window.title.is_none() {
                    window.title = request_title(&prompt.message.text);
                }
                window.push(prompt.message)?;
            }
        }
        self.bytes = 0;
        Ok(())
    }
}
