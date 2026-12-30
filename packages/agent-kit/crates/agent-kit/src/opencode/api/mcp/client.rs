use super::{Error, Location, Request, Response, Ticket};
use std::time::Instant;

impl<'a> Location<'a> {
    /// Prepare a client-hosted MCP upgrade using the transport's existing
    /// authentication. Only expose tools authorized for this name and scope.
    ///
    /// # Errors
    /// Rejects invalid client identifiers, retired locations and missing routes.
    pub fn mcp_upgrade(&self, name: &str) -> Result<Request, Error> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(Error::Parameters);
        }
        self.request(
            "GET",
            "experimental.mcp.client",
            &[],
            vec![("name".into(), name.into())],
            None,
        )
    }

    /// Request a ticket for a client without a credential-bearing socket.
    /// The transport must send the supplied header with the request.
    ///
    /// # Errors
    /// Rejects mismatched locations, missing endpoints and malformed responses.
    pub fn mcp_ticket(
        &self,
        name: &str,
        send: impl FnOnce(Request, (&str, &str)) -> Result<Response, Error>,
    ) -> Result<Ticket<'a>, Error> {
        let upgrade = self.mcp_upgrade(name)?;
        let request = self.request(
            "POST",
            "experimental.mcp.client.token",
            &[],
            vec![("name".into(), name.into())],
            None,
        )?;
        let started = Instant::now();
        let result = self.data(send(request, ("x-opencode-ticket", "1"))?)?;
        Ticket::issue(Some(self.clone()), upgrade, started, result)
    }
}

/// A dedicated MCP Kit protocol core for one accepted client connection.
/// The caller supplies the socket, tool catalog, scheduling and authorization.
#[cfg(feature = "relay")]
pub struct Host<'a> {
    location: Location<'a>,
    session: Option<canonic_mcp_kit::Session>,
}

#[cfg(feature = "relay")]
impl<'a> Host<'a> {
    /// Create a fresh protocol session after a successful upgrade.
    ///
    /// # Errors
    /// Refuses stale locations and invalid catalog configuration.
    pub fn new(
        location: &Location<'a>,
        catalog: std::sync::Arc<canonic_mcp_kit::Catalog>,
        options: canonic_mcp_kit::SessionOptions,
    ) -> Result<Self, Error> {
        location.check()?;
        let session =
            canonic_mcp_kit::Session::try_new(catalog, options).map_err(|_| Error::Parameters)?;
        Ok(Self {
            location: location.clone(),
            session: Some(session),
        })
    }

    /// Feed one complete text message. Route the resulting action to the
    /// application. Each returned JSON-RPC value occupies one text message.
    ///
    /// # Errors
    /// A closed or stale channel refuses further work. A fatal protocol
    /// message returns its final reply and retires this session.
    pub fn receive(&mut self, text: &str) -> Result<canonic_mcp_kit::Inbound, Error> {
        let action = self.protocol()?.receive(text.as_bytes());
        if matches!(action, canonic_mcp_kit::Inbound::Fatal { .. }) {
            let _ = self.close();
        }
        Ok(action)
    }

    /// Access the request contexts, initialization and completion APIs.
    ///
    /// # Errors
    /// A stale location retires all outstanding calls on the channel.
    pub fn protocol(&mut self) -> Result<&mut canonic_mcp_kit::Session, Error> {
        if self.location.check().is_err() {
            let _ = self.close();
        }
        self.session.as_mut().ok_or(Error::Transport)
    }

    /// Retire the socket's session and return any pending cancellation notice.
    /// Cancel host workers as part of the same disconnect.
    #[must_use]
    pub fn close(&mut self) -> Option<serde_json::Value> {
        self.session.take()?.close()
    }
}
