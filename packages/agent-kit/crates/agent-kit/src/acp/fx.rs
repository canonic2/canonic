//! fx ACP v1 extensions for a single session per connection.
//! The caller owns permission policy and the provider's shared profile.

pub mod children;
pub mod settings;

use super::{
    Client, Content, Event, Instructions, Open, Session, Steering, Update, invalid, protocol,
    unsupported,
};
use crate::relay::Result;
use serde_json::{Value, json};

const MAX_TEXT: usize = 64 * 1024;

/// A successful request alone is insufficient to prove delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Receipt {
    Absorbed,
    Dropped,
    Declined,
}

/// Check the reply against the ID returned by the steer on this connection.
/// Other errors or missing metadata leave delivery unknown.
#[must_use]
pub fn receipt(event: &Event, session: &str, request: u64) -> Option<Receipt> {
    let Event::Reply {
        id,
        method: "session/prompt",
        session: Some(target),
        result,
    } = event
    else {
        return None;
    };
    if *id != request || session != target {
        return None;
    }
    match result {
        Ok(data) => match data["_meta"]["fx"]["steering"].as_str()? {
            "absorbed" => Some(Receipt::Absorbed),
            "dropped" => Some(Receipt::Dropped),
            _ => None,
        },
        Err(data) if data["code"] == -32_600 => Some(Receipt::Declined),
        Err(_) => None,
    }
}

/// Commands can use a model. The host approves the operation and its cost.
#[derive(Clone, Copy)]
pub enum Command<'a> {
    Compact,
    Rename(Option<&'a str>),
}

impl Client {
    fn fx_idle(&self) -> Result<&Value> {
        if self.version() != Some(1) {
            return Err(unsupported());
        }
        if !self.pending.is_empty() {
            return Err(invalid());
        }
        self.ready()
    }

    /// Open a native session. Approve profile servers separately from
    /// the explicit server list. Appended instructions persist on load.
    ///
    /// # Errors
    /// Requires idle ACP v1 and a supported operation. Only a new session
    /// can receive instructions.
    pub fn open_fx(
        &mut self,
        session: Open<'_>,
        options: &Session<'_>,
        profile_servers: bool,
        append: Option<&str>,
    ) -> Result<Value> {
        self.fx_idle()?;
        if matches!(session, Open::Fork(_))
            || append.is_some_and(|text| {
                !matches!(session, Open::New) || text.len() > MAX_TEXT || text.trim().is_empty()
            })
        {
            return Err(unsupported());
        }
        self.open_configured(
            session,
            options,
            append.map(Instructions::Append),
            &[],
            profile_servers.then(|| json!({"fx":{"profileMcpServers":true}})),
        )
    }

    /// Request the active account's native allowance view. Context usage
    /// updates do not carry this information.
    ///
    /// # Errors
    /// Refuses a busy or unsupported connection.
    pub fn usage_fx(&mut self, session: &str) -> Result<Value> {
        if self.fx_idle()?["_meta"]["fx"]["sessionUsage"] != true {
            return Err(unsupported());
        }
        self.send(
            "_fx/session/usage",
            json!({"sessionId":protocol::id(session)?}),
        )
    }

    /// Issue a command only from a matching live command list. Embedded
    /// hosts without commands would interpret the text as user input.
    ///
    /// # Errors
    /// Rejects another session, unsupported commands and malformed titles.
    pub fn command_fx(
        &mut self,
        session: &str,
        commands: &Update,
        command: Command<'_>,
    ) -> Result<Value> {
        self.fx_idle()?;
        let (name, text) = match command {
            Command::Compact => ("compact", "/compact".to_owned()),
            Command::Rename(None) => ("rename", "/rename".to_owned()),
            Command::Rename(Some(title)) => {
                if title.len() > 240
                    || title.trim().is_empty()
                    || title.chars().any(char::is_control)
                {
                    return Err(invalid());
                }
                ("rename", format!("/rename {title}"))
            }
        };
        if commands.session != session
            || commands.data["sessionUpdate"] != "available_commands_update"
            || !commands.data["availableCommands"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["name"] == name))
        {
            return Err(unsupported());
        }
        self.prompt(session, &[Content::Text(&text)])
    }

    /// Start a turn eligible for native steering when advertised.
    ///
    /// # Errors
    /// Requires idle ACP v1 and rejects blocks fx silently skips.
    pub fn prompt_fx(&mut self, session: &str, blocks: &[Content<'_>]) -> Result<Value> {
        let steering = self.fx_idle()?["_meta"]["fx"]["steering"] == true;
        for block in blocks {
            match block {
                Content::Link { .. } | Content::Audio { .. } => return Err(unsupported()),
                Content::Block(data)
                    if !matches!(data["type"].as_str(), Some("text" | "image" | "resource")) =>
                {
                    return Err(unsupported());
                }
                _ => {}
            }
        }
        let frame = self.prompt(session, blocks)?;
        if steering {
            self.pending
                .get_mut(&self.next)
                .ok_or_else(invalid)?
                .steering = Steering::Fx;
        }
        Ok(frame)
    }

    /// Submit text to an existing prompt. Drain both replies, including
    /// after cancellation, and check the follow-up with [`receipt`].
    ///
    /// # Errors
    /// Rejects an unsupported, late or foreign request or invalid text.
    pub fn steer_fx(&mut self, session: &str, first: u64, text: &str) -> Result<Value> {
        let prompt = self.pending.get(&first).ok_or_else(invalid)?;
        if !matches!(prompt.steering, Steering::Fx)
            || prompt.session.as_deref() != Some(session)
            || text.trim().is_empty()
            || text.len() > MAX_TEXT
        {
            return Err(invalid());
        }
        self.send("session/prompt", json!({
            "sessionId":session, "prompt":[{"type":"text","text":text}], "_meta":{"fx":{"steer":true}}
        }))
    }
}
