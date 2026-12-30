//! Bind reviewed MCP tools to their permission actions and connections.
//! Build one catalog per generation. On reconnect or principal change,
//! discard outstanding model requests and rebuild with fresh discovery.
use super::Error;
use crate::{
    mcp::{self, Client, Selection, Tools, Transport},
    opencode::{
        api::mcp::{Server, Status},
        approval::{Check, mcp_action},
        definitions::Resource,
    },
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

mod library;
mod listing;
mod projection;
pub use library::{Command, Instructions, Prompt, Resources};
pub use listing::{AppView, Listing, Offer, app_view, idempotent_hint};
pub use projection::project_tool;

/// Untrusted server metadata. The application decides which tools to offer.
pub struct Candidate<'a> {
    pub server: &'a Server,
    pub name: &'a str,
    pub action: &'a str,
    pub definition: &'a Value,
}

#[derive(Eq, PartialEq)]
pub enum Exposure {
    Direct,
    /// A JavaScript path chosen by the application.
    Nested(String),
}

#[derive(Clone, Copy)]
pub enum Origin {
    /// Whether Code Mode was offered for this model request.
    Direct {
        execute: bool,
    },
    Nested,
}

#[derive(Eq, PartialEq)]
pub struct Tool {
    pub server: String,
    pub name: String,
    pub action: String,
    pub description: String,
    pub input_schema: Value,
    pub exposure: Exposure,
}

impl Tool {
    #[must_use]
    pub fn available(&self, origin: Origin) -> bool {
        match origin {
            Origin::Direct { execute } => !execute || matches!(self.exposure, Exposure::Direct),
            Origin::Nested => matches!(self.exposure, Exposure::Nested(_)),
        }
    }

    /// Use the same direct name for both forms of dispatch.
    #[cfg(feature = "opencode-execute")]
    #[must_use]
    pub fn definition(&self) -> super::execute::Tool {
        super::execute::Tool {
            direct: self.action.clone(),
            path: match &self.exposure {
                Exposure::Nested(path) => Some(path.clone()),
                Exposure::Direct => None,
            },
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
        }
    }
}

pub struct Catalog<'a, T> {
    tools: Tools<'a, T>,
    entries: BTreeMap<String, Arc<Offer>>,
    commands: BTreeMap<String, Command>,
    reserved: BTreeSet<String>,
}

fn review(
    choice: Selection<'_>,
    approve: impl FnOnce(Check<'_>, Selection<'_>) -> bool,
) -> crate::relay::Result<()> {
    let check = Check {
        action: choice.alias,
        resource: Resource::Literal("*"),
        remember: None,
    };
    if approve(check, choice) {
        Ok(())
    } else {
        Err(crate::relay::error("denied", "Tool request denied"))
    }
}

impl<'a, T: Transport> Catalog<'a, T> {
    /// Reserve all built-in, application, plugin and client-owned names.
    #[must_use]
    pub fn new<'s>(reserved: impl IntoIterator<Item = &'s str>) -> Self {
        Self {
            tools: Tools::default(),
            entries: BTreeMap::new(),
            commands: BTreeMap::new(),
            reserved: reserved.into_iter().map(str::to_owned).collect(),
        }
    }

    /// Bind a connected, freshly listed server. Select tools independently
    /// of their eventual call permissions. Return None to hide a definition.
    /// Pass the server's effective `codemode` setting explicitly.
    ///
    /// # Errors
    /// Rejects unready or unlisted servers, invalid selections, malformed
    /// definitions and name collisions. Adds no part of a failing selection.
    pub fn bind(
        &mut self,
        server: &Server,
        client: &'a mut Client<T>,
        codemode: bool,
        select: impl FnMut(Candidate<'_>) -> Option<Exposure>,
    ) -> Result<(), Error> {
        self.bind_session(server, client, codemode, None, select)
    }

    /// Optionally send a session identifier as private request metadata
    /// on this connection's selected tools. Never use it for authentication.
    ///
    /// # Errors
    /// As for `bind`, also rejecting blank or excessive metadata.
    pub fn bind_session(
        &mut self,
        server: &Server,
        client: &'a mut Client<T>,
        codemode: bool,
        session: Option<&str>,
        mut select: impl FnMut(Candidate<'_>) -> Option<Exposure>,
    ) -> Result<(), Error> {
        self.attach(server, client, codemode, session, None, |candidate, _| {
            select(candidate)
        })
    }

    /// Select the `OpenCode` 2.7 listing format. Pass the negotiated
    /// resource capability and review both the original candidate and
    /// its projected definition. Skip unpresentable tools. Calls remain
    /// bound to the original contracts and connection.
    ///
    /// # Errors
    /// As for [`Self::bind_session`]. Selecting an invalid native contract
    /// fails the whole binding even if its presentation looks valid.
    pub fn bind_opencode(
        &mut self,
        server: &Server,
        client: &'a mut Client<T>,
        codemode: bool,
        session: Option<&str>,
        resources: bool,
        select: impl FnMut(Candidate<'_>, &Value) -> Option<Exposure>,
    ) -> Result<(), Error> {
        self.attach(server, client, codemode, session, Some(resources), select)
    }

    fn attach(
        &mut self,
        server: &Server,
        client: &'a mut Client<T>,
        codemode: bool,
        session: Option<&str>,
        projection: Option<bool>,
        mut select: impl FnMut(Candidate<'_>, &Value) -> Option<Exposure>,
    ) -> Result<(), Error> {
        if server.status != Status::Connected || server.name.trim().is_empty() {
            return Err(Error::Target);
        }
        let mut entries = BTreeMap::new();
        for (name, definition) in client.catalog(mcp::Catalog::Tools).ok_or(Error::Target)? {
            let action = mcp_action(&server.name, name);
            let projected;
            let presented = if let Some(resources) = projection {
                let Some(tool) = project_tool(definition, resources) else {
                    continue;
                };
                projected = tool;
                &projected
            } else {
                definition
            };
            let Some(exposure) = select(
                Candidate {
                    server,
                    name,
                    action: &action,
                    definition,
                },
                presented,
            ) else {
                continue;
            };
            if self.reserved.contains(&action)
                || self.entries.contains_key(&action)
                || entries.contains_key(&action)
            {
                return Err(Error::Conflict);
            }
            if let Exposure::Nested(path) = &exposure
                && (!codemode || path.trim().is_empty())
            {
                return Err(Error::Input);
            }
            let description = presented
                .get("description")
                .map_or(Ok(""), |v| v.as_str().ok_or(Error::Input))?;
            entries.insert(
                action.clone(),
                Arc::new(Offer {
                    codemode,
                    definition: presented.clone(),
                    tool: Tool {
                        server: server.name.clone(),
                        name: name.clone(),
                        action,
                        description: description.to_owned(),
                        input_schema: presented["inputSchema"].clone(),
                        exposure,
                    },
                }),
            );
        }
        let metadata = match session {
            Some(id) if id.trim().is_empty() => return Err(Error::Input),
            Some(id) => {
                canonic_mcp_kit::Metadata::new(serde_json::json!({"ai.opencode/sessionID":id}))
                    .map_err(|_| Error::Input)?
            }
            None => canonic_mcp_kit::Metadata::default(),
        };
        let pairs = entries
            .values()
            .map(|item| (item.tool.action.as_str(), item.tool.name.as_str()))
            .collect::<Vec<_>>();
        self.tools
            .bind_with_metadata(&server.name, client, &pairs, &metadata)
            .map_err(|_| Error::Input)?;
        self.entries.append(&mut entries);
        Ok(())
    }

    /// Forward list changes promptly, including during human review.
    pub fn notify(&mut self, server: &str, method: &str) {
        self.tools.notify(server, method);
        if method == "notifications/prompts/list_changed" {
            self.commands.retain(|_, command| command.server != server);
        }
    }

    /// Retire this server's catalogs on lost readiness. Rebuild before reuse.
    pub fn disconnect(&mut self, server: &str) {
        self.notify(server, "notifications/tools/list_changed");
        self.notify(server, "notifications/prompts/list_changed");
        self.notify(server, "notifications/resources/list_changed");
    }

    fn available(&self) -> impl Iterator<Item = &Arc<Offer>> {
        self.entries
            .values()
            .filter(|offer| self.tools.contains(&offer.tool.action))
    }

    /// Capture the current declarations in deterministic action order.
    /// A list change or disconnect invalidates the affected server's tools.
    #[must_use]
    pub fn listing(&self) -> Listing {
        Listing(self.available().cloned().collect())
    }

    pub fn definitions(&self) -> impl Iterator<Item = &Tool> {
        self.available().map(|offer| &offer.tool)
    }

    /// Check both the generated action and the actual destination and input.
    /// Discard approved calls whenever the principal or permissions change.
    ///
    /// # Errors
    /// Rejects stale, hidden, malformed and denied calls before transport.
    pub fn prepare(
        &self,
        origin: Origin,
        action: &str,
        arguments: &Value,
        approve: impl FnOnce(Check<'_>, Selection<'_>) -> bool,
    ) -> Result<mcp::Invocation, Error> {
        if !self.tools.contains(action)
            || !self
                .entries
                .get(action)
                .is_some_and(|offer| offer.tool.available(origin))
        {
            return Err(Error::Target);
        }
        self.tools
            .prepare(action, arguments, |choice| review(choice, approve))
            .map_err(|err| {
                if err.code == "denied" {
                    Error::Target
                } else {
                    Error::Input
                }
            })
    }

    /// Return the original result, including structured output and tool errors.
    /// The host chooses what to send to the caller.
    ///
    /// # Errors
    /// Refuses expired or foreign approvals, invalid results and failed delivery.
    /// Reconcile an uncertain outcome before a new call.
    pub fn invoke(&mut self, call: mcp::Invocation) -> Result<Value, Error> {
        self.invoke_detailed(call).map_err(|_| Error::Backend)
    }

    /// Preserve the underlying client error code. A header mismatch
    /// invalidates outstanding approvals. Refresh and bind again before
    /// reviewing another request. Never forward host errors to a model.
    ///
    /// # Errors
    /// As for `invoke`, with the transport's original error.
    pub fn invoke_detailed(&mut self, call: mcp::Invocation) -> crate::relay::Result<Value> {
        let result = self.tools.invoke(call);
        self.prune_commands();
        result
    }
}

#[cfg(feature = "sessions")]
impl<T: Transport> Catalog<'_, T> {
    /// Offer direct calls to a local generation or proxy, respecting the
    /// effective execute permission on this turn.
    #[must_use]
    pub fn declarations(&self, execute: bool) -> Vec<crate::sessions::inference::Tool<'_>> {
        self.definitions()
            .filter(|tool| tool.available(Origin::Direct { execute }))
            .map(|tool| crate::sessions::inference::Tool {
                name: &tool.action,
                description: &tool.description,
                schema: &tool.input_schema,
            })
            .collect()
    }

    /// Resolve a whole direct host-tool step. Validate and authorize all
    /// calls before the first effect. Render only approved reply fields.
    ///
    /// # Errors
    /// Refuses hidden and client-owned functions, failed validation, denial,
    /// delivery and rendering errors. Earlier effects may have committed.
    pub fn dispatch(
        &mut self,
        step: crate::sessions::inference::Step,
        execute: bool,
        mut approve: impl FnMut(Check<'_>, Selection<'_>) -> bool,
        render: impl FnMut(&str, Value) -> crate::relay::Result<String>,
    ) -> crate::relay::Result<crate::sessions::inference::Request> {
        let result = self.tools.dispatch(
            step,
            |choice| {
                if !self
                    .entries
                    .get(choice.alias)
                    .is_some_and(|offer| offer.tool.available(Origin::Direct { execute }))
                {
                    return Err(crate::relay::error("hidden", "Tool unavailable"));
                }
                review(choice, &mut approve)
            },
            render,
        );
        self.prune_commands();
        result
    }
}
