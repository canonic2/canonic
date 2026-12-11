//! Configuration inspection and historical activity are separate evidence.
use super::{Registration, State, agents, json, native};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

/// A connected administration server is not an enforcement plugin. Inspection
/// reads one bounded native file and never adopts a publisher's ownership.
pub(super) fn mcp_only(
    root: &Path,
    registered: Option<&Registration>,
    published: &[Value],
    diagnostics: &mut Vec<&'static str>,
) -> Vec<Value> {
    let agent = "opencode";
    if registered.is_some_and(|r| r.agents.contains_key(agent))
        || published.iter().any(|row| row["agent"] == agent)
    {
        return Vec::new();
    }
    let adapter = agents::find(agent).expect("OpenCode adapter");
    let found = super::files::read(root, adapter.spec().mcp_path.expect("OpenCode MCP file"))
        .and_then(|source| {
            source
                .map(|source| adapter.has_mcp_entry(&source))
                .transpose()
        });
    match found {
        Ok(Some(true)) => {
            if let Some(definition) = registered
                .and_then(|r| r.definition.as_ref())
                .filter(|definition| definition.covers(agent))
            {
                let host = definition.host();
                diagnostics.push("OpenCode Shield MCP is configured without the Hub-published enforcement plugin; run hub setup --agent opencode. MCP access alone does not enforce tool calls");
                vec![json!({
                    "agent": agent,
                    "surface": "mcp",
                    "status": "plugin-not-registered",
                    "managed_by": host.id,
                    "next_action": host.publish,
                    "live_host_verification": "unverified"
                })]
            } else {
                diagnostics.push("OpenCode Shield MCP is configured without a registered enforcement plugin; review mcp_setup with agents: [opencode]. MCP access alone does not enforce tool calls");
                vec![
                    json!({"agent":agent,"surface":"mcp","status":"plugin-not-registered",
                    "setup":{"tool":"mcp_setup","arguments":{"agents":[agent]}},"live_host_verification":"unverified"}),
                ]
            }
        }
        _ => Vec::new(),
    }
}

pub(super) fn host_hooks(
    root: &Path,
    registered: Option<&Registration>,
    state: &State,
    diagnostics: &mut Vec<&'static str>,
) -> Vec<Value> {
    let Some((registration, definition)) =
        registered.and_then(|r| r.definition.as_ref().map(|d| (r, d)))
    else {
        return Vec::new();
    };
    let host = definition.host();
    let previous_roots: Vec<_> = state.operator["portable_launch_roots"]
        .as_array()
        .into_iter()
        .flatten()
        .take(2)
        .filter_map(Value::as_str)
        .map(Path::new)
        .collect();
    agents::ADAPTERS
        .iter()
        .filter_map(|adapter| {
            let agent = adapter.spec().id;
            if !definition.covers(agent) || registration.agents.contains_key(agent) {
                return None;
            }
            let status =
                match native::published_hooks(root, agent, &registration.binary, &previous_roots) {
                    Ok(None) => return None,
                    Ok(Some(true)) => "installed",
                    Ok(Some(false)) => {
                        diagnostics.push(
                        "Publisher-managed native hooks or agent settings are incomplete or disabled",
                    );
                        "degraded"
                    }
                    Err(_) => {
                        diagnostics.push(
                            "Publisher-managed native hooks are unreadable, conflicting or changed",
                        );
                        "degraded"
                    }
                };
            Some(
                json!({"agent":agent,"surface":"native-hooks","managed_by":host.id,"status":status,
                "default_mode":state.settings.default_mode.get(agent)}),
            )
        })
        .collect()
}

/// Status's `integration_state`: how far agent integrations are set up,
/// summarized from `coverage`. Independent of the `enforcement` setting.
pub(in crate::review) fn integration_state(coverage: &Value) -> &'static str {
    if coverage["repair_needed"] == true {
        "degraded"
    } else if coverage["installed_integrations"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty())
        || !coverage["legacy_interceptor"].is_null()
    {
        "installed"
    } else if coverage["host_integration"]["agent"] == "hub" {
        "defined-for-hub"
    } else if !coverage["host_integration"].is_null() {
        "retired-publisher"
    } else if coverage["mcp_only_integrations"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row["owned"] == true))
    {
        "mcp-only"
    } else {
        "not-installed"
    }
}

pub(super) fn verification(state: &State) -> Value {
    let mut latest = BTreeMap::<&str, Value>::new();
    if state.history_available {
        for event in &state.events {
            let p = &event["provenance"];
            if p["surface"] != "hook"
                || p["project_id"] != state.project_id
                || !matches!(event["kind"].as_str(), Some("decision" | "completion"))
            {
                continue;
            }
            let Some(agent) = p["agent"]
                .as_str()
                .map(agents::canonical_id)
                .filter(|agent| agents::find(agent).is_some())
            else {
                continue;
            };
            let Some(recorded_at) = event["recorded_at"].as_str() else {
                continue;
            };
            if latest.get(agent).is_none_or(|row| {
                row["recorded_at"]
                    .as_str()
                    .is_none_or(|at| at < recorded_at)
            }) {
                latest.insert(agent, json!({"agent":agent,"recorded_at":recorded_at,
                    "event":p["host_event_name"],"kind":event["kind"],"event_id":event["event_id"]}));
            }
        }
    }
    json!({"state":if latest.is_empty() {"unverified"} else {"observed"},
        "basis":"retained-hook-history","history_available":state.history_available,
        "agents":latest.into_values().collect::<Vec<_>>(),
        "scope":"Recorded hook activity only; current host loading and future interception are not attested. Missing history does not prove hooks are inactive.",
        "inspect":"shield history list"})
}

/// Combine inspected registrations with separately attributed activity evidence.
pub(super) fn complete(report: &mut Value, state: &State, published: Vec<Value>) {
    report["installed_integrations"]
        .as_array_mut()
        .expect("integration rows")
        .extend(published);
    if !report["installed_integrations"]
        .as_array()
        .expect("integration rows")
        .is_empty()
    {
        report["tool_interception"] = json!(if report["repair_needed"] == true {
            "native hook configuration needs repair; see diagnostics"
        } else {
            "native hooks installed; see verification for recorded activity"
        });
    }
    report["verification"] = verification(state);
    if report["verification"]["state"] == "observed" {
        report["live_host_verification"] = json!("observed");
    }
}
