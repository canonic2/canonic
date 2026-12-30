//! Run an application-selected JavaScript SDK in a private process.
//! Use a reviewed runtime command and local modules. The SDK, plugins,
//! configuration and project files may run arbitrary code or access services.
//! Apply the embedding product's OS policy and isolate credentials first.
use crate::sessions::{Error, InputMode, Limits, NativeProcess};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::Command, sync::Arc};

pub type Headers = BTreeMap<String, String>;

pub mod directory;
pub mod http;
pub mod tools;

/// Desktop browser streams over an authorized, pre-opened WebSocket.
pub const BROWSER_STREAMS: &str = include_str!("sdk/browser.mjs");

/// Standalone ES module for application-owned, resumable Code Mode cells.
pub const CODEMODE: &str = include_str!("sdk/cells.mjs");

/// Optional SQLite storage for private [`CODEMODE`] sessions.
pub const CODEMODE_CHECKPOINTS: &str = include_str!("sdk/checkpoints.mjs");

/// One-shot Code Mode automation inspection and execution in an isolated host.
pub const AUTOMATIONS: &str = include_str!("sdk/automation.mjs");

/// Calendar resolution using the host's installed Effect and `OpenCode` lifecycle.
pub const AUTOMATION_CALENDAR: &str = include_str!("sdk/calendar.mjs");

/// Standalone ES module for application-owned `models.dev` refresh and views.
pub const CATALOG: &str = include_str!("sdk/catalog.mjs");

/// Optional ES module for host-authorized Copilot catalog discovery.
pub const COPILOT: &str = include_str!("sdk/copilot.mjs");

/// Standalone ES module for application-hosted simulation RPC peers.
pub const SIMULATION: &str = include_str!("sdk/simulation.mjs");

/// Standalone ES module for inspecting the published HTTP routes and response codecs.
pub const CONTRACTS: &str = include_str!("sdk/contracts.mjs");

/// Standalone ES module for hosting selected `OpenCode` endpoints through Effect.
pub const HOST: &str = include_str!("sdk/host.mjs");

/// A reviewed entry point and the calling convention it uses.
#[derive(Clone, Copy)]
pub enum Runtime<'a> {
    Promise(&'a Path),
    Effect(&'a Path),
}

/// Optional executable components of an embedded application.
/// Each path selects a trusted local module's default export.
#[derive(Clone, Copy, Default)]
pub struct Modules<'a> {
    /// Select and configure a plugin instance for each location and sharing key.
    pub instances: Option<&'a Path>,
    /// Effect workspace drivers indexed by provider name.
    pub workspace_providers: Option<&'a Path>,
}

/// A host module must export `OpenCode`. Use a local wrapper module to
/// select a package version. Use `Fetch` for a separate transport module.
#[derive(Clone, Copy)]
pub enum Mode<'a> {
    /// An SDK router inside the private runtime. Plugins export a default
    /// plugin definition. They are loaded in order.
    Embedded { plugins: &'a [&'a Path] },
    /// Supply a trusted JSON object to the embedded SDK constructor, for
    /// example a private database path. Pass plugins and an optional fetch
    /// module separately. Use [`Host::open_with`] for instance and driver modules.
    EmbeddedWithOptions {
        plugins: &'a [&'a Path],
        options: &'a Value,
        /// Replace SDK HTTP with the default export of a reviewed module.
        /// This does not constrain plugins, tools or direct runtime access.
        transport: Option<&'a Path>,
    },
    /// Handle embedded SDK fetches in Rust. Each host is one trust
    /// boundary, including detached turns and background requests.
    /// Use [`Host::take_host_request`] and [`Host::answer`].
    EmbeddedProxy {
        plugins: &'a [&'a Path],
        options: &'a Value,
    },
    /// Connect only to an application-authorized server. Headers are
    /// private and supplied over stdin.
    Client { url: &'a str, headers: &'a Headers },
    /// Keep HTTP in the embedding host. Use [`Host::take_request`] and
    /// [`Host::answer`] while polling the corresponding ticket.
    Proxy { url: &'a str, headers: &'a Headers },
    /// Use a reviewed local module whose default export implements fetch.
    /// It receives private headers, request bodies and abort signals.
    Fetch {
        url: &'a str,
        headers: &'a Headers,
        transport: &'a Path,
    },
}

/// A default export from a reviewed module. For a named export, provide a
/// local shim that re-exports just that definition as the default.
#[derive(Clone, Copy)]
pub enum Target<'a> {
    /// A dotted generated method such as `session.prompt`.
    Native(&'a str),
    /// An HTTP operation ID with a generated client method. The bridge
    /// translates the V2 file, permission and message list namespaces.
    Operation(&'a str),
    /// An optional list of event types. An empty list receives all events.
    Events(&'a [&'a str]),
    Rpc {
        definition: &'a Path,
        method: &'a str,
        location: Option<&'a Value>,
    },
    RpcEvents {
        definition: &'a Path,
        event: &'a str,
    },
}

#[derive(Clone, Copy)]
pub enum Input<'a> {
    Omitted,
    Json(&'a Value),
    /// Attach a byte array field to an otherwise JSON object.
    Bytes {
        object: &'a Value,
        field: &'a str,
        data: &'a [u8],
    },
}

/// An opaque handle valid for exactly one client. Cancel it before
/// discarding an unfinished operation to reclaim its concurrency slot.
pub struct Ticket {
    owner: Arc<()>,
    id: String,
    operation: Option<String>,
    binding: Option<(directory::Directory, directory::Reply)>,
}

impl Ticket {
    /// The requested HTTP operation ID before generated namespace
    /// translation. The ID is caller-supplied and conveys no authority.
    /// No binding, arguments, RPC path or event filters are included.
    /// Literal native names and plugin-specific events have no declared
    /// HTTP operation. Check the result separately from the request.
    #[must_use]
    pub fn operation(&self) -> Option<&str> {
        self.operation.as_deref()
    }
}

#[derive(PartialEq, Eq)]
pub enum Output {
    Undefined,
    Json(Value),
    Bytes(Vec<u8>),
}

#[derive(PartialEq, Eq)]
pub enum Poll {
    Pending,
    Item(Output),
    Complete(Output),
    /// A rejected method or stream. Private exceptions do not cross the pipe.
    Failed,
}

pub struct Host {
    owner: Arc<()>,
    directories: Arc<()>,
    child: Option<NativeProcess>,
    _directory: tempfile::TempDir,
    limits: Limits,
    sequence: u64,
    embedded: bool,
}

fn path(entry: &Path) -> Result<&str, Error> {
    entry
        .to_str()
        .filter(|_| entry.is_absolute())
        .ok_or(Error::Configuration)
}

fn settings(
    plugins: &[&Path],
    mut options: serde_json::Map<String, Value>,
    transport: Option<&Path>,
) -> Result<Value, Error> {
    if ["plugins", "fetch", "instances", "workspaceProviders"]
        .iter()
        .any(|name| options.contains_key(*name))
    {
        return Err(Error::Configuration);
    }
    if let Some(module) = transport {
        options.insert("fetch".into(), path(module)?.into());
    }
    let modules = plugins
        .iter()
        .map(|p| path(p))
        .collect::<Result<Vec<_>, _>>()?;
    options.insert("plugins".into(), json!(modules));
    Ok(Value::Object(options))
}

fn host_options(
    mode: Mode<'_>,
    modules: Modules<'_>,
    embedded: bool,
    effect: bool,
) -> Result<Value, Error> {
    let mut options = match mode {
        Mode::Embedded { plugins } => settings(plugins, serde_json::Map::new(), None)?,
        Mode::EmbeddedProxy { plugins, options } => {
            let object = options.as_object().ok_or(Error::Configuration)?;
            settings(plugins, object.clone(), None)?
        }
        Mode::EmbeddedWithOptions {
            plugins,
            options,
            transport,
        } => {
            let object = options.as_object().ok_or(Error::Configuration)?;
            settings(plugins, object.clone(), transport)?
        }
        Mode::Client { url, headers: base } | Mode::Proxy { url, headers: base } => {
            json!({"baseUrl":url,"headers":headers(base)?})
        }
        Mode::Fetch {
            url,
            headers: base,
            transport,
        } => json!({
            "baseUrl":url,"headers":headers(base)?,"fetch":path(transport)?
        }),
    };
    if let Some(instances) = modules.instances {
        if !embedded {
            return Err(Error::Configuration);
        }
        options["instances"] = path(instances)?.into();
    }
    if let Some(drivers) = modules.workspace_providers {
        if !embedded || !effect {
            return Err(Error::Configuration);
        }
        options["workspaceProviders"] = path(drivers)?.into();
    }
    Ok(options)
}

fn headers(items: &Headers) -> Result<&Headers, Error> {
    if items.iter().any(|(name, value)| {
        name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || value.contains(['\r', '\n', '\0'])
    }) {
        return Err(Error::Request);
    }
    Ok(items)
}

fn method(name: &str) -> Result<&str, Error> {
    if name.len() > 256
        || name.split('.').any(|key| {
            !key.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || matches!(
                    key,
                    "prototype"
                        | "constructor"
                        | "then"
                        | "valueOf"
                        | "toString"
                        | "toLocaleString"
                )
        })
    {
        return Err(Error::Request);
    }
    Ok(name)
}

impl Host {
    /// Start a trusted runtime with the supplied environment and working
    /// directory. Pass a nonzero limit for concurrent promises and streams.
    ///
    /// # Errors
    /// Refuses relative module paths, invalid options or failed startup.
    pub async fn open(
        command: Command,
        module: &Path,
        mode: Mode<'_>,
        capacity: u16,
        limits: Limits,
    ) -> Result<Self, Error> {
        Self::open_with(
            command,
            Runtime::Promise(module),
            mode,
            Modules::default(),
            capacity,
            limits,
        )
        .await
    }

    /// Start a scoped Effect host or client. The trusted module exports
    /// `OpenCode` from the Effect entry point and its matching `Effect`,
    /// `Scope`, `Exit` and `Stream`. Network clients also export
    /// `FetchHttpClient`. Use Effect plugin and RPC definitions with this host.
    ///
    /// # Errors
    /// As for [`Self::open`]. Fails if required runtime exports are missing.
    pub async fn open_effect(
        command: Command,
        module: &Path,
        mode: Mode<'_>,
        capacity: u16,
        limits: Limits,
    ) -> Result<Self, Error> {
        Self::open_with(
            command,
            Runtime::Effect(module),
            mode,
            Modules::default(),
            capacity,
            limits,
        )
        .await
    }

    /// Open a host with optional application-defined instances or workspace drivers.
    /// Use the same runtime installation for the SDK and every module.
    ///
    /// # Errors
    /// As for [`Self::open`]. Rejects these modules on network clients,
    /// workspace drivers on Promise hosts and invalid module definitions.
    pub async fn open_with(
        mut command: Command,
        runtime: Runtime<'_>,
        mode: Mode<'_>,
        modules: Modules<'_>,
        capacity: u16,
        limits: Limits,
    ) -> Result<Self, Error> {
        if capacity == 0 {
            return Err(Error::Configuration);
        }
        let embedded = matches!(
            mode,
            Mode::Embedded { .. } | Mode::EmbeddedWithOptions { .. } | Mode::EmbeddedProxy { .. }
        );
        let (module, effect) = match runtime {
            Runtime::Promise(entry) => (entry, false),
            Runtime::Effect(entry) => (entry, true),
        };
        let options = host_options(mode, modules, embedded, effect)?;
        let mut payload = json!({"module":path(module)?,"options":options,"embedded":embedded,"capacity":capacity,"effect":effect});
        let directory = tempfile::tempdir().map_err(|_| Error::Process)?;
        let runner = directory.path().join("sdk.mjs");
        std::fs::write(&runner, include_bytes!("sdk/bridge.mjs")).map_err(|_| Error::Process)?;
        if embedded {
            std::fs::write(
                directory.path().join("tools.mjs"),
                include_bytes!("sdk/tools.mjs"),
            )
            .map_err(|_| Error::Process)?;
        }
        if matches!(mode, Mode::Proxy { .. } | Mode::EmbeddedProxy { .. }) {
            let max_bytes = limits
                .record_bytes
                .saturating_sub(128)
                .min(u64::from(u32::MAX));
            if max_bytes == 0 {
                return Err(Error::Limit);
            }
            payload["proxyBytes"] = json!(max_bytes);
            std::fs::write(
                directory.path().join("http.mjs"),
                include_bytes!("sdk/http.mjs"),
            )
            .map_err(|_| Error::Process)?;
        }
        if effect {
            std::fs::write(
                directory.path().join("effect.mjs"),
                include_bytes!("sdk/effect.mjs"),
            )
            .map_err(|_| Error::Process)?;
        }
        command.arg(runner);
        let mut host = Self {
            owner: Arc::new(()),
            directories: Arc::new(()),
            child: Some(NativeProcess::spawn(command.into())?),
            _directory: directory,
            limits,
            sequence: 0,
            embedded,
        };
        host.exchange("open", payload).await?;
        Ok(host)
    }

    /// Resolve operation IDs to generated methods without invoking them. Use the
    /// operation IDs from an API document or a product-selected subset.
    /// This inspects the client module only. Confirm server support and
    /// permissions separately. RPC and event calls have dedicated targets.
    ///
    /// # Errors
    /// Rejects malformed or duplicate names and inconsistent responses.
    pub async fn inspect(
        &mut self,
        names: &[&str],
    ) -> Result<BTreeMap<String, Option<String>>, Error> {
        let mut available = BTreeMap::new();
        for name in names {
            if !name.contains('.') || available.insert(method(name)?.to_owned(), None).is_some() {
                return Err(Error::Request);
            }
        }
        let reply = self.exchange("inspect", json!(names)).await?;
        let values = reply
            .as_array()
            .filter(|v| v.len() == names.len())
            .ok_or(Error::Response)?;
        for (name, value) in names.iter().zip(values) {
            if !value.is_null() {
                let resolved = method(value.as_str().ok_or(Error::Response)?)?;
                *available.get_mut(*name).ok_or(Error::Response)? = Some(resolved.to_owned());
            }
        }
        Ok(available)
    }

    /// Register an additional trusted module on an embedded host. Check
    /// `plugin.list` at the selected location for activation before use.
    ///
    /// # Errors
    /// Rejects a network client, invalid module or failed registration.
    pub async fn plugin(&mut self, entry: &Path) -> Result<(), Error> {
        self.register(entry, false).await
    }

    /// Register a trusted Promise plugin on either embedded runtime.
    /// On Effect, the selected SDK module must export `fromPromise` from
    /// `@opencode/core/plugin/promise`. The host owns the plugin's scope.
    /// Check `plugin.list` at the selected location before use.
    ///
    /// # Errors
    /// Rejects a network client, missing adapter, invalid module or failed registration.
    pub async fn promise_plugin(&mut self, entry: &Path) -> Result<(), Error> {
        self.register(entry, true).await
    }

    async fn register(&mut self, entry: &Path, promise: bool) -> Result<(), Error> {
        if !self.embedded {
            return Err(Error::Configuration);
        }
        self.exchange("plugin", json!({"module":path(entry)?, "promise":promise}))
            .await?;
        Ok(())
    }

    /// Start one approved SDK call. Arguments are the SDK's own input
    /// (including path parameters), not a wrapped HTTP body. For events
    /// pass omitted input and no request headers.
    ///
    /// # Errors
    /// Rejects malformed selectors, excessive concurrency or a failed
    /// exchange. Never automatically replay a failed invocation.
    pub async fn start(
        &mut self,
        target: Target<'_>,
        input: Input<'_>,
        extra: &Headers,
    ) -> Result<Ticket, Error> {
        let mut request = match target {
            Target::Native(name) | Target::Operation(name)
                if name.contains('.')
                    && !name.starts_with("rpc.")
                    && !matches!(name, "event.subscribe" | "events.subscribe") =>
            {
                json!({"method":method(name)?,"operation":matches!(target,Target::Operation(_))})
            }
            Target::Native(_) | Target::Operation(_) => return Err(Error::Request),
            Target::Events(types) => json!({"types":types}),
            Target::Rpc {
                definition,
                method: name,
                location,
            } => json!({"definition":path(definition)?,"method":method(name)?,"location":location}),
            Target::RpcEvents { definition, event } => {
                json!({"definition":path(definition)?,"event":event})
            }
        };
        if request.get("method").is_none()
            && (!extra.is_empty() || !matches!(input, Input::Omitted))
        {
            return Err(Error::Request);
        }
        if !extra.is_empty() {
            request["headers"] = json!(headers(extra)?);
        }
        match input {
            Input::Omitted => {}
            Input::Json(value) => request["input"] = value.clone(),
            Input::Bytes {
                object,
                field,
                data,
            } => {
                if !object.is_object()
                    || object.get(field).is_some()
                    || field.contains('.')
                    || data.len() as u64 > self.limits.record_bytes
                {
                    return Err(Error::Request);
                }
                request["input"] = object.clone();
                request["upload"] = json!({"field":method(field)?,"data":STANDARD.encode(data)});
            }
        }
        self.exchange("start", request).await?;
        Ok(Ticket {
            owner: Arc::clone(&self.owner),
            id: self.sequence.to_string(),
            operation: match target {
                Target::Operation(name) => Some(name.to_owned()),
                Target::Events(_) => Some("event.subscribe".into()),
                Target::Rpc { .. } => Some("rpc.call".into()),
                Target::Native(_) | Target::RpcEvents { .. } => None,
            },
            binding: None,
        })
    }

    fn verify(&self, ticket: &Ticket) -> Result<(), Error> {
        if Arc::ptr_eq(&self.owner, &ticket.owner) {
            Ok(())
        } else {
            Err(Error::Request)
        }
    }

    /// Pull at most one record. A pending result keeps the original read
    /// alive. Use a wait shorter than the exchange deadline. Only the first
    /// poll starts consumption of a lazy event source.
    ///
    /// # Errors
    /// Rejects foreign or finished handles and invalid responses.
    pub async fn poll(&mut self, ticket: &Ticket, wait_ms: u32) -> Result<Poll, Error> {
        self.read_poll(ticket, wait_ms, None)
            .await
            .map(|(state, _)| state)
    }

    /// Poll with an application-owned failure mapper. Its default export
    /// receives the rejected value inside the runtime. Return only approved
    /// JSON fields, or undefined to withhold all details. No automatic
    /// serialization of exceptions, messages or stacks takes place.
    /// Pass the mapper again after a pending read. Keep results private.
    ///
    /// # Errors
    /// As for [`Self::poll`]. Rejects relative paths, failed mapping and
    /// malformed replies. A failed ticket is consumed even on mapping failure.
    pub async fn poll_with_failure(
        &mut self,
        ticket: &Ticket,
        wait_ms: u32,
        mapper: &Path,
    ) -> Result<(Poll, Option<Value>), Error> {
        self.read_poll(ticket, wait_ms, Some(path(mapper)?)).await
    }

    async fn read_poll(
        &mut self,
        ticket: &Ticket,
        wait_ms: u32,
        mapper: Option<&str>,
    ) -> Result<(Poll, Option<Value>), Error> {
        self.verify(ticket)?;
        ticket.check_binding()?;
        if i32::try_from(wait_ms).is_err() {
            return Err(Error::Request);
        }
        let mut result = self
            .exchange(
                "poll",
                json!({"ticket":ticket.id,"wait":wait_ms,"mapper":mapper}),
            )
            .await?;
        ticket.check_binding()?;
        if result.get("detail").is_some() && (mapper.is_none() || result["state"] != "failed") {
            return Err(Error::Response);
        }
        let output = match result["format"].as_str() {
            Some("binary") => Output::Bytes(
                STANDARD
                    .decode(result["value"].as_str().ok_or(Error::Response)?)
                    .map_err(|_| Error::Response)?,
            ),
            Some("json") if result.get("value").is_some() => Output::Json(result["value"].take()),
            None => Output::Undefined,
            _ => return Err(Error::Response),
        };
        match result["state"].as_str() {
            Some("pending") => Ok((Poll::Pending, None)),
            Some("item") if ticket.binding.is_none() => Ok((Poll::Item(output), None)),
            Some("complete") => {
                let checked = match &ticket.binding {
                    Some((directory, reply)) => directory.unpack(*reply, output)?,
                    None => output,
                };
                Ok((Poll::Complete(checked), None))
            }
            Some("failed") => Ok((Poll::Failed, result.get_mut("detail").map(Value::take))),
            _ => Err(Error::Response),
        }
    }

    /// Abort one outstanding operation and return its iterator. Remote
    /// effects may already have happened. Reconcile before deciding to retry.
    ///
    /// # Errors
    /// Rejects foreign or finished handles and unconfirmed cancellation.
    pub async fn cancel(&mut self, ticket: &Ticket) -> Result<(), Error> {
        self.verify(ticket)?;
        self.exchange("cancel", json!({"ticket":ticket.id})).await?;
        Ok(())
    }

    /// Abort outstanding work, release iterators and close an embedded host.
    /// Dropping without closing cancels the process immediately.
    ///
    /// # Errors
    /// A failed exchange indicates that cleanup could not be confirmed.
    pub async fn close(mut self) -> Result<(), Error> {
        self.exchange("close", Value::Null).await?;
        Ok(())
    }

    async fn exchange(&mut self, action: &str, payload: Value) -> Result<Value, Error> {
        self.sequence = self.sequence.checked_add(1).ok_or(Error::Limit)?;
        let id = self.sequence.to_string();
        let mut frame = json!({"id":id,"action":action});
        frame["payload"] = payload;
        let mut bytes = serde_json::to_vec(&frame).map_err(|_| Error::Request)?;
        bytes.push(b'\n');
        if bytes.len() as u64 > self.limits.record_bytes {
            return Err(Error::Limit);
        }
        let mut exchange = self.child.take().ok_or(Error::Process)?.exchange(
            bytes,
            InputMode::Interactive,
            self.limits,
        )?;
        let mut reply = exchange.next_record().await?;
        if reply["id"] != id || !reply["ok"].is_boolean() {
            return Err(Error::Response);
        }
        self.child = exchange.finish().await?;
        if reply["ok"] != true {
            return Err(Error::Response);
        }
        Ok(reply["result"].take())
    }
}
