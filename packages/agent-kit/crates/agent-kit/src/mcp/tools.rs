//! Scope model-visible names to selected tools on specific live connections.
use super::{Catalog, Client, Contract, Result, Transport, Value, invalid};
use crate::sessions::inference::{Request, Step, Tool};
use std::collections::BTreeMap;

struct Binding {
    server: String,
    name: String,
    contract: Contract,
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
        if server.trim().is_empty() || self.servers.contains_key(server) || names.is_empty() {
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

    /// Use with any inference format. Descriptions are untrusted model input.
    ///
    /// # Errors
    /// Refuses a missing server, stale catalog or invalid description.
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
            let binding = self.bindings.get(&call.name).ok_or_else(invalid)?;
            batch.push(
                binding
                    .contract
                    .prepare_call(&binding.name, call.arguments.clone())?,
            );
            review(Selection {
                alias: &call.name,
                server: &binding.server,
                name: &binding.name,
                definition: self.definition(binding)?,
                arguments: &call.arguments,
            })?;
        }
        let mut answers = Vec::new();
        for (index, (call, params)) in step.calls().iter().zip(batch).enumerate() {
            let binding = self.bindings.get(&call.name).ok_or_else(invalid)?;
            let client = self.servers.get_mut(&binding.server).ok_or_else(invalid)?;
            let reply = client.invoke(params, &binding.contract)?;
            answers.push((index, render(&call.name, reply)?));
        }
        step.respond(answers).map_err(|_| invalid())
    }
}
