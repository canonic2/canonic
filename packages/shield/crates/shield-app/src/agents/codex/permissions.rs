//! Merge pack tool decisions into Codex MCP server tables by occurrence ownership.
use crate::{policy::Decision, review::Error};
use std::collections::{BTreeMap, BTreeSet};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, TableLike, Value};

/// Tool decisions by server alias, then tool name.
pub(crate) type Tools = BTreeMap<String, BTreeMap<String, Decision>>;

pub(crate) struct Update {
    pub(crate) source: Option<String>,
    pub(crate) owned: Tools,
    /// Aliases that gained a setting in this merge.
    pub(crate) added: BTreeSet<String>,
}

/// Write `selected` into the existing server tables of `source`, withdrawing
/// the `previous` settings Shield wrote that are no longer selected. A setting
/// already in the file belongs to its existing owner: Shield neither changes
/// nor claims it. Servers the file does not define are left out, and so are
/// servers with a `default_tools_approval_mode` outside `own`, the tables
/// Shield projects: another owner manages their tool approvals, such as Hub
/// when it holds permission authority.
pub(crate) fn merge(
    source: Option<&str>,
    previous: &Tools,
    selected: &Tools,
    own: &BTreeSet<String>,
) -> Result<Update, Error> {
    let text = source.unwrap_or("");
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|_| Error::Invalid("invalid Codex configuration"))?;
    let mut owned = Tools::new();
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
            .ok_or(Error::Invalid("Codex MCP server must be a table"))?;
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
    Ok(Update {
        source: if output == text {
            source.map(str::to_owned)
        } else {
            Some(output)
        },
        owned,
        added,
    })
}

/// Whether every setting in `owned` is still in its server table in `source`.
/// A missing setting or table is the user's edit, which unreviewed
/// maintenance must not undo.
pub(crate) fn holds_all(source: Option<&str>, owned: &Tools) -> Result<bool, Error> {
    let mut doc: DocumentMut = source
        .unwrap_or("")
        .parse()
        .map_err(|_| Error::Invalid("invalid Codex configuration"))?;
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

/// Codex's `approval_mode` for a decision; a denied tool is disabled instead.
fn mode(decision: Decision) -> Option<&'static str> {
    match decision {
        Decision::Allow => Some("approve"),
        Decision::Ask => Some("prompt"),
        Decision::Deny => None,
    }
}

fn invalid() -> Error {
    Error::Invalid("Codex MCP tool settings must be tables and string lists")
}

fn tool_mode<'a>(server: &'a dyn TableLike, tool: &str) -> Result<Option<&'a str>, Error> {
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

fn disabled(server: &mut dyn TableLike) -> Result<Option<&mut Array>, Error> {
    server
        .get_mut("disabled_tools")
        .map(|list| {
            list.as_array_mut()
                .filter(|list| list.iter().all(|item| item.as_str().is_some()))
                .ok_or_else(invalid)
        })
        .transpose()
}

fn holds(server: &mut dyn TableLike, tool: &str, decision: Decision) -> Result<bool, Error> {
    Ok(match mode(decision) {
        Some(mode) => tool_mode(server, tool)? == Some(mode),
        None => disabled(server)?
            .is_some_and(|list| list.iter().any(|item| item.as_str() == Some(tool))),
    })
}

/// Add the setting, unless the tool already has another approval mode.
fn grant(
    server: &mut dyn TableLike,
    inline: bool,
    tool: &str,
    decision: Decision,
) -> Result<bool, Error> {
    let Some(mode) = mode(decision) else {
        if server.get("disabled_tools").is_none() {
            server.insert("disabled_tools", Item::Value(Value::Array(Array::new())));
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

/// The table at `key`, created when missing: inline inside an inline server,
/// otherwise a table of its own, implicit when it only holds other tables.
fn child<'a>(
    parent: &'a mut dyn TableLike,
    key: &str,
    inline: bool,
    implicit: bool,
) -> Result<&'a mut dyn TableLike, Error> {
    if parent.get(key).is_none() {
        let item = if inline {
            Item::Value(Value::InlineTable(InlineTable::new()))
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

/// Remove the setting Shield wrote while the file still holds it, and the
/// containers it leaves empty. An empty list or table changes nothing in Codex.
fn withdraw(server: &mut dyn TableLike, tool: &str, decision: Decision) -> Result<(), Error> {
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

    /// A merge in a file whose tables Shield does not project.
    fn merge(source: Option<&str>, previous: &Tools, selected: &Tools) -> Result<Update, Error> {
        super::merge(source, previous, selected, &BTreeSet::new())
    }

    fn tools(entries: &[(&str, &str, Decision)]) -> Tools {
        let mut tools = Tools::new();
        for (alias, tool, decision) in entries {
            tools
                .entry((*alias).into())
                .or_default()
                .insert((*tool).into(), *decision);
        }
        tools
    }

    const HUB: &str = "# Acme servers\n[mcp_servers.acme]\ncommand = \"acme-mcp\"\nargs = []\n";

    #[test]
    fn decisions_become_codex_tool_settings_and_withdraw_cleanly() {
        let selected = tools(&[
            ("acme", "read", Decision::Allow),
            ("acme", "edit", Decision::Ask),
            ("acme", "erase", Decision::Deny),
            ("missing", "read", Decision::Allow),
        ]);
        let update = merge(Some(HUB), &Tools::new(), &selected).unwrap();
        let written = update.source.unwrap();
        let doc: DocumentMut = written.parse().unwrap();
        let server = &doc["mcp_servers"]["acme"];
        assert_eq!(
            server["tools"]["read"]["approval_mode"].as_str(),
            Some("approve")
        );
        assert_eq!(
            server["tools"]["edit"]["approval_mode"].as_str(),
            Some("prompt")
        );
        assert_eq!(
            server["disabled_tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect::<Vec<_>>(),
            ["erase"]
        );
        assert!(written.starts_with("# Acme servers\n"));
        assert!(written.contains("[mcp_servers.acme.tools.read]"));
        assert_eq!(
            update.owned,
            tools(&[
                ("acme", "read", Decision::Allow),
                ("acme", "edit", Decision::Ask),
                ("acme", "erase", Decision::Deny),
            ])
        );
        assert_eq!(update.added, BTreeSet::from(["acme".to_owned()]));

        let repeat = merge(Some(&written), &update.owned, &selected).unwrap();
        assert_eq!(repeat.source.as_deref(), Some(written.as_str()));
        assert_eq!(repeat.owned, update.owned);
        assert!(repeat.added.is_empty());

        let removed = merge(Some(&written), &update.owned, &Tools::new()).unwrap();
        assert_eq!(removed.source.as_deref(), Some(HUB));
        assert!(removed.owned.is_empty());
    }

    #[test]
    fn settings_already_in_the_file_keep_their_owner() {
        let source = "[mcp_servers.acme]\ncommand = \"acme-mcp\"\ndisabled_tools = [\"erase\"]\n\n[mcp_servers.acme.tools.read]\napproval_mode = \"prompt\"\n\n[mcp_servers.acme.tools.edit]\napproval_mode = \"approve\"\n";
        let selected = tools(&[
            ("acme", "read", Decision::Allow),
            ("acme", "edit", Decision::Allow),
            ("acme", "erase", Decision::Deny),
        ]);
        let update = merge(Some(source), &Tools::new(), &selected).unwrap();
        assert_eq!(update.source.as_deref(), Some(source));
        assert!(update.owned.is_empty());
        // Withdrawing what Shield never owned leaves the user's settings alone.
        let withdrawn = merge(Some(source), &Tools::new(), &Tools::new()).unwrap();
        assert_eq!(withdrawn.source.as_deref(), Some(source));
    }

    #[test]
    fn servers_with_a_default_approval_mode_have_another_owner() {
        let selected = tools(&[("acme", "read", Decision::Allow)]);
        let written = merge(Some(HUB), &Tools::new(), &selected)
            .unwrap()
            .source
            .unwrap();
        let managed = written.replace(
            "args = []\n",
            "args = []\ndefault_tools_approval_mode = \"prompt\"\n",
        );
        let update = merge(Some(&managed), &selected, &selected).unwrap();
        assert!(update.owned.is_empty());
        assert_eq!(
            update.source.as_deref(),
            Some(
                HUB.replace(
                    "args = []\n",
                    "args = []\ndefault_tools_approval_mode = \"prompt\"\n"
                )
                .as_str()
            )
        );
        // A table Shield projects carries its own default, and takes settings.
        let own = BTreeSet::from(["acme".to_owned()]);
        let update = super::merge(Some(&managed), &selected, &selected, &own).unwrap();
        assert_eq!(update.source.as_deref(), Some(managed.as_str()));
        assert_eq!(update.owned, selected);
    }

    #[test]
    fn a_changed_decision_replaces_only_shields_setting() {
        let owned = tools(&[("acme", "read", Decision::Allow)]);
        let written = merge(Some(HUB), &Tools::new(), &owned)
            .unwrap()
            .source
            .unwrap();
        let asked = tools(&[("acme", "read", Decision::Ask)]);
        let update = merge(Some(&written), &owned, &asked).unwrap();
        let doc: DocumentMut = update.source.unwrap().parse().unwrap();
        assert_eq!(
            doc["mcp_servers"]["acme"]["tools"]["read"]["approval_mode"].as_str(),
            Some("prompt")
        );
        assert_eq!(update.owned, asked);
        // A mode the user set in place of Shield's is theirs; Shield stops claiming it.
        let edited = written.replace("\"approve\"", "\"writes\"");
        let update = merge(Some(&edited), &owned, &owned).unwrap();
        assert_eq!(update.source.as_deref(), Some(edited.as_str()));
        assert!(update.owned.is_empty());
    }

    #[test]
    fn inline_server_tables_get_inline_settings() {
        let source = "[mcp_servers]\nacme = { command = \"acme-mcp\" }\n";
        let selected = tools(&[
            ("acme", "read", Decision::Allow),
            ("acme", "erase", Decision::Deny),
        ]);
        let update = merge(Some(source), &Tools::new(), &selected).unwrap();
        let written = update.source.unwrap();
        let doc: DocumentMut = written.parse().unwrap();
        assert_eq!(
            doc["mcp_servers"]["acme"]["tools"]["read"]["approval_mode"].as_str(),
            Some("approve")
        );
        let removed = merge(Some(&written), &update.owned, &Tools::new()).unwrap();
        let doc: DocumentMut = removed.source.unwrap().parse().unwrap();
        assert!(doc["mcp_servers"]["acme"].get("tools").is_none());
        assert!(doc["mcp_servers"]["acme"].get("disabled_tools").is_none());
    }

    #[test]
    fn missing_files_and_servers_stay_unwritten() {
        let selected = tools(&[("acme", "read", Decision::Allow)]);
        let update = merge(None, &Tools::new(), &selected).unwrap();
        assert!(update.source.is_none());
        assert!(update.owned.is_empty());
    }
}
