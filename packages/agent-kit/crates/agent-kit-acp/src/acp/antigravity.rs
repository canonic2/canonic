//! Opt-in capabilities for a host-selected Antigravity ACP v1 connection.
//! No agent name, version or login option authenticates the peer.
use super::{Client, Content, Open, Session, Steering, Update, invalid, protocol, unsupported};
use crate::relay::Result;
use serde_json::{Value, json};

pub mod attachments;
pub mod mcp;
pub mod model;
pub mod permission;

/// Features observable from the current private handshake.
#[derive(Clone, Copy)]
pub struct Capabilities {
    pub release: Option<[u32; 3]>,
    pub append: bool,
    pub steering: bool,
    pub eager_mcp: bool,
}

pub(crate) fn supports_eager_mcp(agent_info: &Value) -> bool {
    agent_info["version"]
        .as_str()
        .and_then(release)
        .is_some_and(|version| version >= [1, 5, 26])
}

fn release(version: &str) -> Option<[u32; 3]> {
    let text = version.trim();
    let mut numbers = text
        .strip_prefix("agy_acp_server_")
        .or_else(|| text.strip_prefix('v'))
        .unwrap_or(text)
        .splitn(3, '.');
    let major = numbers.next()?;
    let minor = numbers.next()?;
    let patch = numbers.next()?.split(['-', '+']).next()?;
    if [major, minor, patch]
        .iter()
        .any(|s| !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some([
        major.parse().ok()?,
        minor.parse().ok()?,
        patch.parse().ok()?,
    ])
}

/// Review a possible Google login change. No login is sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Login {
    Advertised,
    /// Newer versions expose enterprise sign-in via the personal method.
    OfferGoogle,
    Unlisted,
}

/// Optional extensions. The defaults send only the standard session fields.
#[derive(Default)]
pub struct Setup<'a> {
    pub append: Option<&'a str>,
    /// Exclude these already registered names from the client server list.
    pub profile_servers: &'a [&'a str],
    /// Must be a subset of the client servers still being sent.
    pub eager: &'a [&'a str],
    /// Some v1 runtimes omit HTTP support in the handshake. Enable only
    /// when the caller has independently verified it for this version.
    pub allow_unadvertised_http: bool,
}

impl Client {
    /// # Errors
    /// Requires an initialized v1 connection.
    pub fn antigravity_capabilities(&self) -> Result<Capabilities> {
        if self.version() != Some(1) {
            return Err(unsupported());
        }
        let release = self
            .agent_info()
            .and_then(|agent| agent["version"].as_str())
            .and_then(release);
        Ok(Capabilities {
            release,
            append: self.ready()?["_meta"]["antigravity"]["systemPrompt"]["append"] == true,
            steering: release.is_some_and(|v| v >= [1, 5, 0]),
            eager_mcp: release.is_some_and(|v| v >= [1, 5, 26]),
        })
    }

    /// Inspect the selected sign-in method before calling [`Self::authenticate`].
    ///
    /// # Errors
    /// Refuses malformed or ambiguous method lists.
    pub fn antigravity_login(&self, requested: &str) -> Result<Login> {
        self.antigravity_capabilities()?;
        protocol::id(requested)?;
        let Some(methods) = self.auth_methods() else {
            return Ok(Login::Unlisted);
        };
        let mut ids = std::collections::BTreeSet::new();
        for entry in methods.as_array().ok_or_else(invalid)? {
            if !ids.insert(protocol::id(entry["id"].as_str().ok_or_else(invalid)?)?) {
                return Err(invalid());
            }
        }
        Ok(if ids.contains(requested) {
            Login::Advertised
        } else if requested == "oauth-business" && ids.contains("oauth-personal") {
            Login::OfferGoogle
        } else {
            Login::Unlisted
        })
    }

    /// Prepare a session with only the reviewed native extensions.
    ///
    /// # Errors
    /// Rejects unsupported extensions, invalid servers and unavailable operations.
    pub fn open_antigravity(
        &mut self,
        session: Open<'_>,
        options: &Session<'_>,
        setup: &Setup<'_>,
    ) -> Result<Value> {
        let caps = self.antigravity_capabilities()?;
        let mut meta = json!({});
        if let Some(append) = setup.append {
            if !caps.append {
                return Err(unsupported());
            }
            meta["systemPrompt"] = json!({"append":append});
        }
        if !setup.eager.is_empty() {
            if !caps.eager_mcp {
                return Err(unsupported());
            }
            meta["eagerMcpServers"] = json!(setup.eager);
        }
        let mut params = mcp::params(options, self.ready()?, setup)?;
        if setup.append.is_some() || !setup.eager.is_empty() {
            if matches!(session, Open::Fork(_)) {
                return Err(unsupported());
            }
            params["_meta"] = json!({"antigravity":meta});
        }
        self.open_params(session, params)
    }

    /// Begin a prompt eligible for concurrent follow-ups. The first
    /// matching activity update enables steering. Ordinary [`Self::prompt`]
    /// requests remain exclusive.
    ///
    /// # Errors
    /// Requires a compatible release and an idle session.
    pub fn prompt_antigravity(&mut self, session: &str, blocks: &[Content<'_>]) -> Result<Value> {
        if !self.antigravity_capabilities()?.steering {
            return Err(unsupported());
        }
        let frame = self.prompt(session, blocks)?;
        self.pending
            .get_mut(&self.next)
            .ok_or_else(invalid)?
            .steering = Steering::AntigravityWaiting;
        Ok(frame)
    }

    /// Send another native prompt during an active turn. Supply the first
    /// request ID on this connection. Drain every reply independently.
    ///
    /// # Errors
    /// Rejects another session, missing activity, cancellation or a late steer.
    pub fn steer_antigravity(
        &mut self,
        session: &str,
        first: u64,
        blocks: &[Content<'_>],
    ) -> Result<Value> {
        if !self.can_steer_antigravity(session, first) {
            return Err(invalid());
        }
        self.submit(session, blocks, None)
    }

    #[must_use]
    pub fn can_steer_antigravity(&self, session: &str, first: u64) -> bool {
        self.pending.get(&first).is_some_and(|p| {
            p.session.as_deref() == Some(session)
                && matches!(p.steering, Steering::AntigravityActive)
        })
    }

    pub(super) fn note_activity(&mut self, update: &Update) {
        if matches!(
            update.data["sessionUpdate"].as_str(),
            Some(
                "agent_message_chunk"
                    | "user_message_chunk"
                    | "agent_thought_chunk"
                    | "tool_call"
                    | "tool_call_update"
                    | "plan"
            )
        ) {
            for p in self.pending.values_mut() {
                if matches!(p.steering, Steering::AntigravityWaiting)
                    && p.session.as_deref() == Some(update.session.as_str())
                {
                    p.steering = Steering::AntigravityActive;
                }
            }
        }
    }
}
