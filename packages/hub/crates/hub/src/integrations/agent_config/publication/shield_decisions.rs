//! Tool decisions Hub hands to Shield when Shield is the permission authority.
//!
//! Hub writes no native tool approvals then. Each decision of a published
//! server becomes one entry of a file in Hub's own state folder instead, so it
//! goes through the same review, confirmation, receipts and withdrawal as
//! every other entry. Shield reads that file when it decides a call. Under
//! `decisions`, the agent and then the alias that agent knows the server by
//! hold one decision per named tool under `tools` and, under `default`, the
//! decision for every other tool.

use super::super::{
    layout::Root,
    model::{Decision, DefaultDecision, HookEvent},
    resolve::{Activation, Server},
};
use super::Row;
use super::projection::{Desired, EntryKey};
use crate::integrations::hosts::Format;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The file's name in the root's state folder.
const FILE: &str = "tool-decisions.json";
/// The key holding every agent's decisions.
const DECISIONS: &str = "decisions";
/// The key, beside a server's default, holding its named tools.
const TOOLS: &str = "tools";
/// The key holding the decision for tools without one of their own.
const DEFAULT: &str = "default";
/// Shield's own definition.
pub(super) const SHIELD: &str = "shield";

/// The file relative to `root`.
pub(super) fn destination(root: &Root) -> String {
    format!("{}/{FILE}", root.state().to_string_lossy())
}

/// Whether `key` is one handed decision in `root`.
pub(super) fn is_entry(root: &Root, key: &EntryKey) -> bool {
    !key.list && key.destination == destination(root)
}

/// Whether Hub hands `server`'s decisions to Shield. Shield authored the
/// decisions of its own definition and applies them to its own tools itself.
pub(super) fn hands(server: &Server) -> bool {
    server.id != SHIELD
}

/// The entries holding `server`'s decisions for `host`, which knows the
/// server as `alias`. A default of Ask is no decision: those tools keep
/// whatever Shield decides.
pub(super) fn entries(
    root: &Root,
    server: &Server,
    host: &str,
    alias: &str,
    identity: &str,
) -> Vec<Desired> {
    if !hands(server) {
        return Vec::new();
    }
    let destination = destination(root);
    let beside = vec![DECISIONS.to_owned(), host.to_owned(), alias.to_owned()];
    let named: Vec<String> = beside.iter().cloned().chain([TOOLS.to_owned()]).collect();
    let default = match server.permissions.default.value {
        DefaultDecision::Ask => None,
        DefaultDecision::Allow => Some(Decision::Allow),
        DefaultDecision::Deny => Some(Decision::Deny),
    };
    let tools = server
        .permissions
        .tools
        .iter()
        .map(|(tool, decision)| (named.clone(), tool.clone(), decision.value));
    default
        .map(|decision| (beside, DEFAULT.to_owned(), decision))
        .into_iter()
        .chain(tools)
        .map(|(key, alias, decision)| Desired {
            bundle_root: None,
            hook_template: None,
            entry: EntryKey {
                destination: destination.clone(),
                key,
                alias,
                list: false,
            },
            format: Format::Json,
            server: server.id.clone(),
            catalog_agent: None,
            surfaces: vec![host.to_owned()],
            value: json!(decision),
            review: None,
            identity: identity.to_owned(),
            notes: Vec::new(),
        })
        .collect()
}

/// The entry holding the default of the server that `key`, one named tool's
/// entry, belongs to. A default's own entry has none beside it.
pub(super) fn default_beside(key: &EntryKey) -> Option<EntryKey> {
    let [decisions, host, alias, _tools] = key.key.as_slice() else {
        return None;
    };
    Some(EntryKey {
        destination: key.destination.clone(),
        key: vec![decisions.clone(), host.clone(), alias.clone()],
        alias: DEFAULT.to_owned(),
        list: false,
    })
}

/// The agents whose Shield hook identifies the server an MCP call names, with
/// the hook event on which it answers that call's permission prompt.
const DECIDES_MCP_CALLS: [(&str, HookEvent); 4] = [
    ("claude", HookEvent::PreToolUse),
    ("codex", HookEvent::PermissionRequest),
    ("agy", HookEvent::PreToolUse),
    ("copilot-cli", HookEvent::PreToolUse),
];

/// Whether Shield applies decisions handed for `host`: its hook decides MCP
/// calls there and `shield`, the definition of Shield that Hub publishes,
/// gives the agent a hook on the event that answers the prompt. Without that
/// definition Shield's own setup installs the hooks, and Hub cannot tell
/// where.
pub(super) fn applies_in(host: &str, shield: Option<&Server>) -> bool {
    let Some((_, event)) = DECIDES_MCP_CALLS.iter().find(|(agent, _)| *agent == host) else {
        return false;
    };
    shield.is_none_or(|shield| {
        shield.activation == Activation::Active
            && shield.agents.effective.iter().any(|agent| agent == host)
            && shield.hooks.iter().any(|hook| {
                hook.events.contains(event)
                    && hook
                        .agents
                        .as_ref()
                        .is_none_or(|agents| agents.iter().any(|agent| agent == host))
            })
    })
}

/// The notice for the agents that `rows`, a plan's entries in `root`, hand
/// decisions for where Shield, published as `shield`, applies none.
pub(super) fn unheard(root: &Root, rows: &[Row], shield: Option<&Server>) -> Option<String> {
    let file = destination(root);
    let handed: BTreeSet<&str> = rows
        .iter()
        .filter(|row| row.destination == file && row.action.changes() && row.entry.is_some())
        .flat_map(|row| row.surfaces.iter().map(String::as_str))
        .collect();
    let unheard: Vec<&str> = handed
        .into_iter()
        .filter(|host| !applies_in(host, shield))
        .collect();
    (!unheard.is_empty()).then(|| {
        format!(
            "Shield has no hook that decides MCP calls in {}, so the tool decisions handed to it do not apply there. Those calls follow the agent's own permissions.",
            unheard.join(", ")
        )
    })
}

/// Whether the entry's value lets its tools run without asking.
pub(super) fn allows(value: Option<&Value>) -> bool {
    strictness(value) == Some(0)
}

/// Whether a change lifts a restriction from an entry's tools. `current` and
/// `wanted` each pair the entry's own value with the default beside it, which
/// decides a tool that has no entry. Withdrawing an Ask or a Deny counts
/// unless a default as strict takes its place.
pub(super) fn loosens(
    current: (Option<&Value>, Option<&Value>),
    wanted: (Option<&Value>, Option<&Value>),
) -> bool {
    let effective = |(own, default): (Option<&Value>, Option<&Value>)| {
        strictness(own).or_else(|| strictness(default)).unwrap_or(0)
    };
    effective(current) > effective(wanted)
}

/// How much the decision in an entry's value restricts its tools. An absent
/// entry, or a value that is no decision, is `None`.
fn strictness(value: Option<&Value>) -> Option<u8> {
    Some(match Decision::deserialize(value?).ok()? {
        Decision::Allow => 0,
        Decision::Ask => 1,
        Decision::Deny => 2,
    })
}
