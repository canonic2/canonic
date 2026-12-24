//! Codex account protocol and MCP server approval helpers.
#[cfg(feature = "relay")]
pub mod accounts;
#[cfg(feature = "relay")]
pub mod approvals;
#[cfg(feature = "relay")]
pub mod history;
pub mod home;
#[cfg(feature = "codex-mcp")]
pub use accounts::mcp;
#[cfg(feature = "relay")]
pub mod models;
#[cfg(feature = "relay")]
pub mod startup;
#[cfg(feature = "relay")]
pub mod threads;
#[cfg(any(feature = "relay", all(feature = "control", unix)))]
pub(crate) mod wire;
#[cfg(feature = "relay")]
pub mod workspace;

use crate::{Error, Result};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, TableLike, Value as TomlValue};

/// Parameters shared by the control socket, foreground turns and account sessions.
#[cfg(any(feature = "relay", all(feature = "control", unix)))]
pub(crate) fn initialize(
    name: &str,
    version: &str,
    title: Option<&str>,
    capabilities: Option<Value>,
) -> Value {
    let mut params = json!({"clientInfo":{"name":name,"version":version}});
    if let Some(title) = title {
        params["clientInfo"]["title"] = json!(title);
    }
    if let Some(capabilities) = capabilities {
        params["capabilities"] = capabilities;
    }
    params
}

/// Per-tool approval decision represented in Codex's `[mcp_servers.<alias>]` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolDecision {
    /// Writes `tools.<tool>.approval_mode = "approve"`.
    Allow,
    /// Writes `tools.<tool>.approval_mode = "prompt"`.
    Ask,
    /// Appends `<tool>` to `disabled_tools`.
    Deny,
}

/// Tool decisions grouped by server alias, then tool name.
pub type ToolDecisions = BTreeMap<String, BTreeMap<String, ToolDecision>>;

/// Result of patching Codex server tables in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableUpdate {
    /// Updated TOML source when bytes changed, or the original source otherwise.
    pub source: Option<String>,
    /// Exact settings owned after the merge.
    pub owned: ToolDecisions,
    /// Server aliases that gained at least one setting in this merge.
    pub added: BTreeSet<String>,
}

const APPROVAL_KEYS: [&str; 2] = ["default_tools_approval_mode", "disabled_tools"];

/// Split a Codex server entry into `(entry_without_approvals, approvals)`.
///
/// Extracts `default_tools_approval_mode`, `disabled_tools`, and each tool's
/// `approval_mode`, dropping tool tables left empty so non-approval settings
/// remain intact.
#[must_use]
pub fn split_approvals(entry: &Value) -> (Value, Map<String, Value>) {
    let mut rest = entry.clone();
    let mut approvals = Map::new();
    let Some(table) = rest.as_object_mut() else {
        return (rest, approvals);
    };
    for key in APPROVAL_KEYS {
        if let Some(value) = table.remove(key) {
            approvals.insert(key.into(), value);
        }
    }
    if let Some(Value::Object(tools)) = table.get_mut("tools") {
        let mut modes = Map::new();
        tools.retain(|name, tool| {
            let Some(settings) = tool.as_object_mut() else {
                return true;
            };
            if let Some(mode) = settings.remove("approval_mode") {
                modes.insert(name.clone(), json!({"approval_mode": mode}));
            }
            !settings.is_empty()
        });
        if tools.is_empty() {
            table.remove("tools");
        }
        if !modes.is_empty() {
            approvals.insert("tools".into(), Value::Object(modes));
        }
    }
    (rest, approvals)
}

/// Return `entry` without Codex tool approval settings.
#[must_use]
pub fn without_approvals(entry: &Value) -> Value {
    split_approvals(entry).0
}

/// Reattach `approvals` returned by [`split_approvals`] onto `entry`.
#[must_use]
pub fn with_approvals(entry: &Value, approvals: &Map<String, Value>) -> Value {
    let mut value = entry.clone();
    for (key, approval) in approvals {
        if key == "tools" {
            for (tool, mode) in approval.as_object().into_iter().flatten() {
                value["tools"][tool]["approval_mode"] = mode["approval_mode"].clone();
            }
        } else {
            value[key] = approval.clone();
        }
    }
    value
}

/// Patch `selected` tool decisions into existing `[mcp_servers.<alias>]` tables
/// of `source`, withdrawing `previous` owned settings that are no longer
/// selected while preserving comments, formatting, and unrelated keys.
///
/// Pre-existing settings already present in the file stay with their existing
/// owner (neither changed nor claimed). Servers absent from the file, and
/// servers defining `default_tools_approval_mode` outside `own`, are left
/// untouched.
///
/// # Errors
/// Returns an error if `source` is not valid TOML or an affected server,
/// `tools`, or `disabled_tools` value has an unexpected type.
pub fn patch_table_approvals(
    source: Option<&str>,
    previous: &ToolDecisions,
    selected: &ToolDecisions,
    own: &BTreeSet<String>,
) -> Result<TableUpdate> {
    let text = source.unwrap_or("");
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|_| Error::invalid("invalid Codex configuration"))?;
    let mut owned = ToolDecisions::new();
    let mut added = BTreeSet::new();
    let empty = BTreeMap::new();
    let aliases: BTreeSet<&String> = previous.keys().chain(selected.keys()).collect();
    for alias in aliases {
        let Some(server) = doc
            .get_mut("mcp_servers")
            .and_then(Item::as_table_like_mut)
            .and_then(|servers| servers.get_mut(alias))
        else {
            continue;
        };
        let inline = server.is_inline_table();
        let server = server
            .as_table_like_mut()
            .ok_or_else(|| Error::invalid("Codex MCP server must be a table"))?;
        let before = previous.get(alias).unwrap_or(&empty);
        let wanted = if server.contains_key("default_tools_approval_mode") && !own.contains(alias) {
            &empty
        } else {
            selected.get(alias).unwrap_or(&empty)
        };
        for (tool, decision) in before {
            if wanted.get(tool) != Some(decision) {
                withdraw(server, tool, *decision)?;
            }
        }
        for (tool, decision) in wanted {
            if holds(server, tool, *decision)? {
                if before.get(tool) != Some(decision) {
                    continue;
                }
            } else if grant(server, inline, tool, *decision)? {
                added.insert(alias.clone());
            } else {
                continue;
            }
            owned
                .entry(alias.clone())
                .or_default()
                .insert(tool.clone(), *decision);
        }
    }
    let output = doc.to_string();
    Ok(TableUpdate {
        source: if output == text {
            source.map(str::to_owned)
        } else {
            Some(output)
        },
        owned,
        added,
    })
}

/// Whether every setting in `owned` is still present in its server table in `source`.
///
/// # Errors
/// Returns an error if `source` is not valid TOML or an inspected `tools` or
/// `disabled_tools` value has an unexpected type.
pub fn table_holds_approvals(source: Option<&str>, owned: &ToolDecisions) -> Result<bool> {
    let mut doc: DocumentMut = source
        .unwrap_or("")
        .parse()
        .map_err(|_| Error::invalid("invalid Codex configuration"))?;
    for (alias, tools) in owned {
        let Some(server) = doc
            .get_mut("mcp_servers")
            .and_then(Item::as_table_like_mut)
            .and_then(|servers| servers.get_mut(alias))
            .and_then(Item::as_table_like_mut)
        else {
            return Ok(false);
        };
        for (tool, decision) in tools {
            if !holds(server, tool, *decision)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn mode(decision: ToolDecision) -> Option<&'static str> {
    match decision {
        ToolDecision::Allow => Some("approve"),
        ToolDecision::Ask => Some("prompt"),
        ToolDecision::Deny => None,
    }
}

fn invalid() -> Error {
    Error::invalid("Codex MCP tool settings must be tables and string lists")
}

fn tool_mode<'a>(server: &'a dyn TableLike, tool: &str) -> Result<Option<&'a str>> {
    let Some(tools) = server.get("tools") else {
        return Ok(None);
    };
    let Some(settings) = tools.as_table_like().ok_or_else(invalid)?.get(tool) else {
        return Ok(None);
    };
    let Some(mode) = settings
        .as_table_like()
        .ok_or_else(invalid)?
        .get("approval_mode")
    else {
        return Ok(None);
    };
    mode.as_str().map(Some).ok_or_else(invalid)
}

fn disabled(server: &mut dyn TableLike) -> Result<Option<&mut Array>> {
    server
        .get_mut("disabled_tools")
        .map(|list| {
            list.as_array_mut()
                .filter(|list| list.iter().all(|item| item.as_str().is_some()))
                .ok_or_else(invalid)
        })
        .transpose()
}

fn holds(server: &mut dyn TableLike, tool: &str, decision: ToolDecision) -> Result<bool> {
    Ok(match mode(decision) {
        Some(mode) => tool_mode(server, tool)? == Some(mode),
        None => disabled(server)?
            .is_some_and(|list| list.iter().any(|item| item.as_str() == Some(tool))),
    })
}

fn grant(
    server: &mut dyn TableLike,
    inline: bool,
    tool: &str,
    decision: ToolDecision,
) -> Result<bool> {
    let Some(mode) = mode(decision) else {
        if server.get("disabled_tools").is_none() {
            server.insert(
                "disabled_tools",
                Item::Value(TomlValue::Array(Array::new())),
            );
        }
        disabled(server)?.expect("inserted list").push(tool);
        return Ok(true);
    };
    if tool_mode(server, tool)?.is_some() {
        return Ok(false);
    }
    let tools_inline = inline || server.get("tools").is_some_and(Item::is_inline_table);
    let tools = child(server, "tools", inline, true)?;
    let settings = child(tools, tool, tools_inline, false)?;
    settings.insert("approval_mode", toml_edit::value(mode));
    Ok(true)
}

fn child<'a>(
    parent: &'a mut dyn TableLike,
    key: &str,
    inline: bool,
    implicit: bool,
) -> Result<&'a mut dyn TableLike> {
    if parent.get(key).is_none() {
        let item = if inline {
            Item::Value(TomlValue::InlineTable(InlineTable::new()))
        } else {
            let mut table = Table::new();
            table.set_implicit(implicit);
            Item::Table(table)
        };
        parent.insert(key, item);
    }
    parent
        .get_mut(key)
        .and_then(Item::as_table_like_mut)
        .ok_or_else(invalid)
}

fn withdraw(server: &mut dyn TableLike, tool: &str, decision: ToolDecision) -> Result<()> {
    let Some(mode) = mode(decision) else {
        if let Some(list) = disabled(server)? {
            let last = list
                .iter()
                .enumerate()
                .filter(|(_, item)| item.as_str() == Some(tool))
                .map(|(index, _)| index)
                .last();
            if let Some(index) = last {
                list.remove(index);
            }
            if list.is_empty() {
                server.remove("disabled_tools");
            }
        }
        return Ok(());
    };
    if tool_mode(server, tool)? != Some(mode) {
        return Ok(());
    }
    let tools = server
        .get_mut("tools")
        .and_then(Item::as_table_like_mut)
        .expect("checked tool settings");
    let settings = tools
        .get_mut(tool)
        .and_then(Item::as_table_like_mut)
        .expect("checked tool settings");
    settings.remove("approval_mode");
    if settings.is_empty() {
        tools.remove(tool);
    }
    if tools.is_empty() {
        server.remove("tools");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_reattach_approvals_preserve_other_server_and_tool_fields() {
        let entry = json!({
            "command": "acme-mcp",
            "default_tools_approval_mode": "prompt",
            "disabled_tools": ["drop_db"],
            "tools": {
                "read": {"approval_mode": "approve"},
                "write": {"approval_mode": "prompt", "timeout_sec": 30}
            }
        });
        let (rest, approvals) = split_approvals(&entry);
        assert_eq!(
            rest,
            json!({"command": "acme-mcp", "tools": {"write": {"timeout_sec": 30}}})
        );
        assert_eq!(with_approvals(&rest, &approvals), entry);
    }

    #[test]
    fn patch_table_approvals_preserves_comments_and_prunes_empty_containers() {
        let source = "# keep\n[mcp_servers.acme]\ncommand = \"acme\"\n";
        let selected = BTreeMap::from([(
            "acme".to_owned(),
            BTreeMap::from([
                ("read".to_owned(), ToolDecision::Allow),
                ("drop".to_owned(), ToolDecision::Deny),
            ]),
        )]);
        let updated = patch_table_approvals(
            Some(source),
            &ToolDecisions::new(),
            &selected,
            &BTreeSet::new(),
        )
        .expect("merge");
        let text = updated.source.as_deref().expect("updated source");
        assert!(text.starts_with("# keep\n"));
        assert!(table_holds_approvals(Some(text), &updated.owned).expect("holds"));

        let withdrawn = patch_table_approvals(
            Some(text),
            &updated.owned,
            &ToolDecisions::new(),
            &BTreeSet::new(),
        )
        .expect("withdraw");
        assert_eq!(withdrawn.source.as_deref(), Some(source));
        assert!(withdrawn.owned.is_empty());
    }
}
