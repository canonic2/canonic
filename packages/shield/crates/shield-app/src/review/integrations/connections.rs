//! Active project connection diagnostics, separate from native hook ownership.
use super::{Path, Registration, Value, agents, json, review, verify_mcp_connection};
use crate::mcp_connections::{Connection, Transport, launcher::Binding};
use crate::review::mcp_binding::Problem;

#[cfg(test)]
mod tests;

/// One committed launcher and its exact owned host entry. Other aliases in the
/// same host file do not participate in this connection's authority.
fn retained_launch<'a>(
    registration: &'a Registration,
    agent: &str,
    id: &str,
) -> Option<(&'a str, &'a Value, &'a Value)> {
    if !registration.covers(agent) {
        return None;
    }
    let owned = registration.connections.get(agent)?;
    let binding = owned["launches"].get(id)?;
    let mut rows = owned["review"]
        .as_array()?
        .iter()
        .filter(|row| row["id"] == id && row["enabled"] == true);
    let alias = rows.next()?["alias"].as_str()?;
    if rows.next().is_some() {
        return None;
    }
    let entry = owned["entries"]
        .get(alias)
        .filter(|entry| !entry.is_null())?;
    Some((alias, binding, entry))
}

fn validate_pending_launch(
    metadata: &Value,
    registered: &Registration,
    agent: &str,
    id: &str,
) -> Result<(), super::Error> {
    let Some(plan) = super::pending(metadata)? else {
        return Ok(());
    };
    let unchanged = plan
        .previous
        .as_ref()
        .zip(plan.desired.as_ref())
        .is_some_and(|(previous, desired)| {
            registered.binary == previous.binary
                && registered.binary == desired.binary
                && retained_launch(registered, agent, id).is_some_and(|committed| {
                    retained_launch(previous, agent, id) == Some(committed)
                        && retained_launch(desired, agent, id) == Some(committed)
                })
        });
    if unchanged {
        Ok(())
    } else {
        Err(super::Error::Invalid(
            "this private MCP connection has an unsettled setup change",
        ))
    }
}

pub(super) fn native_matches(root: &Path, agent: &str, connection: &Connection) -> bool {
    connection.agents.get(agent).is_some_and(|alias| {
        verify_mcp_connection(root, agent, alias, &connection.transport).is_ok()
    })
}

pub(super) fn projected(
    root: &Path,
    registration: &Registration,
    agent: &str,
    id: &str,
    connection: &Connection,
) -> Result<Transport, super::Error> {
    let canonical_root = root.canonicalize()?;
    let root = canonical_root.as_path();
    // The activated transport is already reviewed authority. An existing native
    // entry that matches it needs no generated launcher or installation refresh.
    // Verification includes competing host scopes; alias equality alone is not
    // evidence of connection identity.
    if connection.local && native_matches(root, agent, connection) {
        return Ok(connection.transport.clone());
    }
    let owned = registration.connections.get(agent).unwrap_or(&Value::Null);
    let binding = if connection.local {
        let binding: Binding =
            serde_json::from_value(owned["launches"][id].clone()).map_err(|_| {
                super::Error::Invalid("private MCP launch binding needs reviewed setup")
            })?;
        if !binding.matches(connection) {
            return Err(super::Error::Invalid("private MCP launch settings changed"));
        }
        Some(binding)
    } else {
        None
    };
    match binding {
        Some(binding)
            if agents::find(agent)
                .is_some_and(crate::agents::AgentAdapter::portable_mcp_launcher) =>
        {
            let portable = binding.portable_projected(connection, &registration.binary, root)?;
            if connection
                .agents
                .get(agent)
                .is_some_and(|alias| verify_mcp_connection(root, agent, alias, &portable).is_ok())
            {
                Ok(portable)
            } else {
                // Exact old owned launchers remain valid until reviewed setup
                // or epoch maintenance replaces their historical path codec.
                binding.projected(connection, &registration.binary, root)
            }
        }
        Some(binding) => binding.projected(connection, &registration.binary, root),
        None => Ok(connection.projected(&registration.binary, root, None)?),
    }
}

pub(crate) fn mcp_projection(
    root: &Path,
    agent: &str,
    id: &str,
    connection: &Connection,
) -> Result<Transport, super::Error> {
    if !connection.local {
        return Ok(connection.transport.clone());
    }
    let state = review::storage::Store::open(root)?.read_checkpoint()?;
    state.check_operations()?;
    if native_matches(root, agent, connection) {
        return Ok(connection.transport.clone());
    }
    crate::mcp_connections::launcher::private_state(root)?;
    let registration = super::registration(&state.operator)?.ok_or(super::Error::Invalid(
        "private MCP launch is not registered",
    ))?;
    validate_pending_launch(&state.operator, &registration, agent, id)?;
    projected(root, &registration, agent, id, connection)
}

pub(crate) fn resolve_mcp_token(
    root: &Path,
    token: &str,
) -> Result<(String, Binding), super::Error> {
    if !crate::mcp_connections::launcher::valid_token(token) {
        return Err(super::Error::Invalid("invalid private MCP token"));
    }
    crate::mcp_connections::launcher::private_state(root)?;
    let state = review::storage::Store::open(root)?.read_checkpoint()?;
    state.check_operations()?;
    let registration = super::registration(&state.operator)?.ok_or(super::Error::Invalid(
        "private MCP launch is not registered",
    ))?;
    for (agent, owned) in &registration.connections {
        for (id, value) in owned["launches"].as_object().into_iter().flatten() {
            if let Ok(binding) = serde_json::from_value::<Binding>(value.clone())
                && binding.token == token
            {
                validate_pending_launch(&state.operator, &registration, agent, id)?;
                return Ok((id.clone(), binding));
            }
        }
    }
    Err(super::Error::Invalid("private MCP token is not registered"))
}

const MATCHES: &str = "matches reviewed settings";
const HOOKS_MISSING: &str = "hooks missing";
const SHADOWED: &str = "shadowed by another scope";
const UNREADABLE: &str = "unreadable entry";
/// This process may not read one of the agent's MCP files, as in a sandboxed
/// command. It limits the inspection and says nothing about the setup.
pub(in crate::review) const INSPECTION_RESTRICTED: &str = "inspection restricted";

fn restricted(error: &super::Error) -> bool {
    matches!(error, super::Error::McpConfiguration { source, .. }
        if crate::failure_cause::sandboxed(source))
}

/// The step for a row's `configuration`. Setup refuses the conflicting states,
/// so only the entry's owner can resolve them.
pub(in crate::review) fn next_action(configuration: &str) -> &'static str {
    match configuration {
        "edited" | "conflicting entry" => {
            "Restore the reviewed entry, rename the other server, or remove an obsolete entry, then run Shield setup."
        }
        SHADOWED => "Rename or remove the definition in the named scope, then run Shield setup.",
        UNREADABLE => "Fix or restore the named file so its entry parses, then run Shield setup.",
        INSPECTION_RESTRICTED => crate::failure_cause::OUTSIDE_SANDBOX,
        _ => {
            "Review Shield setup to update this entry. To withdraw the connection instead, remove it from the policy files first."
        }
    }
}

/// Whether setup would refuse until a person resolves the entry.
fn conflicts(configuration: &str) -> bool {
    matches!(
        configuration,
        "edited" | "conflicting entry" | SHADOWED | UNREADABLE
    )
}

/// One declared connection's entry in an agent's configuration.
struct EntryState {
    configuration: &'static str,
    detail: Option<String>,
}

impl EntryState {
    fn of(configuration: &'static str) -> Self {
        Self {
            configuration,
            detail: None,
        }
    }

    fn explained(configuration: &'static str, error: &super::Error) -> Self {
        Self {
            configuration,
            detail: Some(error.to_string()),
        }
    }
}

/// Compare an installed agent's entry with the reviewed connection. An entry
/// Shield wrote and nobody changed is only behind the policy files; any other
/// difference is one setup refuses to overwrite.
fn installed_binding(
    root: &Path,
    registration: &Registration,
    agent: &str,
    id: &str,
    alias: &str,
    connection: &Connection,
) -> EntryState {
    let transport = match projected(root, registration, agent, id, connection) {
        Ok(transport) => transport,
        // A connection setup has not projected yet, such as a new private
        // one: report an entry setup would refuse, else the projection.
        Err(error) => {
            let planned = planned_binding(root, agent, alias, connection);
            return if conflicts(planned.configuration) {
                planned
            } else {
                EntryState::explained("needs reviewed setup", &error)
            };
        }
    };
    let Err(error) = verify_mcp_connection(root, agent, alias, &transport) else {
        return EntryState::of(MATCHES);
    };
    if restricted(&error) {
        return EntryState::explained(INSPECTION_RESTRICTED, &error);
    }
    let super::Error::McpBinding { problem, .. } = &error else {
        return EntryState::explained("needs reviewed setup", &error);
    };
    let state = match problem {
        Problem::Missing { .. } => "missing",
        Problem::Shadowed { .. } => SHADOWED,
        Problem::Unreadable { .. } => UNREADABLE,
        Problem::Differs { .. } => {
            let owned =
                &registration.connections.get(agent).unwrap_or(&Value::Null)["entries"][alias];
            if owned.is_null() {
                "conflicting entry"
            } else if entry_unchanged(root, agent, alias, owned) {
                "outdated"
            } else {
                "edited"
            }
        }
    };
    EntryState::explained(state, &error)
}

/// Before setup, report only an entry setup would refuse. Setup replaces a
/// private launcher that Claude or Codex copied from another checkout.
fn planned_binding(root: &Path, agent: &str, alias: &str, connection: &Connection) -> EntryState {
    let Err(error) = verify_mcp_connection(root, agent, alias, &connection.transport) else {
        return EntryState::of(HOOKS_MISSING);
    };
    let super::Error::McpBinding { problem, .. } = &error else {
        return EntryState::of(HOOKS_MISSING);
    };
    match problem {
        Problem::Shadowed { .. } => EntryState::explained(SHADOWED, &error),
        Problem::Unreadable { .. } => EntryState::explained(UNREADABLE, &error),
        Problem::Differs { .. } if !(connection.local && copied_launcher(root, agent, alias)) => {
            EntryState::explained("conflicting entry", &error)
        }
        _ => EntryState::of(HOOKS_MISSING),
    }
}

/// An adapter and the project file holding its MCP entries.
fn mcp_file(root: &Path, agent: &str) -> Option<(&'static dyn agents::AgentAdapter, String)> {
    let adapter = agents::find(agent)?;
    Some((adapter, super::mcp_source(root, adapter).ok()??))
}

fn copied_launcher(root: &Path, agent: &str, alias: &str) -> bool {
    matches!(agent, "claude" | "codex")
        && mcp_file(root, agent).is_some_and(|(adapter, source)| {
            adapter
                .connection(&source, alias)
                .ok()
                .flatten()
                .is_some_and(|transport| super::setup::is_launcher(&transport))
        })
}

/// Whether the file still holds exactly the entry Shield recorded, by the
/// adapter's own ownership comparison.
fn entry_unchanged(root: &Path, agent: &str, alias: &str, owned: &Value) -> bool {
    mcp_file(root, agent).is_some_and(|(adapter, source)| {
        adapter
            .merge_connections(
                &source,
                &json!({alias:owned}),
                &std::collections::BTreeMap::new(),
            )
            .is_ok()
    })
}

/// Whether a declared connection's row needs setup or its owner's attention.
/// Automatically discovered servers have their own diagnostics.
pub(super) fn drifted(row: &Value) -> bool {
    row["mode"] != "automatic" && !row["configuration"].as_str().is_some_and(settled)
}

/// Whether a declared connection's state asks nothing of setup.
fn settled(configuration: &str) -> bool {
    matches!(configuration, "disabled" | MATCHES | INSPECTION_RESTRICTED)
}

pub(super) fn diagnose(
    root: &Path,
    snapshot: Option<&review::cache::Inspection>,
    registered: Option<&Registration>,
    diagnostics: &mut Vec<&'static str>,
) -> Vec<Value> {
    let _trace = crate::diagnostics::trace::span("integration.connections");
    let mut rows = Vec::new();
    if let Some(snapshot) = snapshot {
        if let Some(registration) = registered {
            for (agent, owned) in &registration.connections {
                for alias in owned["entries"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(alias, _)| alias)
                {
                    if snapshot.mcp_connection(agent, alias).is_none() {
                        diagnostics.push("owned MCP projection is inactive; run reviewed setup");
                    }
                }
            }
        }
        for (id, connection) in snapshot.mcp_connections() {
            for (agent, alias) in &connection.agents {
                let binding = if !connection.enabled {
                    EntryState::of("disabled")
                } else if let Some(registration) = registered.filter(|r| r.covers(agent)) {
                    installed_binding(root, registration, agent, id, alias, connection)
                } else {
                    planned_binding(root, agent, alias, connection)
                };
                let conflict = conflicts(binding.configuration);
                if conflict {
                    diagnostics.push(
                        "project MCP alias conflicts with another entry; resolve it before setup",
                    );
                } else if !settled(binding.configuration) {
                    diagnostics.push("project MCP binding needs reviewed setup");
                }
                let mut row = json!({"id":id,"agent":agent,"alias":alias,"configuration":binding.configuration,"source":if connection.local {"local"}else{"project"},"packs":connection.packs,"credential_readiness":"unverified","host_loading":"unverified","effective_connection_identity":"unverified"});
                if let Some(detail) = binding.detail {
                    row["diagnostic"] = json!(detail);
                    row["configuration_next_action"] = json!(next_action(binding.configuration));
                }
                if conflict {
                    row["conflict"] = json!(true);
                }
                rows.push(row);
            }
        }
        if snapshot.has_mcp_integrations() {
            automatic(root, snapshot, registered, diagnostics, &mut rows);
        }
    }
    // Several aliases can share a repair route; retain connection-specific
    // detail in rows without repeating the same problem in the human report.
    let mut seen = std::collections::BTreeSet::new();
    diagnostics.retain(|diagnostic| seen.insert(*diagnostic));
    rows
}

/// The row of an agent whose MCP servers could not be listed. Only a failure
/// that a sandbox does not explain is a problem to repair.
fn undiscovered(
    agent: &str,
    error: Option<&super::Error>,
    diagnostics: &mut Vec<&'static str>,
) -> Value {
    let restricted = error.is_some_and(restricted);
    let configuration = if restricted {
        INSPECTION_RESTRICTED
    } else {
        diagnostics.push("automatic MCP discovery unavailable; inspect host configuration");
        "discovery unavailable"
    };
    let mut row = json!({"agent":agent,"mode":"automatic","configuration":configuration,"effective_connection_identity":"unverified"});
    if let Some(error) = error {
        row["diagnostic"] = json!(error.to_string());
    }
    if restricted {
        row["configuration_next_action"] = json!(next_action(configuration));
    }
    row
}

fn automatic(
    root: &Path,
    snapshot: &review::cache::Inspection,
    registered: Option<&Registration>,
    diagnostics: &mut Vec<&'static str>,
    rows: &mut Vec<Value>,
) {
    for agent in ["claude", "codex", "agy"] {
        let adapter = crate::agents::find(agent).expect("supported discovery adapter");
        let observation = match adapter.discover_mcp(root, root) {
            Ok(Some(observation)) => observation,
            unavailable => {
                rows.push(undiscovered(agent, unavailable.err().as_ref(), diagnostics));
                continue;
            }
        };
        let hooks = if registered.is_some_and(|r| r.agents.contains_key(agent)) {
            "registered; host loading unverified"
        } else if let Some(definition) = registered.and_then(|r| r.definition.as_ref()) {
            if definition.host() == &super::host_definition::HUB {
                "defined for Hub; host loading unverified"
            } else {
                "retired publisher registration; host loading unverified"
            }
        } else {
            "not registered"
        };
        for (alias, entry) in &observation.entries {
            if snapshot
                .mcp_connections()
                .values()
                .any(|c| c.agents.get(agent) == Some(alias))
            {
                continue;
            }
            let resolution = observation.get(alias);
            let detail = resolution.as_ref().err().map(ToString::to_string);
            let configuration = match resolution {
                Ok(_) if entry.transport.as_ref().is_ok_and(Option::is_none) => {
                    "unsupported discovery scope; host permissions apply"
                }
                Ok(_) => "policy matching checked on interception",
                Err(_) => "ambiguous or unsupported configuration",
            };
            if detail.is_some() {
                diagnostics
                    .push("automatic MCP alias or connection is invalid; inspect its diagnostic");
            }
            rows.push(json!({"agent":agent,"alias":alias,"mode":"automatic","source":entry.source,
                "tool_namespace":crate::agents::mcp_namespace(agent, alias).ok(),"diagnostic":detail,
                "configuration_next_action":detail.as_ref().map(|_| "Resolve the reported alias or connection-settings problem in the native MCP configuration or its publisher, then reload the host. Reinstalling Shield alone does not rename third-party servers."),
                "configuration":configuration,"matches":[],"matching":"unchecked","hooks":hooks,
                "credential_readiness":"unverified","host_loading":"unverified","effective_connection_identity":"unverified"}));
        }
    }
}
