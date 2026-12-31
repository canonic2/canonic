//! Optional tool discovery on top of an MCP Kit session. Use one instance
//! per catalog and trust boundary. Only an authenticated host can bind
//! request headers to an active provider session.
mod search;
mod server;
#[cfg(feature = "t3")]
pub mod t3;

use canonic_mcp_kit::{Annotations, Tool};
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};

pub const SEARCH: &str = "tool_search";
pub const CALL: &str = "tool_call";
fn helper(name: &str) -> bool {
    matches!(name, SEARCH | CALL)
}

fn target<'a>(
    args: &'a Value,
    empty: &'a Value,
    metadata: Option<&str>,
) -> Option<(&'a str, &'a Value)> {
    let name = args["name"]
        .as_str()?
        .trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
    let input = args.get("arguments").unwrap_or(empty);
    (!name.is_empty()
        && name.is_ascii()
        && !helper(name)
        && input.is_object()
        && args.as_object()?.keys().all(|key| {
            matches!(key.as_str(), "name" | "arguments") || Some(key.as_str()) == metadata
        }))
    .then_some((name, input))
}

/// Extend the application's catalog with discovery and invocation.
/// Provide approval and visibility policy through the same catalog as
/// the target tools. Dispatch the resolved target under its own policy.
#[must_use]
pub fn tools() -> [Tool; 2] {
    [
        Tool::new(SEARCH, "Find tools by name or purpose.", json!({
            "type":"object", "properties":{"query":{"type":"string","maxLength":500}},
            "required":["query"], "additionalProperties":false
        })).with_annotations(Annotations {
            read_only_hint: Some(true), destructive_hint: Some(false),
            ..Annotations::default()
        }),
        Tool::new(CALL, "Call a tool by its exact name with an optional arguments object.", json!({
            "type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"object"}},
            "required":["name"]
        })).with_annotations(Annotations {
            read_only_hint: Some(false), open_world_hint: Some(false),
            ..Annotations::default()
        })
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Full,
    Dynamic,
    Proxy,
    /// List just the selected tools. Visibility remains a catalog decision.
    Fixed,
}

/// Bind listing preferences to an authenticated provider session.
/// Use the default for ordinary clients, including outside applications.
#[derive(Clone, Copy, Default)]
pub struct Audience<'a>(Option<Provider<'a>>);

#[derive(Clone, Copy)]
struct Provider<'a> {
    session: &'a str,
    mode: Mode,
    initial: &'a [&'a str],
    metadata: Option<&'a str>,
}

impl<'a> Audience<'a> {
    /// Select a listing strategy for a verified provider session.
    /// Dynamic discovery starts with search, proxy discovery also exposes
    /// invocation. Both include the application's initial tools. Full
    /// discovery lists all authorized non-helper tools.
    #[must_use]
    pub fn new(session: &'a str, mode: Mode, initial: &'a [&'a str]) -> Self {
        if session.trim().is_empty() {
            return Self::default();
        }
        Self(Some(Provider {
            session,
            mode,
            initial,
            metadata: None,
        }))
    }

    /// Accept an adapter's display field on the proxy envelope. In the
    /// target arguments, drop that field only if the schema omits it.
    #[must_use]
    pub fn with_metadata(mut self, field: &'a str) -> Self {
        if let Some(client) = &mut self.0 {
            client.metadata = Some(field);
        }
        self
    }
}

/// Names discovered by the last 256 provider sessions to load tools.
/// The selection stores no arguments, descriptions, schemas or grants.
#[derive(Default)]
pub struct Exposure {
    loaded: VecDeque<(String, BTreeSet<String>)>,
}

impl Exposure {
    /// Forget a retired provider before reusing its key.
    pub fn forget(&mut self, session: &str) {
        self.loaded.retain(|(id, _)| id != session);
    }

    fn load(&mut self, session: &str, rows: &[Value]) {
        let mut names = self
            .loaded
            .iter()
            .position(|(id, _)| id == session)
            .and_then(|i| self.loaded.remove(i))
            .map_or_else(BTreeSet::new, |(_, names)| names);
        names.extend(
            rows.iter()
                .filter_map(|row| row["name"].as_str().map(str::to_owned)),
        );
        self.loaded.push_back((session.to_owned(), names));
        if self.loaded.len() > 256 {
            self.loaded.pop_front();
        }
    }

    /// Apply to names already approved for this request's view. This is a
    /// listing filter only. Calls must always use the original catalog.
    #[must_use]
    pub fn listed(&self, audience: Audience<'_>, name: &str) -> bool {
        let Some(client) = audience.0 else {
            return !helper(name);
        };
        if client.mode == Mode::Full {
            return !helper(name);
        }
        if client.initial.contains(&name) && !helper(name) {
            return true;
        }
        if client.mode == Mode::Fixed {
            return false;
        }
        if name == SEARCH {
            return true;
        }
        if client.mode == Mode::Proxy {
            return name == CALL;
        }
        self.loaded
            .iter()
            .any(|(id, names)| id == client.session && names.contains(name))
    }
}

impl<T: super::Transport> super::Client<T> {
    /// Search the current server and refresh its tools when it announces
    /// a list change. Keep the raw result, including tool-level failures.
    ///
    /// # Errors
    /// Fails if the helper is unavailable or the call or refresh fails.
    pub fn search_tools(&mut self, query: &str) -> crate::relay::Result<Value> {
        self.call_discovery(SEARCH, json!({"query":query}))
    }

    /// # Errors
    /// Returns tool invocation and catalog refresh errors.
    pub fn call_discovery(&mut self, name: &str, args: Value) -> crate::relay::Result<Value> {
        let reply = self.call(name, args)?;
        if name == SEARCH && reply["isError"] != true && self.take_change(super::Catalog::Tools) {
            self.refresh(super::Catalog::Tools)?;
        }
        Ok(reply)
    }

    /// Invoke a tool through a server advertising `tool_call`. Check
    /// the actual target and the proxy envelope before transmitting either.
    /// The caller supplies the current authorization decision for each.
    ///
    /// # Errors
    /// Refuses ambiguous names, nested helpers, non-object arguments and
    /// denied operations. Propagates transport and response errors.
    pub fn call_proxy(
        &mut self,
        name: &str,
        arguments: Value,
        mut allow: impl FnMut(&str, &Value) -> bool,
    ) -> crate::relay::Result<Value> {
        let mut envelope = json!({"name":name});
        envelope["arguments"] = arguments;
        let empty = json!({});
        let (resolved, input) = target(&envelope, &empty, None).ok_or_else(super::invalid)?;
        if resolved != name || !allow(resolved, input) || !allow(CALL, &envelope) {
            return Err(super::invalid());
        }
        self.call(CALL, envelope)
    }
}
