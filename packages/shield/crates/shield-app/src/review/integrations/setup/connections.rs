//! Prepare declarative connections in the same reviewed, resumable native plan.
use super::{Error, Path, Registration, Value, agents, files, json};
use crate::mcp_connections::{Connections, Transport, launcher::Binding};
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub(in crate::review::integrations) enum Projection<'a> {
    Setup(&'a Connections),
    Activation(&'a Connections),
}

pub(super) fn prepare_connections(
    root: &Path,
    shared: &str,
    previous: Option<&Registration>,
    mut desired: Option<&mut Registration>,
    changes: &mut Vec<files::Change>,
    targets: &[String],
) -> Result<
    (
        String,
        Option<String>,
        super::super::claude_permissions::Bindings,
        super::super::codex_permissions::Bindings,
    ),
    Error,
> {
    use super::super::{claude_permissions as permissions, codex_permissions};
    // The connections are the policy files' connections. An enrolled
    // project's plan records their revision so applying it can refuse files
    // changed since review; init writes the files itself after planning.
    let policy = if crate::layout::configured(root) {
        Some(crate::review::files::load(root)?)
    } else {
        None
    };
    let empty = BTreeMap::new();
    let configured = policy.as_ref().map_or(&empty, |policy| {
        policy.evaluator.effective().mcp_connections()
    });
    let shared = prepare_configured(
        root,
        shared,
        previous,
        desired.as_deref_mut(),
        changes,
        targets,
        Projection::Setup(configured),
    )?;
    let roots = policy
        .as_ref()
        .map(|policy| {
            super::super::access_roots::selected(root, desired.as_deref(), &policy.evaluator)
        })
        .transpose()?
        .unwrap_or_default();
    super::super::access_roots::prepare_for(
        root,
        changes,
        previous,
        desired.as_deref_mut(),
        &roots,
        &|agent| agents::find(agent).is_some_and(|adapter| selected(targets, adapter)),
    )?;
    let claude = agents::find("claude").expect("Claude adapter");
    let bindings = if selected(targets, claude) {
        let owned = permissions::owned(previous)?;
        let rules = policy
            .as_ref()
            .map(|policy| {
                permissions::selected(root, previous, desired.as_deref(), &policy.evaluator, true)
            })
            .transpose()?
            .unwrap_or_default();
        permissions::prepare(
            root,
            changes,
            &owned,
            desired.as_deref_mut(),
            &rules,
            &shared,
        )?
    } else {
        permissions::Bindings::new()
    };
    let codex = agents::find("codex").expect("Codex adapter");
    let codex_bindings = if selected(targets, codex) {
        let owned = codex_permissions::owned(previous)?;
        let tools = policy
            .as_ref()
            .map(|policy| {
                codex_permissions::selected(root, previous, desired.as_deref(), &policy.evaluator)
            })
            .transpose()?
            .unwrap_or_default();
        codex_permissions::prepare(root, changes, &owned, desired, &tools)?
    } else {
        codex_permissions::Bindings::new()
    };
    let policy_revision = policy
        .filter(|_| {
            !bindings.is_empty() || !codex_bindings.is_empty() || crate::layout::enrolled(root)
        })
        .map(|policy| policy.evaluator.revision().to_owned());
    Ok((shared, policy_revision, bindings, codex_bindings))
}

pub(in crate::review::integrations) fn prepare_configured(
    root: &Path,
    shared: &str,
    previous: Option<&Registration>,
    mut desired: Option<&mut Registration>,
    changes: &mut Vec<files::Change>,
    targets: &[String],
    projection: Projection<'_>,
) -> Result<String, Error> {
    let (configured, setup) = match projection {
        Projection::Setup(connections) => (connections, true),
        Projection::Activation(connections) => (connections, false),
    };
    let mut shared = shared.to_owned();
    for adapter in agents::ADAPTERS {
        let agent = adapter.spec().id;
        if !selected(targets, *adapter) {
            continue;
        }
        let old = previous
            .and_then(|r| r.connections.get(agent))
            .unwrap_or(&Value::Null);
        let retained = desired.as_ref().is_some_and(|r| r.covers(agent));
        let mut entries = BTreeMap::new();
        let mut repairable = Vec::new();
        let mut launches = BTreeMap::new();
        let mut native = std::collections::BTreeSet::new();
        let mut old_entries = old["entries"].clone();
        if retained {
            for (id, connection) in configured.iter().filter(|(_, c)| c.enabled) {
                if let Some(alias) = connection.agents.get(agent) {
                    adapter.check_mcp_scopes(root, root, alias)?;
                    if connection.local
                        && super::super::connections::native_matches(root, agent, connection)
                    {
                        native.insert(alias.clone());
                        // Matching native entries belong to their existing owner.
                        // Relinquish any prior projection without deleting it.
                        if let Some(entries) = old_entries.as_object_mut() {
                            entries.remove(alias);
                        }
                        continue;
                    }
                    if connection.local && crate::layout::enrolled(root) {
                        crate::mcp_connections::launcher::private_state(root)?;
                    }
                    let binding = launch_binding(old, id, alias, connection)?;
                    let binary = &desired.as_ref().expect("retained registration").binary;
                    entries.insert(
                        alias.clone(),
                        match &binding {
                            Some(binding) if adapter.portable_mcp_launcher() => {
                                binding.portable_projected(connection, binary, root)?
                            }
                            Some(binding) => binding.projected(connection, binary, root)?,
                            None => connection.projected(binary, root, None)?,
                        },
                    );
                    if let Some(binding) = binding {
                        if setup
                            && matches!(agent, "claude" | "codex")
                            && old_entries.get(alias).is_none()
                        {
                            repairable.push(alias.as_str());
                        }
                        launches.insert(id.clone(), binding);
                    }
                }
            }
        }
        if entries.is_empty() && old.is_null() && native.is_empty() {
            continue;
        }
        let aliases = entries
            .keys()
            .chain(native.iter())
            .cloned()
            .collect::<Vec<_>>();
        let review=configured.iter().filter(|_|retained).filter_map(|(id,c)|c.agents.get(agent).map(|alias|json!({"id":id,"alias":alias,"enabled":c.enabled,"source":if c.local {"local"}else{"project"},"settings":c.transport,"packs":c.packs,"projection":if native.contains(alias) {"existing native entry"} else if c.local {"private Shield launcher"}else{"native project entry"}}))).collect::<Vec<_>>();
        let merge = |source: &str| {
            merge_launchers(*adapter, source, &old_entries, &entries, &repairable)
                .map_err(|error| with_declaration(root, agent, configured, error))
        };
        let ownership = if entries.is_empty()
            && old_entries
                .as_object()
                .is_none_or(serde_json::Map::is_empty)
        {
            Value::Null
        } else {
            merge_mcp_file(root, changes, adapter.spec().mcp_path, &mut shared, merge)?
        };
        let mut settings = None;
        // Native entry ownership and Shield-added enablement are separate.
        let old_settings = old["settings"].clone();
        files::edit(root, changes, adapter.spec().hooks_path, |source| {
            let update =
                adapter.connection_settings(source.unwrap_or("{}"), &old_settings, &aliases)?;
            settings = update.ownership;
            Ok(update.source)
        })?;
        if let Some(registration) = desired.as_mut() {
            registration.connections.insert(
                agent.into(),
                json!({"entries":ownership,"settings":settings,"review":review,"launches":launches}),
            );
        }
    }
    Ok(shared)
}

fn merge_mcp_file(
    root: &Path,
    changes: &mut Vec<files::Change>,
    path: Option<&str>,
    shared: &mut String,
    merge: impl FnOnce(&str) -> Result<agents::SettingsUpdate, Error>,
) -> Result<Value, Error> {
    let ownership = if let Some(path) = path {
        let mut captured = None;
        files::edit(root, changes, path, |source| {
            let update = merge(source.unwrap_or(""))?;
            captured = update.ownership;
            Ok(update.source)
        })?;
        captured
    } else {
        let update = merge(if shared.is_empty() { "{}" } else { shared })?;
        *shared = update.source;
        update.ownership
    };
    Ok(ownership.unwrap_or(Value::Null))
}

/// A copied launcher has no registration here. During setup only, reproduce
/// its complete generated entry with the old locator for the adapter's exact
/// comparison. Only the new binding can enter the reviewed registration.
fn merge_launchers(
    adapter: &dyn agents::AgentAdapter,
    source: &str,
    previous: &Value,
    entries: &BTreeMap<String, Transport>,
    repairable: &[&str],
) -> Result<agents::SettingsUpdate, Error> {
    let result = adapter.merge_connections(source, previous, entries);
    if !matches!(&result, Err(Error::McpAliasConflict { alias, .. }) if repairable.contains(&alias.as_str()))
    {
        return result;
    }
    let mut copied = BTreeMap::new();
    for &alias in repairable {
        if let Ok(Some(actual)) = adapter.connection(source, alias)
            && copied_launcher(&actual, &entries[alias])
        {
            copied.insert(alias.to_owned(), actual);
        }
    }
    if copied.is_empty() {
        return result;
    }
    let empty = if adapter.spec().mcp_path.is_some() {
        ""
    } else {
        "{}"
    };
    let generated = adapter.merge_connections(empty, &Value::Null, &copied)?;
    let mut before = previous.clone();
    if let Some(Value::Object(entries)) = generated.ownership {
        for (alias, entry) in entries {
            before[alias] = entry;
        }
    }
    adapter.merge_connections(source, &before, entries)
}

/// Name the policy file declaring the connection an alias conflict is about,
/// so both sides of the conflict can be found.
fn with_declaration(root: &Path, agent: &str, configured: &Connections, mut error: Error) -> Error {
    if let Error::McpAliasConflict {
        alias, declared, ..
    } = &mut error
    {
        *declared = configured
            .values()
            .find(|connection| connection.enabled && connection.agents.get(agent) == Some(alias))
            .map(|connection| {
                let name = if connection.local {
                    "config.local.yml"
                } else {
                    "config.yml"
                };
                crate::layout::inside(root, &crate::layout::bundle_file(root, name))
                    .unwrap_or_else(|| name.to_owned())
            });
    }
    error
}

/// The locator of a private launcher entry, whichever checkout wrote it.
fn launcher_token(transport: &Transport) -> Option<&String> {
    let Transport::Stdio { args, .. } = transport else {
        return None;
    };
    let [_, _, _, _, flag, token, ..] = args.as_slice() else {
        return None;
    };
    (flag == "--token" && crate::mcp_connections::launcher::valid_token(token)).then_some(token)
}

pub(in crate::review::integrations) fn is_launcher(transport: &Transport) -> bool {
    launcher_token(transport).is_some()
}

fn copied_launcher(actual: &Transport, expected: &Transport) -> bool {
    let Some(token) = launcher_token(actual) else {
        return false;
    };
    let mut candidate = expected.clone();
    if let Transport::Stdio { args, .. } = &mut candidate
        && let Some(locator) = args.get_mut(5)
        && locator != token
    {
        locator.clone_from(token);
        return &candidate == actual;
    }
    false
}

fn selected(targets: &[String], adapter: &dyn crate::agents::AgentAdapter) -> bool {
    targets.iter().any(|target| {
        target == adapter.spec().id
            || super::host_definition::find_receipt(target).is_some()
                && adapter.supports_published_hooks()
    })
}

/// Stable locators belong to one connection, agent registration and alias.
fn launch_binding(
    old: &Value,
    id: &str,
    alias: &str,
    connection: &crate::mcp_connections::Connection,
) -> Result<Option<Binding>, Error> {
    if !connection.local {
        return Ok(None);
    }
    let previous = old["review"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|row| row["id"] == id && row["alias"] == alias)
        .then(|| serde_json::from_value::<Binding>(old["launches"][id].clone()).ok())
        .flatten();
    match previous {
        Some(binding) => binding.refreshed(connection).map(Some),
        None => Binding::new(connection).map(Some),
    }
}
