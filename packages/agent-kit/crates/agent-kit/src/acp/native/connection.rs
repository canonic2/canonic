//! A connection-wide exchange. Replies, session updates and host requests
//! can arrive in any order, including after a prompt receipt.
use super::{Client, Event, Exchange, Limits, Process, Result, Value, Wait};
use super::{failure, interactive, invalid, line};
use std::time::Duration;

pub(super) mod retirement;

/// Owns one child. Discard on transport or protocol failure. A session's
/// foreground state is independent of other sessions on this connection.
pub struct Connection {
    client: Client,
    io: Option<Exchange>,
}

impl Process {
    /// Switch an idle process to continuous reading. Start here for ACP v2.
    /// Output and execution budgets cover the entire connection. The host
    /// chooses when to retire it and which reports it considers terminal.
    ///
    /// # Errors
    /// Refuses invalid limits, failed children and pending interactions.
    pub fn into_connection(self, limits: Limits) -> Result<Connection> {
        if !self.client.pending.is_empty() || !self.client.incoming.is_empty() {
            return Err(invalid());
        }
        let io = interactive(self.child.ok_or_else(invalid)?, Vec::new(), limits)?;
        Ok(Connection {
            client: self.client,
            io: Some(io),
        })
    }
}

impl Connection {
    /// Read negotiated capabilities and the latest observed foreground state.
    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Send one request, built with this connection's client. Match the ID
    /// against the eventual reply. Start with [`Client::initialize_v2`] to
    /// offer the preview protocol and check [`Client::version`] on success.
    ///
    /// # Errors
    /// Refuses invalid requests. Ambiguous preparation, cancellation or a
    /// failed write retires the child.
    pub async fn request(
        &mut self,
        prepare: impl FnOnce(&mut Client) -> Result<Value>,
    ) -> Result<u64> {
        let io = self.io.take().ok_or_else(invalid)?;
        let count = self.client.pending.len();
        let prior = self.client.next;
        let frame = match prepare(&mut self.client) {
            Ok(value) => value,
            Err(error) => {
                if self.client.pending.len() == count {
                    self.io = Some(io);
                }
                return Err(error);
            }
        };
        let id = frame["id"].as_u64().ok_or_else(invalid)?;
        let pending = self.client.pending.get(&id).ok_or_else(invalid)?;
        if id <= prior
            || self.client.pending.len() != count + 1
            || frame["method"] != pending.method
        {
            return Err(invalid());
        }
        self.io = Some(io);
        self.send(&frame).await?;
        Ok(id)
    }

    /// Read the next event, even when every request has a reply.
    ///
    /// # Errors
    /// EOF, timeout, cancellation, overflow or invalid data retires the child.
    pub async fn next(&mut self) -> Result<Event> {
        let mut io = self.io.take().ok_or_else(invalid)?;
        let frame = io.next_record().await.map_err(|error| failure(&error))?;
        self.receive(io, frame)
    }

    /// Observe for at most one interval. A quiet interval preserves partial
    /// records and does not settle any work.
    ///
    /// # Errors
    /// Returns the same read and protocol errors as [`Self::next`].
    pub async fn next_within(&mut self, window: Duration) -> Result<Option<Event>> {
        let mut io = self.io.take().ok_or_else(invalid)?;
        let frame = io
            .next_record_within(window)
            .await
            .map_err(|error| failure(&error))?;
        if let Some(frame) = frame {
            return self.receive(io, frame).map(Some);
        }
        self.io = Some(io);
        Ok(None)
    }

    fn receive(&mut self, io: Exchange, frame: Value) -> Result<Event> {
        let event = self.client.receive(frame)?;
        self.io = Some(io);
        Ok(event)
    }

    /// Check whether a host request still belongs to this live connection.
    #[must_use]
    pub fn pending(&self, key: u128) -> bool {
        self.io.is_some() && self.client.incoming.contains_key(&key)
    }

    /// Park the connection's execution timer while input remains possible.
    /// Preserve the input future across unrelated events. Check the key again
    /// after each event and authorize the exact proposal before answering.
    ///
    /// # Errors
    /// Refuses withdrawn keys, invalid frames and failed exchanges.
    pub async fn wait_for_input<T>(
        &mut self,
        key: u128,
        input: impl Future<Output = T>,
    ) -> Result<Wait<T, Event>> {
        if !self.pending(key) {
            return Err(invalid());
        }
        let mut io = self.io.take().ok_or_else(invalid)?;
        match io
            .wait_for_input(input)
            .await
            .map_err(|error| failure(&error))?
        {
            Wait::Agent(frame) => self.receive(io, frame).map(Wait::Agent),
            Wait::Input(answer) => {
                self.io = Some(io);
                Ok(Wait::Input(answer))
            }
        }
    }

    /// # Errors
    /// Rejects stale keys, invalid answers and transport failure.
    pub async fn answer(
        &mut self,
        key: u128,
        answer: std::result::Result<Value, Value>,
    ) -> Result<()> {
        let frame = self.client.reply(key, answer)?;
        self.send(&frame).await
    }

    /// Validate an authorized form answer on its original session.
    ///
    /// # Errors
    /// Rejects wrong sessions, invalid answers, stale keys and failed writes.
    pub async fn answer_form(
        &mut self,
        key: u128,
        session: Option<&str>,
        answer: &Value,
    ) -> Result<()> {
        let frame = self.client.answer_form(key, session, answer)?;
        self.send(&frame).await
    }

    /// Deliver the reviewed scope and option on this connection, or cancel.
    ///
    /// # Errors
    /// Rejects stale keys, other sessions, invalid choices and failed writes.
    pub async fn decide_permission(
        &mut self,
        key: u128,
        session: &str,
        choice: Option<(crate::acp::permission::Scope, &str)>,
    ) -> Result<()> {
        let frame = self.client.decide_permission(key, session, choice)?;
        self.send(&frame).await
    }

    /// Cancel this session's prompt. Continue reading through the v1 reply
    /// or the v2 foreground state update.
    ///
    /// # Errors
    /// Requires a live prompt and successful delivery.
    pub async fn cancel(&mut self, session: &str) -> Result<()> {
        let frame = self.client.cancel(session)?;
        self.send(&frame).await
    }

    /// Cancel one v1 prompt and send cancellation answers to its pending
    /// permission and form requests. Continue reading through the matching
    /// prompt reply. Requests from other sessions remain live.
    ///
    /// # Errors
    /// Requires a live v1 prompt. A failed write retires the connection.
    pub async fn cancel_with_replies(&mut self, session: &str) -> Result<()> {
        for frame in self.client.cancel_frames(session)? {
            self.send(&frame).await?;
        }
        Ok(())
    }

    async fn send(&mut self, frame: &Value) -> Result<()> {
        let mut io = self.io.take().ok_or_else(invalid)?;
        io.send(&line(&self.client, frame)?)
            .await
            .map_err(|error| failure(&error))?;
        self.io = Some(io);
        Ok(())
    }

    /// Close stdin after settling the work the host needs. As with
    /// [`Process::shutdown`], trailing notifications are discarded.
    ///
    /// # Errors
    /// Refuses unfinished foreground work, pending calls and broken pipes.
    pub async fn shutdown(self, limits: Limits) -> Result<std::process::ExitStatus> {
        if !self.client.preview.busy.is_empty() {
            return Err(invalid());
        }
        let child = self
            .io
            .ok_or_else(invalid)?
            .finish()
            .await
            .map_err(|error| failure(&error))?;
        Process {
            client: self.client,
            child,
        }
        .shutdown(limits)
        .await
    }
}
