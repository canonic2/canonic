use super::{Error, Value, json};
use std::{collections::BTreeMap, future::Future, num::NonZeroU32, path::Path, pin::Pin};

type Service<A, R> =
    Box<dyn FnMut(A) -> Pin<Box<dyn Future<Output = Result<R, Error>> + Send>> + Send>;
type Peer = Service<(String, Option<Value>), Value>;

/// Explicit capabilities for one plugin process. Each method is scoped by
/// the closure that implements it. No environment or account is inferred.
#[derive(Default)]
pub struct Host {
    methods: BTreeMap<String, Service<Vec<Value>, Option<Value>>>,
    peers: BTreeMap<(String, String), Peer>,
    storage_id: Option<String>,
    effect: Option<String>,
    capacity: Option<NonZeroU32>,
    /// Source metadata and the active account identities. Omit secrets.
    pub inventory: Value,
    /// Optional host application metadata, such as its version.
    pub app: Value,
}

impl Host {
    /// Begin with a private source inventory and no callable services.
    #[must_use]
    pub fn new(inventory: Value, app: Value) -> Self {
        Self {
            inventory,
            app,
            ..Self::default()
        }
    }

    /// Select an Effect 4 runtime module instead of Promise setup.
    /// Verify that the plugin and its dependencies use this same runtime.
    /// An imported module can execute arbitrary code.
    ///
    /// # Errors
    /// Rejects relative paths, non-Unicode paths and duplicate selection.
    pub fn effect(&mut self, runtime: &Path) -> Result<(), Error> {
        if self.effect.is_some() || !runtime.is_absolute() {
            return Err(Error::Configuration);
        }
        self.effect = Some(runtime.to_str().ok_or(Error::Configuration)?.to_owned());
        Ok(())
    }

    /// Enable public event streams. Each subscription can retain at most
    /// this many records. Also bound the plugin process's memory externally.
    pub fn events(&mut self, capacity: NonZeroU32) {
        self.capacity = Some(capacity);
    }

    /// Register get, set, remove and scan for one plugin ID. The caller
    /// chooses the backing namespace and supplies the write callback.
    ///
    /// # Errors
    /// Refuses existing storage methods and duplicate registrations.
    pub fn storage(&mut self, store: &super::storage::Store) -> Result<(), Error> {
        if self.methods.keys().any(|s| s.starts_with("storage.")) {
            return Err(Error::Configuration);
        }
        for method in [
            "storage.get",
            "storage.set",
            "storage.remove",
            "storage.scan",
        ] {
            let table = store.clone();
            self.provide(method, move |args| {
                let table = table.clone();
                async move { table.invoke(method, args).await }
            })?;
        }
        self.storage_id = Some(store.id.to_string());
        Ok(())
    }

    pub(super) fn accepts(&self, id: &str) -> bool {
        self.storage_id.as_deref().is_none_or(|owner| owner == id)
    }

    /// Register one exact method, for example `session.prompt` or
    /// `integration.connection.active`. Treat every argument as untrusted.
    /// Enforce your own authorization, resource and time limits in the
    /// callback. Returning an error discloses only that the call failed.
    ///
    /// # Errors
    /// Refuses malformed names and duplicate registrations.
    pub fn provide<F, Fut>(&mut self, method: &str, mut call: F) -> Result<(), Error>
    where
        F: FnMut(Vec<Value>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Option<Value>, Error>> + Send + 'static,
    {
        let valid = |s: &str| {
            s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                && !matches!(s, "prototype" | "constructor" | "then")
        };
        if !method.contains('.')
            || method.len() > 256
            || !method.split('.').all(valid)
            || self.methods.contains_key(method)
            || (self.storage_id.is_some() && method.starts_with("storage."))
        {
            return Err(Error::Configuration);
        }
        self.methods.insert(
            method.to_owned(),
            Box::new(move |args| Box::pin(call(args))),
        );
        Ok(())
    }

    /// Route an exact RPC method to another process or a reviewed transport.
    /// The callback receives this plugin's fixed directory and the untrusted
    /// input. Check the destination, authorize the argument and bound the
    /// call. Return only approved outputs and declared errors. Avoid routing
    /// cycles because a plugin can process only one request at a time.
    ///
    /// # Errors
    /// Rejects empty names and duplicate routes.
    #[cfg(feature = "opencode")]
    pub fn rpc_method<F, Fut>(&mut self, id: &str, method: &str, mut call: F) -> Result<(), Error>
    where
        F: FnMut(String, Value) -> Fut + Send + 'static,
        Fut: Future<Output = Result<crate::opencode::api::Response, Error>> + Send + 'static,
    {
        self.rpc_method_optional(id, method, move |directory, input| {
            let pending = input.map(|value| call(directory, value));
            async move { pending.ok_or(Error::Request)?.await }
        })
    }

    /// Register a route whose contract can accept a missing argument.
    /// Apply the same authorization and bounds as [`Self::rpc_method`].
    /// The host receives `None` only when the caller omitted the input.
    ///
    /// # Errors
    /// Rejects empty names and duplicate routes.
    #[cfg(feature = "opencode")]
    pub fn rpc_method_optional<F, Fut>(
        &mut self,
        id: &str,
        method: &str,
        mut call: F,
    ) -> Result<(), Error>
    where
        F: FnMut(String, Option<Value>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<crate::opencode::api::Response, Error>> + Send + 'static,
    {
        use crate::opencode::api::rpc::Reply;
        let key = (id.to_owned(), method.to_owned());
        if id.trim().is_empty() || method.trim().is_empty() || self.peers.contains_key(&key) {
            return Err(Error::Configuration);
        }
        self.peers.insert(key, Box::new(move |(directory, input)| {
            let response = call(directory, input);
            Box::pin(async move {
                let reply = Reply::decode(response.await?).map_err(|_| Error::Response)?;
                match reply {
                    Reply::Void => Ok(json!({"void":true})),
                    Reply::Output(value) => Ok(json!({"output":value})),
                    Reply::Declared { kind, message, data } => Ok(json!({
                        "_tag":"RpcError", "type":kind, "message":message, "data":data
                    })),
                    Reply::Framework(response) => {
                        let body = response.body.ok_or(Error::Response)?;
                        Ok(json!({"_tag":body["_tag"], "type":body["type"], "message":"RPC failed"}))
                    }
                    Reply::Rejected(_) => Err(Error::Response)
                }
            })
        }));
        Ok(())
    }

    pub(super) async fn peer(&mut self, request: &mut Value, directory: Option<&str>) -> Value {
        let Some((id, method)) = request["peer"].as_str().zip(request["method"].as_str()) else {
            return json!({"denied":true});
        };
        let key = (id.to_owned(), method.to_owned());
        let Some((handle, directory)) = self
            .peers
            .get_mut(&key)
            .zip(directory.filter(|s| !s.is_empty()))
        else {
            return json!({"denied":true});
        };
        let input = request.get_mut("input").map(Value::take);
        handle((directory.to_owned(), input))
            .await
            .unwrap_or_else(|_| json!({"denied":true}))
    }

    pub(super) fn setup(&self) -> Value {
        json!({"services":self.methods.keys().collect::<Vec<_>>(),
            "peers": self.peers.keys().collect::<Vec<_>>(),
            "inventory": self.inventory, "app": self.app,
            "effect":self.effect,"capacity":self.capacity})
    }

    pub(super) async fn respond(&mut self, request: &mut Value) -> Result<Value, Error> {
        let name = request["service"].as_str().ok_or(Error::Response)?;
        let Some(handle) = self.methods.get_mut(name) else {
            return Ok(json!({"denied":true}));
        };
        let Value::Array(args) = request["args"].take() else {
            return Err(Error::Response);
        };
        Ok(match handle(args).await {
            Ok(Some(result)) => json!({"value":result}),
            Ok(None) => json!({}),
            Err(_) => json!({"denied":true}),
        })
    }
}

/// Reference to an invocation selected by a host from the last command list.
pub struct Invocation<'a> {
    pub name: &'a str,
    pub session: &'a str,
    pub prompt: &'a Value,
    pub delivery: Delivery,
}

#[derive(Clone, Copy)]
pub enum Delivery {
    Steer,
    Queue,
}

impl super::Plugin {
    /// Replay transforms against a fresh host-selected source when supplied.
    /// Otherwise inspect the current catalog after any registered reloads.
    /// Treat all effects as proposals requiring a separate policy check.
    ///
    /// # Errors
    /// Invalid definitions, duplicates and failed exchanges refuse the snapshot.
    pub async fn catalogs(&mut self, source: Option<&Value>) -> Result<Value, Error> {
        if source.is_some_and(|v| !v.is_object()) {
            return Err(Error::Request);
        }
        self.invoke("catalogs", json!({"source":source})).await
    }

    /// Admit one exact command invocation. Its handler can only request
    /// application operations through the methods explicitly supplied by the
    /// host. The plugin itself runs with the child process's OS permissions.
    ///
    /// # Errors
    /// Refuses malformed, unknown or denied commands and exchange failures.
    pub async fn command(
        &mut self,
        call: &Invocation<'_>,
        approve: impl FnOnce(&Value, &Value) -> bool,
    ) -> Result<(), Error> {
        if call.session.is_empty() || !call.prompt.is_object() {
            return Err(Error::Request);
        }
        let commands = self.invoke("commands", json!({})).await?;
        let item = commands["entries"]
            .as_array()
            .and_then(|a| a.iter().find(|e| e["name"] == call.name))
            .ok_or(Error::Request)?;
        let delivery = match call.delivery {
            Delivery::Steer => "steer",
            Delivery::Queue => "queue",
        };
        let mut payload = json!({"name": call.name, "input":{"sessionID":call.session, "prompt":call.prompt,"delivery":delivery}});
        if !approve(item, &payload["input"]) {
            return Err(Error::Request);
        }
        payload["revision"] = commands["revision"].clone();
        self.invoke("command", payload).await.map(|_| ())
    }
}
