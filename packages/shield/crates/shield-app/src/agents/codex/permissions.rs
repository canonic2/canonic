//! Merge pack tool decisions into Codex MCP server tables by occurrence ownership.
use crate::{policy::Decision, review::Error};
use canonic_agent_kit::codex::{ToolDecision, ToolDecisions};
use std::collections::{BTreeMap, BTreeSet};

/// Tool decisions by server alias, then tool name.
pub(crate) type Tools = BTreeMap<String, BTreeMap<String, Decision>>;

pub(crate) struct Update {
    pub(crate) source: Option<String>,
    pub(crate) owned: Tools,
    /// Aliases that gained a setting in this merge.
    pub(crate) added: BTreeSet<String>,
}

fn to_kit(tools: &Tools) -> ToolDecisions {
    tools
        .iter()
        .map(|(alias, entries)| {
            let entries = entries
                .iter()
                .map(|(tool, decision)| {
                    let decision = match decision {
                        Decision::Allow => ToolDecision::Allow,
                        Decision::Ask => ToolDecision::Ask,
                        Decision::Deny => ToolDecision::Deny,
                    };
                    (tool.clone(), decision)
                })
                .collect();
            (alias.clone(), entries)
        })
        .collect()
}

fn from_kit(tools: ToolDecisions) -> Tools {
    tools
        .into_iter()
        .map(|(alias, entries)| {
            let entries = entries
                .into_iter()
                .map(|(tool, decision)| {
                    let decision = match decision {
                        ToolDecision::Allow => Decision::Allow,
                        ToolDecision::Ask => Decision::Ask,
                        ToolDecision::Deny => Decision::Deny,
                    };
                    (tool, decision)
                })
                .collect();
            (alias, entries)
        })
        .collect()
}

fn map_error(error: &canonic_agent_kit::Error) -> Error {
    let text = error.to_string();
    if text.contains("invalid Codex configuration") {
        Error::Invalid("invalid Codex configuration")
    } else if text.contains("Codex MCP server must be a table") {
        Error::Invalid("Codex MCP server must be a table")
    } else {
        Error::Invalid("Codex MCP tool settings must be tables and string lists")
    }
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
    let updated = canonic_agent_kit::codex::patch_table_approvals(
        source,
        &to_kit(previous),
        &to_kit(selected),
        own,
    )
    .map_err(|error| map_error(&error))?;
    Ok(Update {
        source: updated.source,
        owned: from_kit(updated.owned),
        added: updated.added,
    })
}

/// Whether every setting in `owned` is still in its server table in `source`.
/// A missing setting or table is the user's edit, which unreviewed
/// maintenance must not undo.
pub(crate) fn holds_all(source: Option<&str>, owned: &Tools) -> Result<bool, Error> {
    canonic_agent_kit::codex::table_holds_approvals(source, &to_kit(owned))
        .map_err(|error| map_error(&error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use toml_edit::DocumentMut;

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
