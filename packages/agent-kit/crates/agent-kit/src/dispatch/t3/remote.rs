//! T3 Code tools on a host-authenticated, initialized MCP session. Each
//! transport instance must stay bound to one environment and principal.
use super::invalid;
pub use crate::mcp::Transport;
use crate::{
    mcp::{Catalog, Client},
    relay::{Result, error},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub struct Remote<T> {
    client: Client<T>,
    unresolved: BTreeMap<String, Option<String>>,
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
        })
    }

    #[must_use]
    pub fn tools(&self) -> &BTreeMap<String, Value> {
        static EMPTY: BTreeMap<String, Value> = BTreeMap::new();
        self.client.catalog(Catalog::Tools).unwrap_or(&EMPTY)
    }

    fn invoke(&mut self, name: &str, args: Value) -> Result<Value> {
        let reply = self.client.call(name, args)?;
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
        if name == "t3_thread_launch" {
            return Err(invalid());
        }
        self.invoke(name, args)
    }

    /// Bind a launch to a unique host-issued ID. None selects Scratch. Retain
    /// the lookup even after a successful reply until the host saves the result.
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
        args["clientRequestId"] = json!(id);
        if let Some(project) = project {
            args["projectId"] = json!(project);
        }
        self.unresolved
            .insert(id.into(), project.map(str::to_owned));
        self.invoke("t3_thread_launch", args)
    }

    /// Poll on the same session and project. An empty result can still mean
    /// the launch is in flight. Never infer permission to launch again.
    ///
    /// # Errors
    /// Fails for an unknown or retired launch and on tool or transport failure.
    pub fn reconcile(&mut self, id: &str) -> Result<Value> {
        let project = self.unresolved.get(id).ok_or_else(invalid)?;
        let mut args = json!({"clientRequestId":id});
        if let Some(project) = project {
            args["projectId"] = json!(project);
        } else {
            args["allProjects"] = json!(true);
        }
        self.invoke("t3_thread_list", args)
    }

    /// Retire only after the host has persisted the outcome. Never reuse IDs.
    pub fn retire(&mut self, id: &str) -> bool {
        self.unresolved.remove(id).is_some()
    }
}
