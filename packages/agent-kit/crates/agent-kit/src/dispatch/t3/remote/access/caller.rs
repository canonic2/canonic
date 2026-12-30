//! Ownership for environment-level tools in authenticated MCP sessions.
use super::{Access, Mode, Scope};
use crate::{Error, Result};

pub(in crate::dispatch::t3) fn valid(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && id.len() <= 1024 && !id.contains(char::is_control)
}

/// A paired origin persists across provider changes and delegation.
/// Missing historical access remains restricted until local adoption.
#[derive(Clone, Copy)]
pub struct Origin {
    pub paired: Option<Access>,
    pub adopted: bool,
}

/// Trusted state at dispatch, never fields supplied by the tool. For
/// an agent, recheck its provider against the current thread owner.
/// List only pending background subagents in `background`.
#[derive(Clone, Copy)]
pub enum Caller<'a> {
    Client(&'a Scope<'a>),
    Thread {
        thread: &'a str,
        provider: &'a str,
        owner: &'a str,
        archived: bool,
        active: bool,
        background: &'a [&'a str],
        origin: Option<Origin>,
    },
}

impl<'a> Caller<'a> {
    /// Check authority over environment resources without a link owner.
    ///
    /// # Errors
    /// Refuses read-only grants, restricted links, archived or inactive
    /// threads, and requests from a previous provider instance.
    pub fn writer(self) -> Result<Option<&'a str>> {
        match self {
            Self::Client(scope) if scope.modes().is_ok() && !scope.fenced() => Ok(None),
            Self::Thread {
                thread,
                provider,
                owner,
                archived: false,
                active,
                background,
                origin,
            } if valid(thread)
                && valid(provider)
                && provider == owner
                && (active || background.contains(&provider))
                && origin.is_none_or(|link| {
                    link.adopted || matches!(link.paired, Some(Access::Write(Mode::FullAccess)))
                }) =>
            {
                Ok(Some(thread))
            }
            _ => Err(Error::invalid(
                "Environment write unavailable for this caller",
            )),
        }
    }
}
