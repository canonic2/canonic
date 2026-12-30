use super::{Client, Duration, Event, Instant, Process, Reply, Result, invalid};
use crate::codex::mcp::{Catalog, Challenge, Login, Progress, Query, Response, Start, Target};

impl Process {
    async fn mcp_response(
        &mut self,
        id: &str,
        observe: &mut impl FnMut(&Event),
    ) -> Result<Response> {
        loop {
            match self.next().await? {
                Event::Reply {
                    id: request,
                    result: Reply::Mcp(result),
                    ..
                } if request == id => return Ok(result),
                Event::Reply { .. } => return Err(invalid()),
                Event::Other(frame) if frame.get("id").is_some() => {
                    self.pipe.take();
                    return Err(invalid());
                }
                event => observe(&event),
            }
        }
    }

    /// Fetch all pages on an idle, dedicated connection. Use individual
    /// frames when the host also handles incoming requests.
    ///
    /// # Errors
    /// Rejects invalidated or failed listings, busy connections, server
    /// requests and transport errors.
    pub async fn discover_mcp(
        &mut self,
        query: Query,
        mut observe: impl FnMut(&Event),
    ) -> Result<&Catalog> {
        if !self.client.pending.is_empty() || !self.client.idle() {
            return Err(invalid());
        }
        let mut id = self
            .send(|c| c.list_mcp(query))
            .await?
            .ok_or_else(invalid)?;
        loop {
            let Response::Page { more } = self.mcp_response(&id, &mut observe).await? else {
                return Err(invalid());
            };
            if !more {
                return self.client.mcp_catalog().ok_or_else(invalid);
            }
            id = self.send(Client::more_mcp).await?.ok_or_else(invalid)?;
        }
    }

    /// Check current status, then start the requested login only when
    /// disconnected. The host owns browser approval and any callback delivery.
    ///
    /// # Errors
    /// Requires successful discovery and an unambiguous registration.
    pub async fn start_mcp_login(
        &mut self,
        target: Target,
        options: Login,
        mut observe: impl FnMut(&Event),
    ) -> Result<Progress> {
        self.discover_mcp(Query::status(&target), &mut observe)
            .await?;
        let Start::Request(frame) = self.client.mcp_login(target, options)? else {
            return Ok(Progress::Connected);
        };
        let id = self.send(|_| Ok(frame)).await?.ok_or_else(invalid)?;
        match self.mcp_response(&id, &mut observe).await? {
            Response::Challenge => Ok(Progress::Challenge),
            Response::Completed { success } => Ok(Progress::Completed { success }),
            _ => Err(invalid()),
        }
    }

    /// Access a live challenge. Callback forwarding blocks the calling thread.
    pub fn mcp_challenge(&mut self) -> Option<&mut Challenge> {
        self.pipe.as_ref()?;
        self.client.mcp_challenge()
    }

    /// Wait for native confirmation within both the host window and the
    /// process budget. On window expiry, resume later or abandon the attempt.
    ///
    /// # Errors
    /// Rejects missing or invalidated challenges, unexpected requests and
    /// failed transports.
    pub async fn wait_for_mcp_login(
        &mut self,
        window: Duration,
        mut observe: impl FnMut(&Event),
    ) -> Result<Option<bool>> {
        let until = Instant::now().checked_add(window).ok_or_else(invalid)?;
        while self.mcp_challenge().is_some() {
            let Some(remaining) = until.checked_duration_since(Instant::now()) else {
                return Ok(None);
            };
            let Some(event) = self.notice_within(remaining).await? else {
                return Ok(None);
            };
            if let Event::McpLogin { success } = event {
                return Ok(Some(success));
            }
            observe(&event);
        }
        Err(invalid())
    }

    /// Stop waiting locally without sending a cancellation or replaying login.
    pub fn abandon_mcp_login(&mut self) -> bool {
        self.client.abandon_mcp_login()
    }
}
