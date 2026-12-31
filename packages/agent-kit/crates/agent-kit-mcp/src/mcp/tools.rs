//! Scope model-visible names to selected tools on specific live connections.
use super::{Catalog, Client, Contract, Result, Transport, Value, invalid};
#[cfg(feature = "sessions")]
use crate::sessions::inference::{Request, Step, Tool};
use canonic_mcp_kit::Metadata;
use std::{collections::BTreeMap, sync::Arc};

struct Binding {
    identity: Arc<()>,
    metadata: Metadata,
    server: String,
    name: String,
    contract: Contract,
}

/// A validated, reviewed request for one specific binding. Consumed on
/// submission, including when the server can no longer receive it.
pub struct Invocation {
    identity: Arc<()>,
    alias: String,
    params: Value,
}

pub struct Tools<'a, T> {
    servers: BTreeMap<String, &'a mut Client<T>>,
    bindings: BTreeMap<String, Binding>,
}

/// The review sees both the public alias and the actual server and tool.
#[derive(Clone, Copy)]
pub struct Selection<'a> {
    pub alias: &'a str,
    pub server: &'a str,
    pub name: &'a str,
    pub definition: &'a Value,
    pub arguments: &'a Value,
}

impl<T> Default for Tools<'_, T> {
    fn default() -> Self {
        Self {
            servers: BTreeMap::new(),
            bindings: BTreeMap::new(),
        }
    }
}

impl<'a, T: Transport> Tools<'a, T> {
    /// Inspect one bound connection without changing the catalog's bindings.
    #[must_use]
    pub fn client(&self, name: &str) -> Option<&Client<T>> {
        self.servers.get(name).map(|client| &**client)
    }

    /// Access a bound connection for a reviewed resource or prompt request.
    pub fn client_mut(&mut self, name: &str) -> Option<&mut Client<T>> {
        self.servers.get_mut(name).map(|client| &mut **client)
    }

    /// Expose only the selected (model alias, native name) pairs. Hold the
    /// same binding for discovery, review and execution.
    ///
    /// # Errors
    /// Refuses collisions, unavailable tools or unusable input/output contracts.
    pub fn bind(
        &mut self,
        server: &str,
        client: &'a mut Client<T>,
        names: &[(&str, &str)],
    ) -> Result<()> {
        if names.is_empty() {
            return Err(invalid());
        }
        self.bind_with_metadata(server, client, names, &Metadata::default())
    }

    /// Bind a connection with explicit, host-selected tool request metadata.
    /// Leave the selection empty for a resource or prompt-only connection.
    ///
    /// # Errors
    /// Refuses duplicate names, protocol-owned metadata and invalid contracts.
    pub fn bind_with_metadata(
        &mut self,
        server: &str,
        client: &'a mut Client<T>,
        names: &[(&str, &str)],
        metadata: &Metadata,
    ) -> Result<()> {
        super::check_extensions(metadata)?;
        if server.trim().is_empty() || self.servers.contains_key(server) {
            return Err(invalid());
        }
        let mut additions = BTreeMap::new();
        for &(alias, name) in names {
            if alias.trim().is_empty()
                || self.bindings.contains_key(alias)
                || additions.contains_key(alias)
            {
                return Err(invalid());
            }
            let contract = Contract::prepare(client.lookup(Catalog::Tools, name)?)?;
            additions.insert(
                alias.to_owned(),
                Binding {
                    identity: Arc::new(()),
                    metadata: metadata.clone(),
                    server: server.into(),
                    name: name.into(),
                    contract,
                },
            );
        }
        self.servers.insert(server.into(), client);
        self.bindings.append(&mut additions);
        Ok(())
    }

    /// Drop the affected bindings when a tool catalog changes. Re-discover
    /// and review the replacement tools before a new generation.
    pub fn notify(&mut self, server: &str, method: &str) {
        if let Some(client) = self.servers.get_mut(server) {
            client.notify(method);
            if method == "notifications/tools/list_changed" {
                self.bindings.retain(|_, binding| binding.server != server);
            }
        }
    }

    fn definition(&self, binding: &Binding) -> Result<&Value> {
        self.servers
            .get(&binding.server)
            .ok_or_else(invalid)?
            .lookup(Catalog::Tools, &binding.name)
    }

    #[must_use]
    pub fn contains(&self, alias: &str) -> bool {
        self.bindings
            .get(alias)
            .is_some_and(|binding| self.definition(binding).is_ok())
    }

    /// Validate a single direct or nested call before requesting approval.
    /// Keep the returned request private. Discard it on a policy change.
    ///
    /// # Errors
    /// Refuses unknown aliases, invalid arguments and rejected requests.
    pub fn prepare(
        &self,
        alias: &str,
        arguments: &Value,
        review: impl FnOnce(Selection<'_>) -> Result<()>,
    ) -> Result<Invocation> {
        let binding = self.bindings.get(alias).ok_or_else(invalid)?;
        let mut params = binding
            .contract
            .prepare_call(&binding.name, arguments.clone())?;
        if !binding.metadata.as_map().is_empty() {
            params["_meta"] = Value::Object(binding.metadata.as_map().clone());
            super::bounded(&params)?;
        }
        review(Selection {
            alias,
            server: &binding.server,
            name: &binding.name,
            definition: self.definition(binding)?,
            arguments,
        })?;
        Ok(Invocation {
            identity: binding.identity.clone(),
            alias: alias.into(),
            params,
        })
    }

    /// Submit an approved request once and retain the complete MCP result.
    /// An uncertain exchange retires the affected server's tool list.
    ///
    /// # Errors
    /// Refuses revoked or foreign approvals, transport errors and malformed replies.
    pub fn invoke(&mut self, request: Invocation) -> Result<Value> {
        let binding = self
            .bindings
            .get(&request.alias)
            .filter(|binding| Arc::ptr_eq(&request.identity, &binding.identity))
            .ok_or_else(invalid)?;
        let client = self.servers.get_mut(&binding.server).ok_or_else(invalid)?;
        client.lookup(Catalog::Tools, &binding.name)?;
        let result = client.invoke(request.params, &binding.contract);
        if result.is_err() || client.catalog(Catalog::Tools).is_none() {
            let server = binding.server.clone();
            self.notify(&server, "notifications/tools/list_changed");
        }
        result
    }

    /// Use with any inference format. Descriptions are untrusted model input.
    ///
    /// # Errors
    /// Refuses a missing server, stale catalog or invalid description.
    #[cfg(feature = "sessions")]
    pub fn declarations(&self) -> Result<Vec<Tool<'_>>> {
        self.bindings
            .iter()
            .map(|(alias, binding)| {
                let entry = self.definition(binding)?;
                let description = match entry.get("description") {
                    Some(text) => text.as_str().ok_or_else(invalid)?,
                    None => "",
                };
                Ok(Tool {
                    name: alias,
                    description,
                    schema: &entry["inputSchema"],
                })
            })
            .collect()
    }

    /// Validate and review every function before any invocation. The host
    /// selects the result content to send to the model. Tool errors are
    /// available to the renderer. A transport error is never retried.
    ///
    /// # Errors
    /// Fails on an unknown or invalid call, denial, failed execution or
    /// rendering error. Earlier completed actions cannot be rolled back.
    #[cfg(feature = "sessions")]
    pub fn dispatch(
        &mut self,
        step: Step,
        mut review: impl FnMut(Selection<'_>) -> Result<()>,
        mut render: impl FnMut(&str, Value) -> Result<String>,
    ) -> Result<Request> {
        if step.calls().is_empty() {
            return Err(invalid());
        }
        let mut batch = Vec::with_capacity(step.calls().len());
        for call in step.calls() {
            if !step.host_tool(&call.name) {
                return Err(invalid());
            }
            batch.push(self.prepare(&call.name, &call.arguments, &mut review)?);
        }
        let mut answers = Vec::new();
        for (index, (call, request)) in step.calls().iter().zip(batch).enumerate() {
            let reply = self.invoke(request)?;
            answers.push((index, render(&call.name, reply)?));
        }
        step.respond(answers).map_err(|_| invalid())
    }
}
