//! Codex connection projection retains exact owned tables and native prompts.
use crate::{agents::SettingsUpdate, mcp_connections::Transport, review::Error};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fmt::Write as _};
use toml_edit::{DocumentMut, Item, Table};

pub(super) fn merge(
    source: &str,
    previous: &Value,
    desired: &BTreeMap<String, Transport>,
) -> Result<SettingsUpdate, Error> {
    let mut doc: DocumentMut = source
        .parse()
        .map_err(|_| Error::Invalid("invalid Codex configuration"))?;
    if !doc.contains_key("mcp_servers") {
        doc["mcp_servers"] = Item::Table(Table::new());
    }
    let servers = doc["mcp_servers"]
        .as_table_mut()
        .ok_or(Error::Invalid("Codex mcp_servers must be a table"))?;
    // Tool settings follow a reprojected table; their owners reconcile them.
    let mut carried = BTreeMap::new();
    for (alias, entry) in previous.as_object().into_iter().flatten() {
        if let Some(actual) = servers
            .get(alias)
            .filter(|actual| entry.as_str() != Some(connection_text(actual).as_str()))
        {
            let reviewed = entry
                .as_str()
                .and_then(|text| text.parse::<DocumentMut>().ok())
                .and_then(|table| super::setup::connection_entry(table.as_item()).ok());
            return Err(super::SPEC.alias_conflict(
                alias,
                super::setup::connection_entry(actual).ok().as_ref(),
                reviewed.as_ref(),
            ));
        }
        if let Some(mut table) = servers.remove(alias) {
            carried.insert(alias.clone(), take_settings(&mut table));
        }
    }
    let mut owned = serde_json::Map::new();
    for (alias, transport) in desired {
        if servers.contains_key(alias) {
            continue;
        }
        let mut text = String::new();
        match transport {
            Transport::Defaults { .. } => return Err(Error::Invalid("unresolved MCP defaults")),
            Transport::Http { url } => {
                writeln!(text, "url = {}", json!(url)).expect("writing to String");
            }
            Transport::Stdio { command, args, env } => {
                write!(
                    text,
                    "command = {}\nargs = {}\n",
                    json!(command),
                    json!(args)
                )
                .expect("writing to String");
                if !env.is_empty() {
                    writeln!(
                        text,
                        "env = {{ {} }}",
                        env.iter()
                            .map(|(k, v)| format!("{} = {}", json!(k), json!(v)))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                    .expect("writing to String");
                }
            }
        }
        text.push_str("default_tools_approval_mode = \"prompt\"\n");
        let parsed: DocumentMut = text
            .parse()
            .map_err(|_| Error::Invalid("Codex MCP encoding"))?;
        let mut table = parsed.as_table().clone();
        owned.insert(alias.clone(), json!(table.to_string()));
        for (key, item) in carried.remove(alias).unwrap_or_default() {
            table.insert(key, item);
        }
        servers.insert(alias, Item::Table(table));
    }
    let output = doc.to_string();
    // Existing manual aliases may be bound, but never silently adopted.
    for (alias, transport) in desired {
        // An entry Shield cannot decode is another server's, as far as setup knows.
        let actual = super::setup::connection(&output, alias).ok().flatten();
        if actual.as_ref() != Some(transport) {
            return Err(super::SPEC.alias_conflict(alias, actual.as_ref(), Some(transport)));
        }
    }
    Ok(SettingsUpdate {
        source: output,
        ownership: Some(Value::Object(owned)),
    })
}

/// Per-tool approval settings, which pack decisions add and withdraw
/// separately from the connection a table holds.
const TOOL_SETTINGS: [&str; 2] = ["tools", "disabled_tools"];

/// The owned text of a server table: its connection, without tool settings.
fn connection_text(table: &Item) -> String {
    let mut table = table.clone();
    take_settings(&mut table);
    table.to_string()
}

/// Remove a server table's tool settings, detached from their place in the
/// file so they render after the table they join.
fn take_settings(table: &mut Item) -> Vec<(&'static str, Item)> {
    let Some(table) = table.as_table_like_mut() else {
        return Vec::new();
    };
    TOOL_SETTINGS
        .into_iter()
        .filter_map(|key| {
            let mut item = table.remove(key)?;
            if let Some(child) = item.as_table_mut() {
                super::setup::detach_positions(child);
            }
            Some((key, item))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stdio(arg: &str) -> BTreeMap<String, Transport> {
        BTreeMap::from([(
            "acme".to_owned(),
            Transport::Stdio {
                command: "acme-connector".into(),
                args: vec![arg.into()],
                env: BTreeMap::new(),
            },
        )])
    }

    #[test]
    fn reprojected_tables_keep_their_tool_settings() {
        let first = merge("", &Value::Null, &stdio("one")).unwrap();
        let settings = "disabled_tools = [\"erase\"]\n\n[mcp_servers.acme.tools.read]\napproval_mode = \"approve\"\n";
        let source = first.source.replace(
            "default_tools_approval_mode = \"prompt\"\n",
            &format!("default_tools_approval_mode = \"prompt\"\n{settings}"),
        );
        let owned = first.ownership.unwrap();

        let repeat = merge(&source, &owned, &stdio("one")).unwrap();
        assert_eq!(repeat.source, source);
        assert_eq!(repeat.ownership.as_ref(), Some(&owned));

        let moved = merge(&source, &owned, &stdio("two")).unwrap();
        assert!(
            moved.source.contains("args = [\"two\"]"),
            "{}",
            moved.source
        );
        assert!(moved.source.ends_with(settings), "{}", moved.source);
        assert!(
            !moved.ownership.unwrap()["acme"]
                .as_str()
                .unwrap()
                .contains("disabled_tools")
        );

        let removed = merge(&source, &owned, &BTreeMap::new()).unwrap();
        assert!(!removed.source.contains("acme"), "{}", removed.source);
    }
}
