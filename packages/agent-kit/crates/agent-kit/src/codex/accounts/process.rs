use super::{Client, Event, Reply, Result, Value, invalid, models};
use crate::codex::threads::{Call, Plan, Progress, Report};
use crate::{
    relay,
    sessions::{Error, Exchange, InputMode, Limits, NativeProcess, Wait},
};
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

#[cfg(feature = "codex-mcp")]
mod mcp;

fn failure(error: &Error) -> relay::Error {
    relay::error("codex_account_process", &error.to_string())
}

/// One private Codex app-server connection. Abandoning an in-flight I/O
/// operation retires the child. Use a standalone client to share a transport.
pub struct Process {
    client: Client,
    pipe: Option<Exchange>,
    monitor: Option<relay::Monitor>,
}

impl Process {
    /// Start a fully configured app-server stdio command on a Tokio runtime.
    /// Supply an absolute program and working directory. The host chooses the
    /// arguments, environment, profile and bounds for the connection.
    ///
    /// # Errors
    /// Requires a fresh client, valid limits and successful child startup.
    pub fn spawn(command: Command, limits: Limits) -> Result<Self> {
        let client = Client::new()?;
        let child = NativeProcess::spawn(command.into()).map_err(|e| failure(&e))?;
        let pipe = child
            .exchange(
                Vec::new(),
                InputMode::Interactive,
                Limits {
                    record_bytes: limits.record_bytes.min(relay::FRAME_BYTES as u64),
                    ..limits
                },
            )
            .map_err(|e| failure(&e))?;
        Ok(Self {
            client,
            pipe: Some(pipe),
            monitor: None,
        })
    }

    /// Observe incoming private records before account or thread decoding.
    /// Includes login challenges, native error details and tool outputs.
    /// Use a separate channel per connection and inspect its loss count.
    /// Detaching stops future copies without discarding buffered records.
    pub fn set_monitor(&mut self, monitor: Option<relay::Monitor>) {
        self.monitor = monitor;
    }

    fn receive(&mut self, frame: Value) -> Result<Event> {
        if let Some(monitor) = &self.monitor {
            monitor.record(&frame);
        }
        self.client.receive(frame)
    }

    /// Prepare and write one request or notification. Start with
    /// [`Client::initialize`], inspect the reply and send [`Client::initialized`].
    /// Returns the request ID or none for notifications.
    ///
    /// # Errors
    /// A preparation or write failure retires this connection.
    pub async fn send(
        &mut self,
        prepare: impl FnOnce(&mut Client) -> Result<Value>,
    ) -> Result<Option<String>> {
        let mut pipe = self.pipe.take().ok_or_else(invalid)?;
        let frame = prepare(&mut self.client)?;
        if !frame.is_object() {
            return Err(invalid());
        }
        let mut bytes = serde_json::to_vec(&frame).map_err(|_| invalid())?;
        if bytes.len() >= relay::FRAME_BYTES {
            return Err(invalid());
        }
        bytes.push(b'\n');
        pipe.send(&bytes).await.map_err(|e| failure(&e))?;
        self.pipe = Some(pipe);
        Ok(frame["id"].as_str().map(str::to_owned))
    }

    /// Read a reply, notification or unrelated server message.
    ///
    /// # Errors
    /// End of stream, expired bounds and protocol errors retire the process.
    pub async fn next(&mut self) -> Result<Event> {
        let mut pipe = self.pipe.take().ok_or_else(invalid)?;
        let frame = pipe.next_record().await.map_err(|e| failure(&e))?;
        let event = self.receive(frame)?;
        self.pipe = Some(pipe);
        Ok(event)
    }

    /// Run a reviewed thread operation on a dedicated connection. The host
    /// approves every native request, including recovery and any rewind.
    /// Observe private notifications and record the child identity before
    /// permitting further work on a fork. Never retry an uncertain write.
    ///
    /// # Errors
    /// Rejects a busy client, account changes, unexpected server requests
    /// and protocol or transport failures. Inspect the returned report for
    /// declined calls, native errors and partially completed work.
    pub async fn run_thread(
        &mut self,
        plan: Plan,
        mut approve: impl FnMut(&Call) -> bool,
        mut observe: impl FnMut(&Event),
    ) -> Result<Report> {
        if self.pipe.is_none() {
            return Err(invalid());
        }
        let mut progress = self.client.begin_thread(plan)?;
        loop {
            if let Progress::Finished(report) = progress {
                return Ok(report);
            }
            while let Some(remaining) = self.client.thread_wait() {
                if let Some(event) = self.notice_within(remaining).await? {
                    observe(&event);
                }
            }
            let call = self.client.next_thread_call().ok_or_else(invalid)?;
            if !approve(call) {
                return self.client.decline_thread();
            }
            let request = self.send(Client::send_thread).await?.ok_or_else(invalid)?;
            progress = loop {
                match self.next().await? {
                    Event::Reply {
                        id,
                        result: Reply::Thread(step),
                        ..
                    } if id == request => break step,
                    Event::Reply { .. } => return Err(invalid()),
                    Event::Other(frame) if frame.get("id").is_some() => {
                        self.pipe.take();
                        return Err(invalid());
                    }
                    event => observe(&event),
                }
            };
        }
    }

    /// Clear archive evidence after an external change to this thread.
    pub fn forget_archive(&mut self, thread: &str) {
        self.client.forget_archive(thread);
    }

    /// Borrow a complete listing from this connection while it is usable.
    #[must_use]
    pub fn catalog(&self) -> Option<&models::Catalog> {
        self.pipe.as_ref()?;
        self.client.catalog()
    }

    /// Apply the connected client's effort selection to a complete catalog.
    ///
    /// # Errors
    /// Refuses a disconnected process or invalid selection.
    pub fn select_with_effort(
        &self,
        id: &str,
        options: models::Options,
    ) -> Result<models::Selection> {
        self.pipe.as_ref().ok_or_else(invalid)?;
        self.client.select_with_effort(id, options)
    }

    /// Fetch all pages on a dedicated, idle connection under its existing
    /// deadline and byte budget. Observe intervening private notifications.
    /// Drive individual frames for multiplexed connections and server calls.
    ///
    /// # Errors
    /// Rejects busy connections, native errors, invalidated listings,
    /// unexpected requests, expired bounds and transport failures.
    pub async fn discover_models(
        &mut self,
        query: models::Query,
        mut observe: impl FnMut(&Event),
    ) -> Result<&models::Catalog> {
        if !self.client.pending.is_empty() || !self.client.idle() {
            return Err(invalid());
        }
        let mut request = self
            .send(|client| client.models(query))
            .await?
            .ok_or_else(invalid)?;
        loop {
            match self.next().await? {
                Event::Reply {
                    id,
                    result: Reply::Models(page),
                    ..
                } if id == request => {
                    if !page.more {
                        return self.catalog().ok_or_else(invalid);
                    }
                    request = self.send(Client::more_models).await?.ok_or_else(invalid)?;
                }
                Event::Reply { .. } => return Err(invalid()),
                Event::Other(frame) if frame.get("id").is_some() => {
                    self.pipe.take();
                    return Err(invalid());
                }
                event => observe(&event),
            }
        }
    }

    async fn notice_within(&mut self, remaining: Duration) -> Result<Option<Event>> {
        let mut pipe = self.pipe.take().ok_or_else(invalid)?;
        let frame = pipe
            .next_record_within(remaining)
            .await
            .map_err(|e| failure(&e))?;
        let event = frame.map(|frame| self.receive(frame)).transpose()?;
        if matches!(&event, Some(Event::Other(frame)) if frame.get("id").is_some()) {
            return Err(invalid());
        }
        self.pipe = Some(pipe);
        Ok(event)
    }

    /// After an installed-plugin probe, optionally wait for a remote skill
    /// change on an idle connection. True includes an earlier announcement.
    /// False means the caller's window elapsed and it can scan immediately.
    /// Observe private events and rescan on subsequent changes.
    ///
    /// # Errors
    /// Rejects busy connections, account changes, unexpected server requests,
    /// unrepresentable waits and transport failures. The execution deadline
    /// is never extended by waiting for a plugin.
    pub async fn wait_for_skills(
        &mut self,
        window: Duration,
        mut observe: impl FnMut(&Event),
    ) -> Result<bool> {
        if self.pipe.is_none()
            || self.client.phase != super::Phase::Ready
            || !self.client.pending.is_empty()
            || !self.client.idle()
        {
            return Err(invalid());
        }
        let until = Instant::now().checked_add(window).ok_or_else(invalid)?;
        while !self.client.skills_announced() {
            let Some(remaining) = until.checked_duration_since(Instant::now()) else {
                return Ok(false);
            };
            let Some(event) = self.notice_within(remaining).await? else {
                return Ok(false);
            };
            observe(&event);
            if matches!(event, Event::Updated(_) | Event::Completed { .. }) {
                return Err(invalid());
            }
        }
        Ok(true)
    }

    /// Race a host decision (for example, cancel) against an active login.
    /// Human wait time is excluded from the pipe budget. Supply a bounded
    /// future if the host needs a wall deadline. Agent events take precedence.
    ///
    /// # Errors
    /// Requires an active challenge without other outstanding requests.
    pub async fn wait_for_input<T>(
        &mut self,
        input: impl Future<Output = T>,
    ) -> Result<Wait<T, Event>> {
        if !self.client.pending.is_empty()
            || !matches!(self.client.login, super::login::Flow::Active(_))
        {
            return Err(invalid());
        }
        let mut pipe = self.pipe.take().ok_or_else(invalid)?;
        let event = match pipe.wait_for_input(input).await.map_err(|e| failure(&e))? {
            Wait::Agent(frame) => Wait::Agent(self.receive(frame)?),
            Wait::Input(value) => Wait::Input(value),
        };
        self.pipe = Some(pipe);
        Ok(event)
    }

    /// Collect a completed compaction after its native reply and terminal
    /// notification have both arrived. An incomplete attempt remains active.
    pub fn take_compaction(&mut self) -> Option<super::Compacted> {
        self.pipe.as_ref()?;
        self.client.take_compaction()
    }

    /// Close idle stdin and wait for the child to exit under fresh limits.
    ///
    /// # Errors
    /// Rejects pending operations, unfinished login and failed I/O.
    pub async fn shutdown(self, limits: Limits) -> Result<ExitStatus> {
        if !self.client.pending.is_empty() || !self.client.idle() {
            return Err(invalid());
        }
        let child = self
            .pipe
            .ok_or_else(invalid)?
            .finish()
            .await
            .map_err(|e| failure(&e))?
            .ok_or_else(invalid)?;
        let (status, _) = child
            .capture(Vec::new(), limits)
            .await
            .map_err(|e| failure(&e))?;
        Ok(status)
    }
}
