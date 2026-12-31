//! Optional Node host for a subset of `OpenCode` V2 Promise and Effect plugins.
//! Execute only reviewed local modules under a host-selected OS policy.
//! Plugins are arbitrary code. Keep private state out of their environment.
use crate::sessions::{Error, InputMode, Limits, NativeProcess};
use canonic_mcp_kit::schema::PreparedSchema;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::Command};
pub mod backend;
mod host;
mod interrupt;
mod reload;
#[cfg(feature = "opencode")]
pub mod reviews;
mod rpc;
pub mod storage;
pub use host::{Delivery, Host, Invocation};
pub use interrupt::Interrupt;
pub use reload::{Generation, Reload};

/// Backpressure is distinct from an ambiguous transport failure.
#[derive(Debug, PartialEq, Eq)]
pub enum EventDelivery {
    Queued(u64),
    Full,
}

/// A single private process. Drop for immediate cancellation. Call close for
/// cooperative cleanup before releasing the child.
pub struct Plugin {
    generation: Generation,
    child: Option<NativeProcess>,
    _runner: tempfile::TempDir,
    limits: Limits,
    sequence: u64,
    manifest: Value,
    schemas: BTreeMap<String, PreparedSchema>,
    rpc: rpc::Registry,
    accepts_events: bool,
}

impl Plugin {
    /// Start a trusted Node command, including any reviewed sandbox wrapper.
    /// Provide an absolute local module and a reviewed, minimal environment.
    /// Setup can run arbitrary code even before its advertised tools are read.
    ///
    /// # Errors
    /// Returns an error for invalid setup, a mismatched ID, unsupported module,
    /// duplicate tools, invalid schemas or process failure.
    pub async fn open(
        command: Command,
        entry: &Path,
        id: &str,
        options: Value,
        location: Value,
        limits: Limits,
    ) -> Result<Self, Error> {
        Self::open_with(
            command,
            entry,
            id,
            options,
            location,
            limits,
            Host::default(),
        )
        .await
    }

    /// Open one trusted module with host-selected services and inventory.
    /// The plugin may call any exposed service during setup or later exchanges.
    ///
    /// # Errors
    /// Refuses invalid setup, failed exchanges and invalid tool definitions.
    pub async fn open_with(
        mut command: Command,
        entry: &Path,
        id: &str,
        options: Value,
        location: Value,
        limits: Limits,
        host: Host,
    ) -> Result<Self, Error> {
        if !entry.is_absolute()
            || !host.accepts(id)
            || entry.to_str().is_none()
            || id.trim().is_empty()
            || !options.is_object()
            || !location.is_object()
        {
            return Err(Error::Configuration);
        }
        let runner = tempfile::tempdir().map_err(|_| Error::Process)?;
        let program = runner.path().join("runner.mjs");
        for (name, source) in [
            ("runner.mjs", include_str!("plugin/runner.mjs")),
            ("backends.mjs", include_str!("plugin/backends.mjs")),
            ("rpc.mjs", include_str!("plugin/rpc.mjs")),
            ("catalog.mjs", include_str!("plugin/catalog.mjs")),
            ("effect.mjs", include_str!("plugin/effect.mjs")),
            ("events.mjs", include_str!("plugin/events.mjs")),
        ] {
            std::fs::write(runner.path().join(name), source).map_err(|_| Error::Process)?;
        }
        command.arg(program);
        let setup = host.setup();
        let mut plugin = Self {
            generation: Generation::new(id, &location),
            child: Some(NativeProcess::spawn(command.into())?),
            _runner: runner,
            limits,
            sequence: 0,
            manifest: Value::Null,
            schemas: BTreeMap::new(),
            rpc: rpc::Registry::new(&location, host),
            accepts_events: setup["capacity"].is_number(),
        };
        let manifest = plugin
            .invoke(
                "open",
                json!({"entry":entry,"id":id,"options":options,"location":location,"host":setup}),
            )
            .await?;
        if !manifest["hooks"]
            .as_array()
            .is_some_and(|values| values.iter().all(Value::is_string))
        {
            return Err(Error::Response);
        }
        for tool in manifest["tools"].as_array().ok_or(Error::Response)? {
            let name = tool["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or(Error::Response)?;
            if !tool["inputSchema"].is_object() {
                return Err(Error::Response);
            }
            let prepared =
                PreparedSchema::new(&tool["inputSchema"]).map_err(|_| Error::Response)?;
            if plugin.schemas.insert(name.into(), prepared).is_some() {
                return Err(Error::Response);
            }
        }
        plugin.manifest = manifest;
        Ok(plugin)
    }

    /// Treat the returned definitions and descriptions as untrusted.
    #[must_use]
    pub fn manifest(&self) -> &Value {
        &self.manifest
    }

    /// Replay agent transforms on a fresh host-supplied catalog. New entries
    /// start with only an ID. Inspect every proposed change, including system
    /// instructions and permissions, before using the returned catalog.
    ///
    /// # Errors
    /// Refuses duplicate IDs, a missing default or a failed transform.
    pub async fn agents(
        &mut self,
        agents: &[Value],
        default: Option<&str>,
    ) -> Result<Value, Error> {
        self.invoke("agents", json!({"agents":agents,"defaultID":default}))
            .await
    }

    /// Run registrations in order. The returned event is only a proposal.
    /// Check the final arguments against host policy before any action.
    ///
    /// # Errors
    /// Refuses unregistered hooks and malformed events or failed exchanges.
    pub async fn hook(&mut self, name: &str, event: Value) -> Result<Value, Error> {
        if !event.is_object()
            || !self.manifest["hooks"]
                .as_array()
                .is_some_and(|hooks| hooks.iter().any(|h| h == name))
        {
            return Err(Error::Request);
        }
        self.invoke("hook", json!({"name":name,"event":event}))
            .await
    }

    /// Review the exact final tool definition and validated input before
    /// invoking. Results and progress remain private to the application.
    ///
    /// # Errors
    /// Rejects unknown tools, invalid arguments, denial or exchange failure.
    pub async fn execute(
        &mut self,
        name: &str,
        input: Value,
        approve: impl FnOnce(&Value, &Value) -> bool,
    ) -> Result<Value, Error> {
        self.execute_with(name, input, approve, None)
            .await?
            .ok_or(Error::Response)
    }

    /// Run a tool with optional cooperative cancellation. None means the
    /// call was skipped or the child observed cancellation. A tool may
    /// already have had side effects. Never retry it automatically.
    ///
    /// # Errors
    /// Reports the same admission and process failures as [`Self::execute`].
    pub async fn execute_with(
        &mut self,
        name: &str,
        input: Value,
        approve: impl FnOnce(&Value, &Value) -> bool,
        interrupt: Option<&Interrupt>,
    ) -> Result<Option<Value>, Error> {
        if interrupt.is_some_and(Interrupt::cancelled) {
            return Ok(None);
        }
        let schema = self.schemas.get(name).ok_or(Error::Request)?;
        schema.validate(&input).map_err(|_| Error::Request)?;
        let tool = self.manifest["tools"]
            .as_array()
            .and_then(|tools| tools.iter().find(|t| t["name"] == name))
            .ok_or(Error::Request)?;
        if !input.is_object() || !approve(tool, &input) {
            return Err(Error::Request);
        }
        self.invoke_with("execute", json!({"name":name,"input":input}), interrupt)
            .await
    }

    /// Deliver one approved public event to the matching subscriptions.
    /// The count confirms enqueueing only. Check the event schema, location
    /// and disclosure policy first. Retry only a confirmed full queue.
    ///
    /// # Errors
    /// Rejects disabled delivery, malformed types, connection events,
    /// or process failure. A full queue accepts no copies.
    pub async fn event(&mut self, event: &Value) -> Result<EventDelivery, Error> {
        if !self.accepts_events
            || event["type"]
                .as_str()
                .is_none_or(|kind| kind.trim().is_empty() || kind == "server.connected")
        {
            return Err(Error::Request);
        }
        self.deliver("event", event).await
    }

    async fn deliver(&mut self, action: &str, event: &Value) -> Result<EventDelivery, Error> {
        let response = self.invoke(action, event.clone()).await?;
        if response["full"] == true {
            return Ok(EventDelivery::Full);
        }
        response["delivered"]
            .as_u64()
            .map(EventDelivery::Queued)
            .ok_or(Error::Response)
    }

    /// Run the plugin cleanup callback and release the child.
    ///
    /// # Errors
    /// Reports failure to confirm cleanup. Never reruns the callback.
    pub async fn close(mut self) -> Result<(), Error> {
        self.invoke("close", Value::Null).await.map(|_| ())
    }

    async fn invoke(&mut self, action: &str, payload: Value) -> Result<Value, Error> {
        self.invoke_with(action, payload, None)
            .await?
            .ok_or(Error::Response)
    }

    async fn invoke_with(
        &mut self,
        action: &str,
        payload: Value,
        interrupt: Option<&Interrupt>,
    ) -> Result<Option<Value>, Error> {
        if interrupt.is_some_and(Interrupt::cancelled) {
            return Ok(None);
        }
        self.sequence = self.sequence.checked_add(1).ok_or(Error::Limit)?;
        let mut request = json!({"id":self.sequence,"action":action});
        request["payload"] = payload;
        let mut bytes = serde_json::to_vec(&request).map_err(|_| Error::Request)?;
        bytes.push(b'\n');
        if bytes.len() as u64 > self.limits.record_bytes {
            return Err(Error::Limit);
        }
        let mut exchange = self.child.take().ok_or(Error::Process)?.exchange(
            bytes,
            InputMode::Interactive,
            self.limits,
        )?;
        let value = self
            .rpc
            .receive(&mut exchange, self.sequence, self.limits, interrupt)
            .await?;
        self.child = exchange.finish().await?;
        Ok(value)
    }
}
