//! A reusable ACP process. Use an operation for a single v1 request with
//! optional steers, or a continuous connection for concurrency and v2.
mod connection;
use super::{Client, Event, Value, invalid};
use crate::{
    relay::{self, Result},
    sessions::{Exchange, InputMode, Limits, NativeProcess, Wait},
};
pub use connection::{
    Connection,
    retirement::{Close, Retirement, Shutdown},
};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Antigravity,
    GrokBuild,
    Kiro,
    Muse,
    Fx,
    OpenCode,
}

impl Provider {
    /// Also usable with the foreground relay and standalone runtime. No
    /// provider flags grant tool access, select models or supply a prompt.
    #[must_use]
    pub fn config(self) -> relay::AcpConfig {
        let (id, name, launch_args): (_, _, &'static [&'static str]) = match self {
            Self::Antigravity => return crate::agents::agy::ACP,
            Self::GrokBuild => ("grok", "Grok Build", &["agent", "stdio"]),
            Self::Kiro => ("kiro", "Kiro", &["acp", "--agent-engine", "v3"]),
            Self::Muse => ("muse", "Muse Code", &["acp"]),
            Self::Fx => ("fx", "fx", &["acp"]),
            Self::OpenCode => ("opencode", "OpenCode", &["acp"]),
        };
        relay::AcpConfig {
            id,
            name,
            launch_args,
            elicitation_form: false,
        }
    }

    /// Append this provider's ACP arguments to a trusted program. The host
    /// chooses its profile, credentials, environment, work directory and
    /// additional flags. Use `Process::spawn` for different argument ordering.
    ///
    /// # Errors
    /// Refuses invalid command paths or failure to start the process.
    pub fn spawn(self, mut command: Command) -> Result<Process> {
        command.args(self.config().launch_args);
        Process::spawn(command)
    }
}

fn failure(e: &crate::sessions::Error) -> relay::Error {
    relay::error("acp_process", &e.to_string())
}

fn interactive(child: NativeProcess, initial: Vec<u8>, mut limits: Limits) -> Result<Exchange> {
    limits.record_bytes = limits.record_bytes.min(relay::FRAME_BYTES as u64);
    child
        .exchange(initial, InputMode::Interactive, limits)
        .map_err(|error| failure(&error))
}

fn line(client: &Client, frame: &Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(frame).map_err(|_| invalid())?;
    if bytes.len() >= client.outgoing_limit(frame) {
        return Err(invalid());
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// The child returns here only after a correlated response. Dropping a
/// running operation discards the child, even during a partial write.
pub struct Process {
    child: Option<NativeProcess>,
    client: Client,
}

/// How to apply the timeout selected in `Limits`. Output bounds are
/// cumulative in both modes.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Deadline {
    #[default]
    Request,
    /// Renew only on decoded updates for a pending v1 session load.
    LoadIdle,
}

impl Process {
    /// Use a fully configured, host-approved ACP stdio command.
    ///
    /// # Errors
    /// Requires an absolute executable and cwd and a running Tokio runtime.
    pub fn spawn(command: Command) -> Result<Self> {
        NativeProcess::spawn(command.into())
            .map(Self::from_native)
            .map_err(|error| failure(&error))
    }

    /// Take ownership of a fresh ACP stdio child before initialization.
    /// Use this when the host needs a custom launch, such as a private
    /// diagnostic file. Do not hand over an initialized connection.
    #[must_use]
    pub fn from_native(child: NativeProcess) -> Self {
        Self {
            child: Some(child),
            client: Client::default(),
        }
    }

    /// The application owns the readiness decision, including authentication.
    #[must_use]
    pub fn capabilities(&self) -> Option<&Value> {
        self.client.capabilities()
    }

    /// Inspect the handshake and prepare private attachments while idle.
    /// Only `begin` and `begin_with` may issue requests on this connection.
    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Close the input of an idle ACP child and wait for exit. Discard
    /// trailing notifications under the selected output and time limits.
    ///
    /// # Errors
    /// Refuses a retired child, pending requests, failed pipes or overflow.
    pub async fn shutdown(self, limits: Limits) -> Result<std::process::ExitStatus> {
        if !self.client.pending.is_empty() || !self.client.incoming.is_empty() {
            return Err(invalid());
        }
        let child = self.child.ok_or_else(invalid)?;
        let (status, _) = child
            .capture(Vec::new(), limits)
            .await
            .map_err(|error| failure(&error))?;
        Ok(status)
    }

    /// Send exactly one request built from this connection's client. Start
    /// with `Client::initialize`. Use the same process for authentication,
    /// configuration, session open, prompts, cancellation and close.
    ///
    /// # Errors
    /// Requires an idle process and a single prepared request. A cancelled
    /// exchange or ambiguous write cannot be resumed on this connection.
    pub fn begin(
        &mut self,
        limits: Limits,
        prepare: impl FnOnce(&mut Client) -> Result<Value>,
    ) -> Result<Operation<'_>> {
        self.begin_with(limits, Deadline::Request, prepare)
    }

    /// Select a request deadline or an idle limit for history replay.
    /// Other commands always retain their original execution budget.
    ///
    /// # Errors
    /// Returns the same preparation and transport errors as [`Self::begin`].
    pub fn begin_with(
        &mut self,
        limits: Limits,
        deadline: Deadline,
        prepare: impl FnOnce(&mut Client) -> Result<Value>,
    ) -> Result<Operation<'_>> {
        if self.child.is_none() {
            return Err(invalid());
        }
        let request = match prepare(&mut self.client) {
            Ok(frame) => frame,
            Err(error) => {
                if !self.client.pending.is_empty() {
                    self.child.take();
                }
                return Err(error);
            }
        };
        let child = self.child.take().ok_or_else(invalid)?;
        let id = request["id"].as_u64().ok_or_else(invalid)?;
        let pending = self.client.pending.get(&id).ok_or_else(invalid)?;
        if self.client.pending.len() != 1
            || request["method"] != pending.method
            || self.client.preview.requested
        {
            return Err(invalid());
        }
        let session = pending.session.clone();
        let exchange = interactive(child, line(&self.client, &request)?, limits)?;
        Ok(Operation {
            owner: self,
            exchange: Some(exchange),
            id,
            session,
            deadline,
        })
    }
}

pub struct Operation<'a> {
    owner: &'a mut Process,
    exchange: Option<Exchange>,
    id: u64,
    session: Option<String>,
    deadline: Deadline,
}

impl Operation<'_> {
    /// Watch this operation's primary prompt before racing a follow-up
    /// against its reply. This never sends a message.
    #[must_use]
    pub fn steer_watch(&self) -> Option<super::SteerWatch> {
        self.owner
            .client
            .steer_watch(self.session.as_deref()?, self.id)
    }

    /// Return each update, host request and reply. With concurrent steers,
    /// drain replies in any order until [`Self::complete`]. Inspect their results
    /// before selecting the next operation. A read failure retires this child.
    ///
    /// # Errors
    /// Rejects invalid frames, expired budgets, EOF and broken pipes.
    pub async fn next(&mut self) -> Result<Event> {
        let mut io = self.exchange.take().ok_or_else(invalid)?;
        let frame = io.next_record().await.map_err(|error| failure(&error))?;
        self.receive(io, frame).await
    }

    /// After a successful read, true when all requested replies have arrived.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.exchange.is_none()
    }

    /// A supported live form on this operation's session.
    #[must_use]
    pub fn form(&self, key: u128) -> Option<&crate::relay::Request> {
        if !self.pending(key) {
            return None;
        }
        self.owner.client.form(key, self.session.as_deref())
    }

    /// Validate the reviewed form answer and send it once.
    ///
    /// # Errors
    /// Rejects retired operations, foreign requests, invalid answers and failed writes.
    pub async fn answer_form(&mut self, key: u128, answer: &Value) -> Result<()> {
        if !self.pending(key) {
            return Err(invalid());
        }
        let frame = self
            .owner
            .client
            .answer_form(key, self.session.as_deref(), answer)?;
        self.send(&frame).await
    }

    /// Inspect a permission on this operation's session before answering.
    ///
    /// # Errors
    /// Rejects retired operations, stale keys and unsupported permissions.
    pub fn permission(&self, key: u128) -> Result<&super::permission::Request> {
        if !self.pending(key) {
            return Err(invalid());
        }
        self.owner
            .client
            .permission(key, self.session.as_deref().ok_or_else(invalid)?)
    }

    /// Deliver one reviewed native option, or cancel with `None`.
    ///
    /// # Errors
    /// Rejects stale keys, other sessions, invalid choices and failed writes.
    pub async fn decide_permission(
        &mut self,
        key: u128,
        choice: Option<(super::permission::Scope, &str)>,
    ) -> Result<()> {
        let frame = self.owner.client.decide_permission(
            key,
            self.session.as_deref().ok_or_else(invalid)?,
            choice,
        )?;
        self.send(&frame).await
    }

    /// Submit text during [`Client::prompt_fx`]. Check the returned
    /// request ID against the eventual steering receipt.
    ///
    /// # Errors
    /// Refuses inactive or cancelled prompts. A failed write retires the child.
    pub async fn steer_fx(&mut self, text: &str) -> Result<u64> {
        if self.complete() {
            return Err(invalid());
        }
        let frame = self.owner.client.steer_fx(
            self.session.as_deref().ok_or_else(invalid)?,
            self.id,
            text,
        )?;
        self.send_steer(&frame).await
    }

    /// Queue a Kiro text follow-up during [`Client::prompt_kiro`].
    /// Drain all replies and check the injection update separately.
    ///
    /// # Errors
    /// Refuses inactive or cancelled prompts. A failed write retires the child.
    pub async fn steer_kiro(&mut self, text: &str) -> Result<u64> {
        if self.complete() {
            return Err(invalid());
        }
        let frame = self.owner.client.steer_kiro(
            self.session.as_deref().ok_or_else(invalid)?,
            self.id,
            text,
        )?;
        self.send_steer(&frame).await
    }

    /// Add a native prompt to a turn opened with [`Client::prompt_antigravity`].
    /// Correlate the returned ID independently of the original prompt. Do
    /// not start another operation until every reply has been observed.
    ///
    /// # Errors
    /// Rejects unsupported or inactive turns. A failed write retires the child.
    pub async fn steer_antigravity(&mut self, blocks: &[super::Content<'_>]) -> Result<u64> {
        if self.complete() {
            return Err(invalid());
        }
        let frame = self.owner.client.steer_antigravity(
            self.session.as_deref().ok_or_else(invalid)?,
            self.id,
            blocks,
        )?;
        self.send_steer(&frame).await
    }

    /// Submit an ordered follow-up during [`Client::prompt_opencode`].
    /// Check the receipt and the primary reply in either order.
    ///
    /// # Errors
    /// Refuses inactive or cancelled prompts. A failed write retires the child.
    pub async fn steer_opencode(&mut self, blocks: &[super::Content<'_>]) -> Result<u64> {
        if self.complete() {
            return Err(invalid());
        }
        let frame = self.owner.client.steer_opencode(
            self.session.as_deref().ok_or_else(invalid)?,
            self.id,
            blocks,
        )?;
        self.send_steer(&frame).await
    }

    async fn send_steer(&mut self, frame: &Value) -> Result<u64> {
        let id = frame["id"].as_u64().ok_or_else(invalid)?;
        self.send(frame).await?;
        Ok(id)
    }

    /// Check the request again after a notification or a competing answer.
    #[must_use]
    pub fn pending(&self, key: u128) -> bool {
        self.exchange.is_some() && self.owner.client.incoming.contains_key(&key)
    }

    /// Race a human response against provider events for a live request.
    /// Pass a pinned future by mutable reference to keep it across events.
    /// Execution time pauses only during this wait. Recheck the key after
    /// each event and revalidate the proposal before calling `answer`.
    /// Neither silence nor loss of the input source implies approval.
    ///
    /// # Errors
    /// Refuses a stale key, invalid frame, failed exchange or expired budget.
    pub async fn wait_for_input<T>(
        &mut self,
        key: u128,
        input: impl Future<Output = T>,
    ) -> Result<Wait<T, Event>> {
        if !self.pending(key) {
            return Err(invalid());
        }
        let mut io = self.exchange.take().ok_or_else(invalid)?;
        match io
            .wait_for_input(input)
            .await
            .map_err(|error| failure(&error))?
        {
            Wait::Agent(frame) => self.receive(io, frame).await.map(Wait::Agent),
            Wait::Input(answer) => {
                self.exchange = Some(io);
                Ok(Wait::Input(answer))
            }
        }
    }

    async fn receive(&mut self, mut io: Exchange, frame: Value) -> Result<Event> {
        let event = self.owner.client.receive(frame)?;
        if self.deadline == Deadline::LoadIdle
            && self.owner.client.is_load_progress(self.id, &event)
        {
            io.renew_timeout().map_err(|error| failure(&error))?;
        }
        if matches!(&event, Event::Reply { .. }) && self.owner.client.pending.is_empty() {
            if !self.owner.client.incoming.is_empty() {
                return Err(invalid());
            }
            self.owner.child = io.finish().await.map_err(|error| failure(&error))?;
        } else {
            self.exchange = Some(io);
        }
        Ok(event)
    }

    /// Send an explicit, host-selected response to a live agent request.
    ///
    /// # Errors
    /// Refuses withdrawn or stale keys and failed writes.
    pub async fn answer(
        &mut self,
        key: u128,
        answer: std::result::Result<Value, Value>,
    ) -> Result<()> {
        let frame = self.owner.client.reply(key, answer)?;
        self.send(&frame).await
    }

    /// Request cancellation of this prompt. Read through its response or
    /// drop the operation to terminate the child.
    ///
    /// # Errors
    /// Refuses non-prompt operations and failed writes.
    pub async fn cancel(&mut self) -> Result<()> {
        let frame = self
            .owner
            .client
            .cancel(self.session.as_deref().ok_or_else(invalid)?)?;
        self.send(&frame).await
    }

    /// Cancel the prompt and reply to its pending permissions and forms.
    /// Read through the terminal prompt response before reusing the child.
    ///
    /// # Errors
    /// Refuses non-prompt operations and failed writes.
    pub async fn cancel_with_replies(&mut self) -> Result<()> {
        let frames = self
            .owner
            .client
            .cancel_frames(self.session.as_deref().ok_or_else(invalid)?)?;
        for frame in frames {
            self.send(&frame).await?;
        }
        Ok(())
    }

    async fn send(&mut self, frame: &Value) -> Result<()> {
        let mut io = self.exchange.take().ok_or_else(invalid)?;
        io.send(&line(&self.owner.client, frame)?)
            .await
            .map_err(|error| failure(&error))?;
        self.exchange = Some(io);
        Ok(())
    }
}
