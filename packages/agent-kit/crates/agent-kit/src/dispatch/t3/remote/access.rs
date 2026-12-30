//! Optional limits for outside MCP clients on an already authenticated
//! connection. The application authorizes principals, links, targets and
//! operations and rechecks provider state under its dispatch lock.
pub mod caller;
#[cfg(feature = "t3-links")]
pub mod headers;

use crate::{
    dispatch::t3::policy::{Capability, Client, Mode, Summary},
    mcp::{Changes, Transport},
    relay,
};
use serde_json::Value;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Denial {
    #[error("Outside access is unavailable")]
    Unavailable,
    #[error("Outside access is read-only")]
    ReadOnly,
    #[error("Runtime mode exceeds the caller's limit")]
    Runtime,
    #[error("Interaction mode exceeds the caller's limit")]
    Interaction,
    #[error("The provider does not support the selected mode")]
    Unsupported,
    #[error("A provider-owned child cannot receive this message")]
    Child,
    #[error("Invalid mode limit")]
    Invalid,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, serde::Serialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Interaction {
    Plan,
    Default,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    pub runtime: Mode,
    pub interaction: Interaction,
}

impl Modes {
    fn check(self, target: Self) -> Result<(), Denial> {
        if target.runtime > self.runtime {
            return Err(Denial::Runtime);
        }
        if target.interaction > self.interaction {
            return Err(Denial::Interaction);
        }
        Ok(())
    }

    /// Resolve an explicit or inherited child request. A missing or empty
    /// capability list means the provider has given no restriction.
    ///
    /// # Errors
    /// Refuses escalation or an explicit unsupported choice.
    pub fn child(
        self,
        runtime: Option<Mode>,
        interaction: Option<Interaction>,
        supported: &[Mode],
    ) -> Result<Self, Denial> {
        let mut child = Self {
            runtime: runtime.unwrap_or(self.runtime),
            interaction: interaction.unwrap_or(self.interaction),
        };
        self.check(child)?;
        if !supported.is_empty() && !supported.contains(&child.runtime) {
            if runtime.is_some() {
                return Err(Denial::Unsupported);
            }
            child.runtime = supported
                .iter()
                .copied()
                .filter(|mode| *mode <= self.runtime)
                .max()
                .unwrap_or(Mode::ApprovalRequired);
        }
        Ok(child)
    }
}

#[derive(Clone, Copy)]
pub enum Access {
    ReadOnly,
    Write(Mode),
}

/// One authenticated application session. Keep the actual credentials
/// outside this object. Use a trusted, stable link ID for a paired client.
pub struct Grant {
    access: Access,
    link: Option<String>,
    expires: Option<Instant>,
}

impl Grant {
    #[must_use]
    pub fn new(access: Access, link: Option<String>, expires: Instant) -> Self {
        Self {
            access,
            link,
            expires: Some(expires),
        }
    }

    pub fn revoke(&mut self) {
        self.expires = None;
    }

    /// Resolve the current grant, administrator ceiling and request header.
    /// Recompute before every effect, including delayed work and retries.
    ///
    /// # Errors
    /// Refuses expired, withdrawn or disabled access and malformed link IDs.
    pub fn scope(
        &self,
        now: Instant,
        policy: Option<&Summary>,
        limit: Option<Modes>,
    ) -> Result<Scope<'_>, Denial> {
        if self.expires.is_none_or(|expiry| now >= expiry)
            || self.link.as_deref().is_some_and(|id| {
                id.trim().is_empty() || id.trim() != id || id.contains(char::is_control)
            })
            || policy.is_some_and(|p| {
                !p.permits_client(Client::Remote)
                    || !p.permits(Capability::McpGateway)
                    || self.link.is_some() && !p.permits(Capability::LinkedEnvironments)
            })
        {
            return Err(Denial::Unavailable);
        }
        let ceiling = policy.map_or(Mode::FullAccess, Summary::ceiling);
        let write = match self.access {
            Access::ReadOnly => None,
            Access::Write(mode) => Some(Modes {
                runtime: mode
                    .min(ceiling)
                    .min(limit.map_or(Mode::FullAccess, |v| v.runtime)),
                interaction: limit.map_or(Interaction::Default, |v| v.interaction),
            }),
        };
        Ok(Scope {
            write,
            ceiling,
            link: self.link.as_deref(),
            fenced: self.link.is_some() && !matches!(self.access, Access::Write(Mode::FullAccess)),
        })
    }
}

/// Decision for this operation only. Never save across an asynchronous wait.
pub struct Scope<'a> {
    write: Option<Modes>,
    ceiling: Mode,
    link: Option<&'a str>,
    fenced: bool,
}

impl Scope<'_> {
    /// A link paired below full access cannot edit unowned environment
    /// resources. A narrower per-request mode does not change the pairing.
    #[must_use]
    pub fn fenced(&self) -> bool {
        self.fenced
    }

    /// Stamp linked launches with this trusted identity. Never derive it
    /// from a sender label, thread title, environment hint or request body.
    #[must_use]
    pub fn link(&self) -> Option<&str> {
        self.link
    }

    /// # Errors
    /// Read-only grants cannot start, control or configure work.
    pub fn modes(&self) -> Result<Modes, Denial> {
        self.write.ok_or(Denial::ReadOnly)
    }

    /// Check access for thread metadata edits under the host's dispatch lock.
    ///
    /// # Errors
    /// Refuses read-only scopes, foreign links and broader targets.
    pub fn modify(&self, target: Modes, origin: Option<&str>) -> Result<(), Denial> {
        if self.link.is_some() && self.link != origin {
            return Err(Denial::Unavailable);
        }
        self.modes()?.check(target)
    }

    /// Check a live thread snapshot immediately before sending or stopping.
    /// Linked callers can only control threads created through the same link.
    ///
    /// # Errors
    /// Refuses foreign links, a broader target and sends to native children.
    pub fn control(
        &self,
        target: Modes,
        origin: Option<&str>,
        action: Action,
    ) -> Result<(), Denial> {
        self.modify(target, origin)?;
        if matches!(action, Action::Send { native_child: true }) {
            return Err(Denial::Child);
        }
        Ok(())
    }

    /// For operations that choose their own modes, such as managing a
    /// workflow run. Check tool availability and ownership separately.
    ///
    /// # Errors
    /// Requires the administrator's maximum and normal interaction.
    pub fn workflow(&self) -> Result<(), Denial> {
        self.modes()?.check(Modes {
            runtime: self.ceiling,
            interaction: Interaction::Default,
        })
    }

    /// For operations that require full access even under a lower ceiling.
    ///
    /// # Errors
    /// Refuses a restricted mode or plan-only interaction.
    pub fn full(&self) -> Result<(), Denial> {
        self.modes()?.check(Modes {
            runtime: Mode::FullAccess,
            interaction: Interaction::Default,
        })
    }

    /// Check a provider option against the current instance. Supply its
    /// role across all model descriptors and the exact value already held
    /// on this thread, if any.
    ///
    /// # Errors
    /// Only a full-access runtime may select a different agent-owned mode.
    pub fn option(
        &self,
        id: &str,
        role: Option<&str>,
        value: &Value,
        held: Option<&Value>,
    ) -> Result<(), Denial> {
        if self.modes()?.runtime != Mode::FullAccess
            && (id == "_t3/session-mode" || role == Some("mode"))
            && Some(value) != held
        {
            return Err(Denial::Runtime);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Send { native_child: bool },
    Stop,
}

/// The exact operation about to cross the initialized connection.
pub enum Invocation<'a> {
    List,
    Call { name: &'a str, arguments: &'a Value },
}

/// Limit a remote transport to host-reviewed tool operations. Discovery,
/// pages, launches and reconciliation all pass through the same decision.
/// A proxy call requires approval for both the envelope and its target.
pub struct Guard<T, F> {
    transport: T,
    authorize: F,
}

impl<T: Transport, F: FnMut(Invocation<'_>) -> Result<(), Denial>> Guard<T, F> {
    #[must_use]
    pub fn new(transport: T, authorize: F) -> Self {
        Self {
            transport,
            authorize,
        }
    }
}

impl<T: Transport, F: FnMut(Invocation<'_>) -> Result<(), Denial>> Transport for Guard<T, F> {
    fn request(&mut self, method: &str, params: Value) -> relay::Result<Value> {
        let denied = || relay::error("t3_access", "Outside tool operation refused");
        let invocation = match method {
            "tools/list" => Invocation::List,
            "tools/call" => Invocation::Call {
                name: params["name"].as_str().ok_or_else(denied)?,
                arguments: params
                    .get("arguments")
                    .filter(|v| v.is_object())
                    .ok_or_else(denied)?,
            },
            _ => return Err(denied()),
        };
        if let Invocation::Call {
            name: super::exposure::CALL,
            arguments,
        } = &invocation
        {
            let empty = serde_json::json!({});
            let (name, arguments) =
                super::exposure::target(arguments, &empty).ok_or_else(denied)?;
            (self.authorize)(Invocation::Call { name, arguments }).map_err(|_| denied())?;
        }
        (self.authorize)(invocation).map_err(|_| denied())?;
        self.transport.request(method, params)
    }

    fn take_changes(&mut self) -> Changes {
        self.transport.take_changes()
    }
}
