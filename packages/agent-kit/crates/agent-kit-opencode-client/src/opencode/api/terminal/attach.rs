use super::{Error, Pty, Request, Response, Scope, data};
use crate::opencode::api::Ticket;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Observer,
    Controller { takeover: bool },
}

#[derive(Clone, Copy)]
pub enum Attach<'a> {
    /// Omit the cursor for retained output or use -1 for the current end.
    Local { cursor: Option<i64> },
    Persistent {
        attachment: &'a str,
        cursor: u64,
        role: Role,
        framed: bool,
    },
}

impl Pty<'_> {
    /// Prepare a socket upgrade for an authenticated transport. The host
    /// must explicitly authorize controller access and any takeover.
    ///
    /// # Errors
    /// Rejects incompatible modes, obsolete locations and invalid cursors.
    pub fn upgrade(&self, attach: Attach<'_>) -> Result<Request, Error> {
        let mut query = Vec::new();
        let operation = match (&self.terminals.scope, attach) {
            (Scope::Local(_), Attach::Local { cursor }) => {
                super::local::validate(cursor)?;
                if let Some(value) = cursor {
                    query.push(("cursor".into(), value.to_string()));
                }
                "pty.connect"
            }
            (
                Scope::Session(_),
                Attach::Persistent {
                    attachment,
                    cursor,
                    role,
                    framed,
                },
            ) => {
                if attachment.trim().is_empty() || cursor > super::local::MAX_CURSOR {
                    return Err(Error::Parameters);
                }
                query.push(("attachment_id".into(), attachment.to_owned()));
                query.push(("cursor".into(), cursor.to_string()));
                let mode = match role {
                    Role::Observer => "observer",
                    Role::Controller { takeover } => {
                        if takeover {
                            query.push(("takeover".into(), "true".into()));
                        }
                        "controller"
                    }
                };
                query.push(("role".into(), mode.into()));
                if framed {
                    query.push(("input_protocol".into(), "1".into()));
                }
                "experimental.persistentPty.connect"
            }
            _ => return Err(Error::Parameters),
        };
        let request = self
            .terminals
            .request("GET", operation, Some(&self.id), query, None)?;
        self.terminals.api.contract(operation)?.request(&request)?;
        Ok(request)
    }

    /// Request a one-use ticket when the socket cannot carry authentication.
    /// Send the supplied header to the issuer. The resulting URL is private.
    ///
    /// # Errors
    /// Refuses another scope or protocol, malformed tickets and expired locations.
    pub fn ticket(
        &self,
        attach: Attach<'_>,
        send: impl FnOnce(Request, (&str, &str)) -> Result<Response, Error>,
    ) -> Result<Ticket<'_>, Error> {
        let upgrade = self.upgrade(attach)?;
        let group = &self.terminals;
        let operation = group.operation(
            "pty.connect.token",
            "experimental.persistentPty.connectToken",
        );
        let request = group.request("POST", operation, Some(&self.id), vec![], None)?;
        let contract = group.api.contract(operation)?;
        let started = Instant::now();
        let reply = contract.exchange(request, |r| send(r, ("x-opencode-ticket", "1")))?;
        match &group.scope {
            Scope::Local(location) => Ticket::issue(
                Some(location.clone()),
                upgrade,
                started,
                location.data(reply)?,
            ),
            Scope::Session(_) => Ticket::issue(None, upgrade, started, data(reply)?),
        }
    }
}
