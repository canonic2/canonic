//! Refuse ambiguous inherited or closer Codex MCP tables, without merging them.
use crate::{agents::mcp_scopes, review::Error};
use std::path::Path;

fn add_servers(
    observed: &mut mcp_scopes::Observation,
    doc: &toml_edit::DocumentMut,
    scope: &'static str,
) -> Result<(), Error> {
    if let Some(servers) = doc.get("mcp_servers") {
        let servers = servers
            .as_table_like()
            .ok_or(Error::Invalid("invalid Codex MCP scope table"))?;
        for (alias, entry) in servers.iter() {
            observed.add(alias, super::setup::observe_connection(entry), scope)?;
        }
    }
    Ok(())
}

fn document(
    observed: &mut mcp_scopes::Observation,
    path: &Path,
) -> Result<Option<toml_edit::DocumentMut>, Error> {
    observed
        .read(path)?
        .map(|source| {
            source
                .parse()
                .map_err(|_| Error::Invalid("invalid Codex MCP scope TOML"))
        })
        .transpose()
}

pub(super) fn discover(root: &Path, cwd: &Path) -> Result<mcp_scopes::Observation, Error> {
    let mut observed = mcp_scopes::Observation::new("codex", root, cwd);
    let layers = mcp_scopes::project_layers(root, cwd)?;
    let user = mcp_scopes::configuration("CODEX_HOME", ".codex")?.join("config.toml");
    let user = document(&mut observed, &user)?;
    let projects = match user.as_ref().and_then(|doc| doc.get("projects")) {
        Some(projects) => Some(
            projects
                .as_table_like()
                .ok_or(Error::Invalid("invalid Codex project trust table"))?,
        ),
        None => None,
    };
    let trust = |path: &Path| projects?.get(path.to_str()?)?.get("trust_level")?.as_str();
    if let Some(doc) = &user {
        add_servers(&mut observed, doc, "host-user")?;
    }
    let refused = layers.iter().any(|path| trust(path) == Some("untrusted"));
    let root_trust = trust(&layers[0]);
    if root_trust == Some("trusted") && !refused {
        for directory in layers {
            if let Some(doc) = document(&mut observed, &directory.join(".codex/config.toml"))? {
                add_servers(&mut observed, &doc, "host-project")?;
            }
        }
    } else if !refused && root_trust.is_none() {
        add_hub_servers(&mut observed, &layers[0], trust)?;
    }
    Ok(observed)
}

/// Binds the Codex MCP servers Hub published in its workspace checkout
/// `root`, exactly as its receipts record them. Hub trusts a checkout it
/// created for one launch, through an argument this observation can't see,
/// when the user trusts the project or, on macOS, when the checkout's Codex
/// configuration holds exactly Hub's own servers; that is what Codex then
/// loads. `trust` reads the user's trust decision for a folder: a
/// decision for the checkout, made by the caller, or the user's refusal of
/// the project binds nothing from Hub. Any problem with these sources binds
/// nothing from Hub rather than refusing other scopes.
fn add_hub_servers<'a>(
    observed: &mut mcp_scopes::Observation,
    root: &Path,
    trust: impl Fn(&Path) -> Option<&'a str>,
) -> Result<(), Error> {
    use crate::agents::hub_workspace::{self, CODEX as destination};
    let Some(hub) = hub_workspace::record(observed, root, &destination) else {
        return Ok(());
    };
    let project_trust = trust(&hub.project);
    if hub.servers.is_empty() || project_trust == Some("untrusted") {
        return Ok(());
    }
    let Ok(Some(doc)) = document(observed, &root.join(destination.file)) else {
        return Ok(());
    };
    let Some(servers) = doc
        .get(destination.key)
        .and_then(toml_edit::Item::as_table_like)
    else {
        return Ok(());
    };
    let published: Vec<_> = servers
        .iter()
        .map(|(alias, entry)| {
            let exact = hub.servers.get(alias).is_some_and(|value| {
                json(entry).is_some_and(|actual| published_by_hub(actual, value))
            });
            (alias, entry, exact)
        })
        .collect();
    // Hub grants its own launch trust, on macOS only, when the file holds
    // exactly its published servers: nothing else, none changed, none removed.
    let only_hub = cfg!(target_os = "macos")
        && doc.iter().all(|(key, _)| key == destination.key)
        && published.len() == hub.servers.len()
        && published.iter().all(|(_, _, exact)| *exact);
    if project_trust != Some("trusted") && !only_hub {
        return Ok(());
    }
    for (alias, entry, exact) in published {
        if exact {
            // Host-observed evidence, like the other `host-` scopes.
            observed.add(
                alias,
                super::setup::observe_connection(entry),
                "host-hub-workspace",
            )?;
        }
    }
    Ok(())
}

/// Whether a server table is the one Hub recorded. When Hub's value sets no
/// tool approval settings, Hub leaves those in the file to their owner, such
/// as Shield's pack decisions, so they are not part of the comparison.
fn published_by_hub(actual: serde_json::Value, recorded: &serde_json::Value) -> bool {
    if &actual == recorded {
        return true;
    }
    let recorded_rest = without_approvals(recorded.clone());
    &recorded_rest == recorded && without_approvals(actual) == recorded_rest
}

/// A server table without `default_tools_approval_mode`, `disabled_tools` and
/// each tool's `approval_mode`, dropping tool tables left empty.
fn without_approvals(mut value: serde_json::Value) -> serde_json::Value {
    let Some(table) = value.as_object_mut() else {
        return value;
    };
    table.remove("default_tools_approval_mode");
    table.remove("disabled_tools");
    if let Some(tools) = table
        .get_mut("tools")
        .and_then(serde_json::Value::as_object_mut)
    {
        tools.retain(|_, settings| {
            settings.as_object_mut().is_none_or(|settings| {
                settings.remove("approval_mode");
                !settings.is_empty()
            })
        });
        if tools.is_empty() {
            table.remove("tools");
        }
    }
    value
}

/// A TOML item as the JSON value Hub records for it; `None` for values JSON
/// cannot hold, which then match nothing.
fn json(item: &toml_edit::Item) -> Option<serde_json::Value> {
    if let Some(value) = item.as_value() {
        return value_json(value);
    }
    let table = item.as_table_like()?;
    table
        .iter()
        .map(|(key, item)| Some((key.to_owned(), json(item)?)))
        .collect::<Option<serde_json::Map<_, _>>>()
        .map(serde_json::Value::Object)
}

fn value_json(value: &toml_edit::Value) -> Option<serde_json::Value> {
    use toml_edit::Value;
    Some(match value {
        Value::String(text) => text.value().clone().into(),
        Value::Integer(number) => (*number.value()).into(),
        Value::Float(number) => serde_json::Number::from_f64(*number.value())?.into(),
        Value::Boolean(flag) => (*flag.value()).into(),
        Value::Datetime(_) => return None,
        Value::Array(items) => items
            .iter()
            .map(value_json)
            .collect::<Option<Vec<_>>>()?
            .into(),
        Value::InlineTable(table) => table
            .iter()
            .map(|(key, value)| Some((key.to_owned(), value_json(value)?)))
            .collect::<Option<serde_json::Map<_, _>>>()
            .map(serde_json::Value::Object)?,
    })
}

fn check_file(path: &Path, alias: &str) -> Result<(), Error> {
    if let Some(source) = mcp_scopes::read(path)? {
        let document: toml_edit::DocumentMut = source
            .parse()
            .map_err(|_| Error::Invalid("invalid Codex MCP scope TOML"))?;
        if let Some(servers) = document.get("mcp_servers") {
            let servers = servers
                .as_table_like()
                .ok_or(Error::Invalid("invalid Codex MCP scope table"))?;
            mcp_scopes::no_alias("codex", alias, servers.iter().map(|(name, _)| name))?;
        }
    }
    Ok(())
}

pub(super) fn check(root: &Path, cwd: &Path, alias: &str) -> Result<(), Error> {
    check_file(
        &mcp_scopes::configuration("CODEX_HOME", ".codex")?.join("config.toml"),
        alias,
    )?;
    for directory in mcp_scopes::project_layers(root, cwd)?.iter().skip(1) {
        check_file(&directory.join(".codex/config.toml"), alias)?;
    }
    Ok(())
}
