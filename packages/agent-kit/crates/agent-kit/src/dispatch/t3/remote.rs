//! T3 Code tools on a host-authenticated, initialized MCP session. Each
//! transport instance must stay bound to one environment and principal.
pub mod access;
#[cfg(feature = "t3-links")]
pub mod threads;

use super::{handoff, invalid, tools::exposure};
pub use crate::mcp::Transport;
use crate::{
    mcp::{Catalog, Client},
    relay::{Result, error},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub struct Remote<T> {
    client: Client<T>,
    unresolved: BTreeMap<String, Value>,
    linked_access: bool,
}

impl<T: Transport> Remote<T> {
    /// Follow paginated tool discovery. Discovery never grants tool access.
    ///
    /// # Errors
    /// Refuses loops, duplicate names, malformed schemas and unbounded catalogs.
    pub fn connect(transport: T) -> Result<Self> {
        let mut client = Client::new(transport);
        client.refresh(Catalog::Tools)?;
        Ok(Self {
            client,
            unresolved: BTreeMap::new(),
            linked_access: true,
        })
    }

    /// Apply the host's current decision on explicit environment routes.
    /// Disabling them leaves pending receipts intact and stops linked
    /// lookups as well as launches. Refresh before each operation. The
    /// host must still authorize every target on the selected transport.
    pub fn set_linked_access(&mut self, enabled: bool) {
        self.linked_access = enabled;
    }

    #[must_use]
    pub fn tools(&self) -> &BTreeMap<String, Value> {
        static EMPTY: BTreeMap<String, Value> = BTreeMap::new();
        self.client.catalog(Catalog::Tools).unwrap_or(&EMPTY)
    }

    fn advertises(&self, name: &str, field: &str) -> bool {
        self.tools()
            .get(name)
            .and_then(|tool| tool["inputSchema"]["properties"].get(field))
            .is_some_and(|schema| schema.is_object() || schema == true)
    }

    fn check_route(&self, name: &str, args: &Value) -> Result<()> {
        if let Some(environment) = args.get("environmentId")
            && (!self.linked_access
                || !environment
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.len() <= 1024)
                || !self.advertises(name, "environmentId"))
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn invoke(&mut self, name: &str, args: Value) -> Result<Value> {
        let reply = self.client.call_discovery(name, args)?;
        if reply["isError"] == true {
            return Err(error(
                "t3_tool",
                "T3 Code tool did not return a successful result",
            ));
        }
        Ok(reply)
    }

    /// Execute a reviewed non-launch operation. Pass fields from the advertised
    /// schema, including any required thread, workflow or environment binding.
    ///
    /// # Errors
    /// Refuses unadvertised tools and failed or malformed responses.
    pub fn call(&mut self, name: &str, args: Value) -> Result<Value> {
        let empty = json!({});
        let (target, input) = if name == exposure::CALL {
            exposure::target(&args, &empty).ok_or_else(invalid)?
        } else {
            (name, &args)
        };
        if target == "t3_thread_launch" {
            return Err(invalid());
        }
        self.check_route(target, input)?;
        self.invoke(name, args)
    }

    /// Poll the exact run for a pending notice. Reauthorize the caller
    /// and route first. Commit the structured result with the ticket.
    ///
    /// # Errors
    /// Refuses completed tickets, incomplete wait support, revoked routes
    /// and failed or unstructured tool results.
    #[cfg(feature = "workflow-sqlite")]
    pub fn wait_for_launch(&mut self, ticket: &super::notices::Ticket) -> Result<Value> {
        let args = ticket.wait().ok_or_else(invalid)?;
        let tool = "t3_thread_wait";
        if !self.accepts(tool, &args) {
            return Err(invalid());
        }
        let mut reply = self.call(tool, args)?;
        if !reply["structuredContent"].is_object() {
            return Err(invalid());
        }
        Ok(reply["structuredContent"].take())
    }

    fn accepts(&self, tool: &str, args: &Value) -> bool {
        args.as_object()
            .is_some_and(|fields| fields.keys().all(|key| self.advertises(tool, key)))
    }

    /// Send a reviewed move on a direct, authenticated destination session.
    /// Pass its verified environment. Persist the import before dispatch.
    /// Every supplied field must be advertised, including optional fields.
    ///
    /// # Errors
    /// Refuses revoked links, unsupported options, transport failures and
    /// mismatched receipts. Never assumes a failed call left the source idle.
    pub fn import(
        &mut self,
        environment: &str,
        import: &handoff::Import,
    ) -> Result<handoff::Receipt> {
        let tool = "t3_thread_import";
        let args = import.arguments();
        if !self.linked_access || environment != import.destination() || !self.accepts(tool, args) {
            return Err(invalid());
        }
        let reply = self.invoke(tool, args.clone())?;
        import.confirm(environment, &reply["structuredContent"])
    }

    /// Bind a launch to a unique host-issued ID. None selects an advertised
    /// Scratch target. Supply a title and an optional first `message`. Retain
    /// the lookup even after a successful reply until the host saves the result.
    /// A linked environment requires an explicit `environmentId` property on
    /// both tools. Never risk silently targeting the local environment.
    ///
    /// # Errors
    /// A transport failure is ambiguous. Call reconcile instead of retrying.
    pub fn launch(&mut self, id: &str, project: Option<&str>, mut args: Value) -> Result<Value> {
        if !self.tools().contains_key("t3_thread_launch")
            || !args.is_object()
            || id.trim().is_empty()
            || id.len() > 1024
            || project.is_some_and(|p| p.trim().is_empty() || p.len() > 1024)
            || self.unresolved.contains_key(id)
            || self.unresolved.len() >= 128
            || ["clientRequestId", "projectId", "allProjects"]
                .iter()
                .any(|&k| args.get(k).is_some())
        {
            return Err(invalid());
        }
        if args
            .get("scratch")
            .is_some_and(|flag| flag.as_bool() != Some(project.is_none()))
            || (project.is_none()
                && (args.get("workspaceStrategy").is_some()
                    || !self.advertises("t3_thread_launch", "scratch")))
            || (self.advertises("t3_thread_launch", "message")
                && ["prompt", "initialMessage"].iter().any(|&name| {
                    args.get(name).is_some() && !self.advertises("t3_thread_launch", name)
                }))
        {
            return Err(invalid());
        }
        let mut lookup = json!({"clientRequestId":id});
        if let Some(environment) = args.get("environmentId") {
            self.check_route("t3_thread_launch", &args)?;
            if !self.advertises("t3_thread_list", "environmentId") {
                return Err(invalid());
            }
            lookup["environmentId"] = environment.clone();
        }
        args["clientRequestId"] = json!(id);
        if let Some(project) = project {
            args["projectId"] = json!(project);
            lookup["projectId"] = json!(project);
        } else {
            args["scratch"] = json!(true);
            lookup["allProjects"] = json!(true);
        }
        self.unresolved.insert(id.into(), lookup);
        self.invoke("t3_thread_launch", args)
    }

    /// Poll on the same session, environment and project. An empty result can mean
    /// the launch is in flight. Never infer permission to launch again.
    ///
    /// # Errors
    /// Fails for an unknown or retired launch and on tool or transport failure.
    pub fn reconcile(&mut self, id: &str) -> Result<Value> {
        let args = self.unresolved.get(id).ok_or_else(invalid)?;
        self.check_route("t3_thread_list", args)?;
        self.invoke("t3_thread_list", args.clone())
    }

    /// Retire only after the host has persisted the outcome. Never reuse IDs.
    pub fn retire(&mut self, id: &str) -> bool {
        self.unresolved.remove(id).is_some()
    }
}
