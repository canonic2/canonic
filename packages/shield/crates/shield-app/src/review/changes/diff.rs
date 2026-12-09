//! Structured differences between the active policy and a candidate: packs
//! added, removed, updated, re-profiled, switched between pinned and tracking
//! or between direct and dependency selections, pack variable values and rule
//! overrides, custom rules added, removed or edited, and access path changes.
//! Changes to the uncommitted local layer carry `"layer":"local"`. Reviews and
//! receipts carry them.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// One proposal-wide composition result. Entry flags do not establish causality
/// in a batch, and an incomplete comparison cannot prove absence of widening.
pub(in crate::review) fn override_permission_review(
    before: &Value,
    after: &Value,
    comparison: &Value,
) -> Option<Value> {
    let overridden = |candidate: &Value| {
        crate::configuration::layers::merged(candidate).is_ok_and(|config| {
            config["packs"].as_array().into_iter().flatten().any(|row| {
                [&row["overrides"], &row["local"]["overrides"]]
                    .iter()
                    .any(|overrides| {
                        overrides
                            .as_object()
                            .is_some_and(|entries| !entries.is_empty())
                    })
            })
        })
    };
    if !overridden(before) && !overridden(after) {
        return None;
    }
    let complete = comparison["complete"] == true
        && matches!(
            comparison["relation"].as_str(),
            Some("equivalent" | "restrictive" | "expansive" | "mixed")
        );
    let relation = if complete {
        comparison["relation"].clone()
    } else {
        json!("unknown")
    };
    Some(
        json!({"schema_version":1,"scope":"proposal","complete":complete,"relation":relation,
        "widens":if complete { json!(matches!(relation.as_str(), Some("expansive" | "mixed"))) } else { Value::Null },
        "coverage":comparison["coverage"],"incomplete_reason":comparison["incomplete_reason"],
        "comparison_revision":comparison["revision"],
        "expansion_witness":if comparison["expansion"].is_null() { Value::Null } else { json!("/comparison/expansion") },
        "restriction_witness":if comparison["restriction"].is_null() { Value::Null } else { json!("/comparison/restriction") }}),
    )
}

/// Changes from `before` (installed rows and project candidate) to `after`.
pub(in crate::review) fn between(
    before_meta: &Value,
    before_candidate: &Value,
    after_meta: &Value,
    after_candidate: &Value,
) -> Value {
    let mut changes = packs(&before_meta["installed"], &after_meta["installed"]);
    changes.extend(settings(before_candidate, after_candidate));
    changes.extend(rules(&before_candidate["rules"], &after_candidate["rules"]));
    for mut change in rules(
        &before_candidate["local_rules"],
        &after_candidate["local_rules"],
    ) {
        change["layer"] = json!("local");
        changes.push(change);
    }
    let config =
        |candidate: &Value| crate::configuration::layers::merged(candidate).unwrap_or_default();
    let (old, new) = (config(before_candidate), config(after_candidate));
    if let Some(native) = mcp_tool_changes(before_candidate, &old, after_candidate, &new) {
        changes.insert(0, native);
    }
    if old["schema_version"] == 1 && new["schema_version"] == 2 {
        let local: Value = before_candidate["local_config"]
            .as_str()
            .and_then(|source| crate::policy::parse(source).ok())
            .unwrap_or_default();
        changes.push(json!({
            "kind":"policy_contract", "before":"legacy", "after":"explicit",
            "shared_access":new["access_paths"], "local_access":new["local_access_paths"],
            "configured_roots_become_grants":true,
            "unmatched_requests_use_host_permissions":true,
            "session_modes_and_batch_grants_retired":false,
            "legacy_session_modes_and_argv_grants_retired":true,
            "codex_restart":"Restart Codex after migration to refresh cached permission rules.",
            "shared_default_mode":old["default_mode"], "shared_ask_fallback":old["ask_fallback"],
            "local_default_mode":local["default_mode"], "local_ask_fallback":local["ask_fallback"],
            "selected_packs":new["packs"].as_array().into_iter().flatten().map(|row| {
                json!({"id":row["id"],"version":row["version"],"profile":row["profile"],"layer":row["layer"]})
            }).collect::<Vec<_>>()
        }));
    }
    for (field, layer) in [("mcp", "project"), ("local_mcp", "local")] {
        let ids: std::collections::BTreeSet<_> = [&old[field], &new[field]]
            .into_iter()
            .filter_map(Value::as_object)
            .flat_map(serde_json::Map::keys)
            .collect();
        for id in ids {
            if old[field][id] != new[field][id] {
                let mut change = json!({"kind":"mcp","id":id,"layer":layer,"change":"changed"});
                if layer != "local" {
                    change["before"] = old[field][id].clone();
                    change["after"] = new[field][id].clone();
                }
                changes.push(change);
            }
        }
    }
    for (field, layer) in [
        ("access_paths", None),
        ("local_access_paths", Some("local")),
    ] {
        if old[field] != new[field] {
            let mut change = json!({"kind":"access_paths","change":"changed","before":old[field],"after":new[field]});
            if let Some(layer) = layer {
                change["layer"] = json!(layer);
            }
            changes.push(change);
        }
    }
    let disabled = |config: &Value| config["disabled"].as_array().cloned().unwrap_or_default();
    for entry in disabled(&new) {
        if !disabled(&old).iter().any(|e| e["id"] == entry["id"]) {
            changes.push(json!({"kind":"pack","change":"disabled","id":entry["id"],"version":entry["version"],"layer":"local"}));
        }
    }
    json!(changes)
}

#[derive(PartialEq, Eq)]
struct McpToolDeclaration {
    decision: String,
    /// `all`, or `claude` for the Claude-only form published packs use.
    agents: &'static str,
    matcher: String,
}

fn mcp_tool_declarations(
    candidate: &Value,
    config: &Value,
) -> BTreeMap<(String, String, String), McpToolDeclaration> {
    let mut declarations = BTreeMap::new();
    for (selection, artifact) in config["packs"].as_array().into_iter().flatten().zip(
        candidate["packs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    ) {
        if !artifact.contains("mcp-tool-permissions-v1")
            && !artifact.contains("claude-mcp-permissions-v1")
        {
            continue;
        }
        let Ok(pack) = crate::policy::parse::<Value>(artifact) else {
            continue;
        };
        let Some(id) = selection["id"].as_str() else {
            continue;
        };
        let id = selection["registry_identity"]
            .as_str()
            .map_or_else(|| id.to_owned(), |registry| format!("{registry}/{id}"));
        let profile = selection["profile"].as_str().unwrap_or("recommended");
        for (integration, definition) in pack["mcp_integrations"].as_object().into_iter().flatten()
        {
            let matcher = json!([definition["transport"], definition["fields"]]).to_string();
            let (agents, permissions) = if definition["permissions"].is_object() {
                ("all", &definition["permissions"])
            } else {
                ("claude", &definition["agents"]["claude"]["permissions"])
            };
            for (tool, decision) in permissions.as_object().into_iter().flatten() {
                if let Some(decision) = decision.as_str().or_else(|| decision[profile].as_str()) {
                    declarations.insert(
                        (id.clone(), integration.clone(), tool.clone()),
                        McpToolDeclaration {
                            decision: decision.to_owned(),
                            agents,
                            matcher: matcher.clone(),
                        },
                    );
                }
            }
        }
    }
    declarations
}

fn mcp_tool_changes(before: &Value, old: &Value, after: &Value, new: &Value) -> Option<Value> {
    let old = mcp_tool_declarations(before, old);
    let new = mcp_tool_declarations(after, new);
    let keys: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    let rows: Vec<_> = keys.into_iter().filter_map(|key| {
        let before = old.get(key);
        let after = new.get(key);
        (before != after).then(|| {
            let mut row = json!({"pack":key.0,"integration":key.1,"tool":key.2,
                "agents":after.or(before).map(|entry| entry.agents),
                "before":before.map(|entry| &entry.decision),"after":after.map(|entry| &entry.decision)});
            if let Some((old, new)) = before.zip(after) {
                if old.matcher != new.matcher {
                    row["matching_changed"] = json!(true);
                }
                if old.agents != new.agents {
                    row["agents_before"] = json!(old.agents);
                }
            }
            row
        })
    }).collect();
    (!rows.is_empty()).then(|| json!({"kind":KIND,"entries": rows}))
}

const KIND: &str = "mcp_tool_permissions";
const LEGACY_KIND: &str = "claude_mcp_permissions";

/// Whether a change row describes whole-tool MCP permissions, in either kind.
pub(in crate::review) fn is_mcp_tool_change(change: &Value) -> bool {
    change["kind"] == KIND || change["kind"] == LEGACY_KIND
}

pub(in crate::review) fn mcp_tool_lines(
    change: &Value,
    render: impl Fn(&Value) -> String,
) -> Vec<String> {
    let rows = change["entries"].as_array().map_or(&[][..], Vec::as_slice);
    let mut lines = vec![format!(
        "Change {} whole-tool MCP permissions for matching aliases.",
        rows.len()
    )];
    // Proposals retained by earlier releases carry the Claude-only kind and
    // no `agents` field.
    let legacy = change["kind"] == LEGACY_KIND;
    let agents = |value: &Value| match value.as_str() {
        Some("claude") => "Claude Code",
        None if legacy => "Claude Code",
        _ => "every agent",
    };
    for row in rows.iter().take(6) {
        let previous = row["before"].as_str().unwrap_or("none");
        let next = row["after"].as_str().unwrap_or("none");
        let matching = if row["matching_changed"] == true {
            " Matching connections may change."
        } else {
            ""
        };
        let scope = if row["agents_before"].is_string() {
            format!(
                " Applies to {} instead of {}.",
                agents(&row["agents"]),
                agents(&row["agents_before"])
            )
        } else {
            format!(" Applies to {}.", agents(&row["agents"]))
        };
        lines.push(format!(
            "{} / {} / {} ({previous} → {next}).{scope}{matching}",
            render(&row["pack"]),
            render(&row["integration"]),
            render(&row["tool"])
        ));
    }
    if rows.len() > 6 {
        lines.push(format!(
            "Plus {} more MCP tool permission changes.",
            rows.len() - 6
        ));
    }
    lines
}

/// Describe the material decision changes before the operator confirms migration.
/// Both presentations render the same facts, using their own safe text formatter.
pub(in crate::review) fn migration_lines(
    change: &Value,
    render: impl Fn(&Value) -> String,
) -> Vec<String> {
    let mut lines = vec![
        "Switch this project to explicit access policy with shared schema version 2.".into(),
        "Configured roots become grants for verified effects. Effects without a verified grant or applicable rule use host permissions.".into(),
        "Read and write roots keep the project, managed workspaces and agent working folders; configured roots add to them.".into(),
        "Policy source edits follow the declared grants, exclusions and rules. Legacy launch presets, agent default modes and argv grants stop deciding requests. Use conversation policy batches and session modes with explicit policy.".into(),
    ];
    lines.extend(change["codex_restart"].as_str().map(str::to_owned));
    for (layer, suffix) in [("shared", "shared"), ("local", "local only")] {
        let access = &change[format!("{layer}_access")];
        for (key, label) in [
            ("read", "Read grant"),
            ("write", "Read and write grant"),
            ("deny_read", "Read exclusion"),
            ("deny_write", "Write exclusion"),
        ] {
            for path in access[key].as_array().into_iter().flatten() {
                lines.push(format!("{label} for {} ({suffix}).", render(path)));
            }
        }
        for (key, label) in [
            ("default_mode", "default mode"),
            ("ask_fallback", "Ask fallback"),
        ] {
            for (agent, mode) in change[format!("{layer}_{key}")]
                .as_object()
                .into_iter()
                .flatten()
            {
                lines.push(format!(
                    "Retire {label} for {} {} ({suffix}).",
                    render(&json!(agent)),
                    render(mode)
                ));
            }
        }
    }
    lines.push("Selected packs, profiles and authored rules keep their ownership.".into());
    for row in change["selected_packs"].as_array().into_iter().flatten() {
        let layer = if row["layer"] == "local" {
            "local only"
        } else {
            "shared"
        };
        lines.push(format!(
            "Keep {} {} with profile {} ({layer}).",
            render(&row["id"]),
            render(&row["version"]),
            render(&row["profile"])
        ));
    }
    lines
}

/// A selection's values and overrides by layer. Local unsets and cleared
/// overrides appear as `{"unset":true}`.
fn layered(row: &Value, field: &str) -> (Value, Value) {
    if row["layer"] == "local" {
        return (json!({}), row[field].clone());
    }
    let mut local = row["local"][field].clone();
    let removed = if field == "variables" {
        "unset"
    } else {
        "clear_overrides"
    };
    for name in row["local"][removed].as_array().into_iter().flatten() {
        if let Some(name) = name.as_str() {
            local[name] = json!({"unset":true});
        }
    }
    (row[field].clone(), local)
}

/// Overrides in effect for a selection: shared ones, cleared or replaced locally.
fn effective_overrides(row: &Value) -> Value {
    let (mut shared, local) = layered(row, "overrides");
    if !shared.is_object() {
        shared = json!({});
    }
    for (id, change) in local.as_object().into_iter().flatten() {
        if change == &json!({"unset":true}) {
            shared.as_object_mut().map(|s| s.remove(id));
        } else {
            shared[id] = change.clone();
        }
    }
    shared
}

fn packs(before: &Value, after: &Value) -> Vec<Value> {
    let key = |row: &Value| (row["source_identity"].clone(), row["id"].clone());
    let rows = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let mode = |row: &Value| {
        if row["pinned"] == true {
            "pinned"
        } else {
            "tracking"
        }
    };
    let role = |row: &Value| {
        if row["direct"] == false {
            "dependency"
        } else {
            "direct"
        }
    };
    let (before, after) = (rows(before), rows(after));
    let mut changes = Vec::new();
    for row in &after {
        let pack = |change: &str| {
            let mut entry = json!({"kind":"pack","change":change,"id":row["id"],"version":row["version"],
                "profile":row["profile"],"dependency":row["direct"] == false,"mode":mode(row),"digest":row["digest"]});
            if row["layer"] == "local" {
                entry["layer"] = json!("local");
            }
            entry
        };
        match before.iter().find(|old| key(old) == key(row)) {
            None => changes.push(pack("added")),
            Some(old) => {
                if old["version"] != row["version"] {
                    let mut change = pack("updated");
                    change["from"] = old["version"].clone();
                    changes.push(change);
                }
                if old["profile"] != row["profile"] {
                    let mut change = pack("profile");
                    change["from"] = old["profile"].clone();
                    changes.push(change);
                }
                if mode(old) != mode(row) {
                    let mut change = pack("mode");
                    change["from"] = json!(mode(old));
                    changes.push(change);
                }
                if role(old) != role(row) {
                    let mut change = pack("role");
                    change["role"] = json!(role(row));
                    change["from"] = json!(role(old));
                    changes.push(change);
                }
            }
        }
    }
    for old in before
        .iter()
        .filter(|old| !after.iter().any(|row| key(row) == key(old)))
    {
        let mut removed = json!({"kind":"pack","change":"removed","id":old["id"],"version":old["version"],
            "profile":old["profile"],"dependency":old["direct"] == false,"mode":mode(old)});
        if old["layer"] == "local" {
            removed["layer"] = json!("local");
        }
        changes.push(removed);
    }
    changes
}

/// Variable values and overrides of retained and newly selected packs.
/// A newly selected pack's overrides are compared with its selected profile.
fn settings(before: &Value, after: &Value) -> Vec<Value> {
    let selections = |candidate: &Value| {
        crate::configuration::layers::merged(candidate)
            .ok()
            .and_then(|config| config["packs"].as_array().cloned())
            .unwrap_or_default()
    };
    let key = |row: &Value| (row["registry_identity"].clone(), row["id"].clone());
    let old_rows = selections(before);
    let mut changes = Vec::new();
    for (index, row) in selections(after).iter().enumerate() {
        let previous = old_rows
            .iter()
            .enumerate()
            .find(|(_, old)| key(old) == key(row));
        let artifact = after["packs"][index].as_str().unwrap_or_default();
        let profile = |selection: &Value| {
            serde_json::from_value::<crate::policy::Profile>(selection["profile"].clone())
                .unwrap_or_default()
        };
        let selected_profile = profile(row);
        let (old, old_artifact, old_profile) = previous.map_or(
            (&Value::Null, artifact, selected_profile),
            |(old_index, old)| {
                (
                    old,
                    before["packs"][old_index].as_str().unwrap_or_default(),
                    profile(old),
                )
            },
        );
        let (old_effective, new_effective) = (effective_overrides(old), effective_overrides(row));
        for (field, kind) in [("variables", "variable"), ("overrides", "override")] {
            let (old_shared, old_local) = layered(old, field);
            let (new_shared, new_local) = layered(row, field);
            for (layer, was_map, now_map) in [
                (None, &old_shared, &new_shared),
                (Some("local"), &old_local, &new_local),
            ] {
                let names: std::collections::BTreeSet<&String> = [was_map, now_map]
                    .iter()
                    .filter_map(|m| m.as_object())
                    .flat_map(serde_json::Map::keys)
                    .collect();
                for name in names {
                    let (was, now) = (&was_map[name], &now_map[name]);
                    if was == now {
                        continue;
                    }
                    let change = match (was.is_null(), now.is_null()) {
                        (true, _) => "set",
                        (_, true) => "removed",
                        _ => "changed",
                    };
                    let mut entry = json!({"kind":kind,"change":change,"id":row["id"],"name":name,"before":was,"after":now});
                    if let Some(layer) = layer {
                        entry["layer"] = json!(layer);
                    }
                    if kind == "override" {
                        let parse = |v: &Value| {
                            serde_json::from_value::<crate::policy::Override>(v.clone()).ok()
                        };
                        entry["widens"] = json!(crate::policy::override_widens(
                            old_artifact,
                            artifact,
                            name,
                            old_profile,
                            selected_profile,
                            parse(&old_effective[name]).as_ref(),
                            parse(&new_effective[name]).as_ref()
                        ));
                        // Show the restriction being overridden even when the
                        // pack has no existing project assignment to display.
                        if previous.is_none()
                            && let Ok(Some(rule)) = crate::policy::inspect_pack_rule(artifact, name)
                        {
                            let profile = row["profile"].as_str().unwrap_or("recommended");
                            let selected = |decision: &Value| {
                                decision.get(profile).unwrap_or(decision).clone()
                            };
                            entry["profile_default"] = json!({
                                "decision":selected(&rule["decision"]),
                                "on_unmet":selected(&rule["on_unmet"]["decision"])
                            });
                        }
                    }
                    changes.push(entry);
                }
            }
        }
    }
    changes
}

fn rules(before: &Value, after: &Value) -> Vec<Value> {
    let parse = |source: &Value| {
        source
            .as_str()
            .and_then(|s| serde_saphyr::from_str::<Value>(s).ok())
            .and_then(|document| document["rules"].as_array().cloned())
            .unwrap_or_default()
    };
    let (before, after) = (parse(before), parse(after));
    let mut changes = Vec::new();
    for rule in &after {
        match before.iter().find(|old| old["id"] == rule["id"]) {
            None => changes.push(json!({"kind":"rule","change":"added","rule":rule})),
            Some(old) if old != rule => {
                changes.push(json!({"kind":"rule","change":"edited","rule":rule,"before":old}));
            }
            Some(_) => {}
        }
    }
    for old in before
        .iter()
        .filter(|old| !after.iter().any(|rule| rule["id"] == old["id"]))
    {
        changes.push(json!({"kind":"rule","change":"removed","rule":old}));
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_metadata_preserves_explicit_session_controls() {
        let candidate =
            |schema| json!({"config": json!({"schema_version":schema,"packs":[]}).to_string()});
        let changes = between(&json!({}), &candidate(1), &json!({}), &candidate(2));
        let migration = changes
            .as_array()
            .unwrap()
            .iter()
            .find(|change| change["kind"] == "policy_contract")
            .unwrap();
        assert_eq!(migration["session_modes_and_batch_grants_retired"], false);
        assert_eq!(
            migration["legacy_session_modes_and_argv_grants_retired"],
            true
        );
    }

    #[test]
    fn mcp_tool_review_shows_profile_changes_and_removals() {
        let source = json!({"capabilities":["mcp-tool-permissions-v1"],"mcp_integrations":{"images":{
            "permissions":{"image_edit":{"loose":"allow","recommended":"ask","strict":"deny"}}}}});
        let with_pack = json!({"packs":[source.to_string()]});
        let config = |profile| json!({"packs":[{"id":"acme/images","profile":profile}]});
        let recommended = config("recommended");
        let strict = config("strict");
        let changed = mcp_tool_changes(&with_pack, &recommended, &with_pack, &strict).unwrap();
        assert_eq!(changed["kind"], "mcp_tool_permissions");
        assert_eq!(
            changed["entries"][0],
            json!({"pack":"acme/images","integration":"images","tool":"image_edit","agents":"all","before":"ask","after":"deny"})
        );
        let removed = mcp_tool_changes(&with_pack, &strict, &Value::Null, &Value::Null).unwrap();
        assert_eq!(removed["entries"][0]["before"], "deny");
        assert!(removed["entries"][0]["after"].is_null());
        let mut retargeted = source;
        retargeted["mcp_integrations"]["images"]["fields"] =
            json!({"/command":{"exact":"acme-images"}});
        let retargeted = json!({"packs":[retargeted.to_string()]});
        let matching = mcp_tool_changes(&with_pack, &strict, &retargeted, &strict).unwrap();
        assert_eq!(matching["entries"][0]["matching_changed"], true);
        assert_eq!(matching["entries"][0]["after"], "deny");
    }

    #[test]
    fn moving_a_claude_only_declaration_to_every_agent_is_a_reviewed_change() {
        let legacy = json!({"capabilities":["claude-mcp-permissions-v1"],"mcp_integrations":{"images":{
            "agents":{"claude":{"permissions":{"image_edit":"allow"}}}}}});
        let neutral = json!({"capabilities":["mcp-tool-permissions-v1"],"mcp_integrations":{"images":{
            "permissions":{"image_edit":"allow"}}}});
        let config = json!({"packs":[{"id":"acme/images","profile":"recommended"}]});
        let before = json!({"packs":[legacy.to_string()]});
        let after = json!({"packs":[neutral.to_string()]});
        assert!(mcp_tool_changes(&before, &config, &before, &config).is_none());
        let widened = mcp_tool_changes(&before, &config, &after, &config).unwrap();
        assert_eq!(
            widened["entries"][0],
            json!({"pack":"acme/images","integration":"images","tool":"image_edit",
                "agents":"all","agents_before":"claude","before":"allow","after":"allow"})
        );
        let lines = mcp_tool_lines(&widened, |value| {
            value.as_str().unwrap_or_default().to_owned()
        });
        assert!(
            lines[1].contains("every agent instead of Claude Code"),
            "{lines:?}"
        );
    }

    #[test]
    fn override_composition_summary_preserves_unknown_and_witness_scope() {
        let candidate = json!({"config":json!({"schema_version":1,"packs":[{"id":"acme/tools","overrides":{"inspect":"allow"}}]}).to_string()});
        let incomplete = json!({"complete":false,"relation":"equivalent","coverage":"examples","incomplete_reason":"unsupported-semantic-domain","revision":"captured-comparison","expansion":{"request":{"executable":"acme","arguments":["status"]}}});
        let summary = override_permission_review(&candidate, &candidate, &incomplete).unwrap();
        assert_eq!(summary["scope"], "proposal");
        assert_eq!(summary["relation"], "unknown");
        assert!(summary["widens"].is_null());
        assert_eq!(summary["comparison_revision"], "captured-comparison");
        assert_eq!(summary["expansion_witness"], "/comparison/expansion");
        for (relation, widens) in [
            ("expansive", true),
            ("mixed", true),
            ("restrictive", false),
            ("equivalent", false),
        ] {
            let mut comparison = incomplete.clone();
            comparison["complete"] = json!(true);
            comparison["relation"] = json!(relation);
            assert_eq!(
                override_permission_review(&candidate, &candidate, &comparison).unwrap()["widens"],
                widens
            );
        }
    }

    fn row(id: &str, version: &str, profile: &str, direct: bool) -> Value {
        json!({"source_identity":"acme-source","id":id,"version":version,"profile":profile,"direct":direct,"digest":"0".repeat(64)})
    }

    #[test]
    fn local_mcp_change_records_omit_values_for_add_edit_and_remove() {
        let candidate = |profile: Option<&str>| {
            let mut candidate = json!({"config":"schema_version: 1\npacks: []\n"});
            if let Some(profile) = profile {
                candidate["local_config"] = json!(json!({"schema_version":1,"mcp":{"cloud":{
                    "transport":{"type":"stdio","command":"/acme/private/connector","args":["--profile",profile],"env":{"ACME_REGION":"acme-private-region"}},
                    "agents":{"claude":"personal_cloud"}}}}).to_string());
            }
            candidate
        };
        let empty = candidate(None);
        let before = candidate(Some("acme-personal-before"));
        let after = candidate(Some("acme-personal-after"));
        for (old, new) in [(&empty, &before), (&before, &after), (&after, &empty)] {
            let changes = between(&json!({}), old, &json!({}), new);
            assert_eq!(
                changes,
                json!([{"kind":"mcp","id":"cloud","layer":"local","change":"changed"}])
            );
        }
        assert_eq!(between(&json!({}), &after, &json!({}), &after), json!([]));
    }

    #[test]
    fn packs_rules_and_access_paths_report_each_kind_of_change() {
        let before_meta = json!({"installed":[row("acme/git","1.0.0","recommended",true),row("acme/old","1.0.0","loose",true)]});
        let after_meta = json!({"installed":[row("acme/git","1.1.0","strict",true),row("acme/new","2.0.0","recommended",false)]});
        let rule = |id: &str, reason: &str| json!({"id":id,"decision":"allow","reason":reason});
        let document = |rules: Vec<Value>| json!({"rules":rules}).to_string();
        let before = json!({"config":json!({"access_paths":{"read":["/srv/acme"]}}).to_string(),"rules":document(vec![rule("keep","Acme"),rule("edit","Old"),rule("drop","Acme")])});
        let after = json!({"config":json!({"access_paths":{"read":["/srv/other"]}}).to_string(),"rules":document(vec![rule("keep","Acme"),rule("edit","New"),rule("add","Acme")])});
        let changes = between(&before_meta, &before, &after_meta, &after);
        let summary: Vec<_> = changes
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                format!(
                    "{} {} {}",
                    c["kind"].as_str().unwrap(),
                    c["change"].as_str().unwrap(),
                    c["id"].as_str().or(c["rule"]["id"].as_str()).unwrap_or("")
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                "pack updated acme/git",
                "pack profile acme/git",
                "pack added acme/new",
                "pack removed acme/old",
                "rule edited edit",
                "rule added add",
                "rule removed drop",
                "access_paths changed ",
            ]
        );
        assert_eq!(changes[2]["dependency"], true);
        assert_eq!(changes[1]["from"], "recommended");
        assert_eq!(
            between(&before_meta, &before, &before_meta, &before),
            json!([])
        );
    }

    #[test]
    fn pinned_tracking_and_dependency_direct_switches_are_reported() {
        let mut pinned = row("acme/git", "1.0.0", "recommended", true);
        pinned["pinned"] = json!(true);
        let before = json!({"installed":[pinned, row("acme/lib","1.0.0","recommended",false)]});
        let after = json!({"installed":[row("acme/git","1.0.0","recommended",true), row("acme/lib","1.0.0","recommended",true)]});
        let candidate = json!({});
        let changes = between(&before, &candidate, &after, &candidate);
        let changes = changes.as_array().unwrap();
        assert_eq!(changes.len(), 2, "{changes:?}");
        assert_eq!(
            (
                &changes[0]["change"],
                &changes[0]["id"],
                &changes[0]["mode"],
                &changes[0]["from"]
            ),
            (
                &json!("mode"),
                &json!("acme/git"),
                &json!("tracking"),
                &json!("pinned")
            )
        );
        assert_eq!(
            (
                &changes[1]["change"],
                &changes[1]["id"],
                &changes[1]["role"],
                &changes[1]["from"]
            ),
            (
                &json!("role"),
                &json!("acme/lib"),
                &json!("direct"),
                &json!("dependency")
            )
        );
        let back = between(&after, &candidate, &before, &candidate);
        assert_eq!(back[0]["mode"], "pinned");
        assert_eq!(back[1]["role"], "dependency");
    }

    #[test]
    fn variable_values_and_overrides_report_changes_and_flag_widening() {
        let pack = json!({"schema_version":1,"kind":"pack","id":"acme/tools","version":"1.0.0","description":"Acme","license":"MIT","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["structured-rules-v1"],"rules":[
            {"id":"lint","decision":"deny","conditions":{}},
            {"id":"read","decision":"allow","conditions":{}}
        ]}).to_string();
        let candidate = |selection: Value| {
            let mut entry = json!({"id":"acme/tools","registry_identity":"acme"});
            for (key, value) in selection.as_object().unwrap() {
                entry[key] = value.clone();
            }
            json!({"config":json!({"packs":[entry]}).to_string(),"packs":[pack]})
        };
        let before =
            candidate(json!({"variables":{"tool":"make","stale":"x"},"overrides":{"read":"deny"}}));
        let after =
            candidate(json!({"variables":{"tool":"just","new":"y"},"overrides":{"lint":"ask"}}));
        let meta = json!({"installed":[]});
        let changes = between(&meta, &before, &meta, &after);
        let summary: Vec<_> = changes
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                format!(
                    "{} {} {} {}",
                    c["kind"].as_str().unwrap(),
                    c["change"].as_str().unwrap(),
                    c["name"].as_str().unwrap(),
                    c["widens"]
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                "variable set new null",
                "variable removed stale null",
                "variable changed tool null",
                "override set lint true",
                "override removed read true",
            ]
        );
        let narrowing = between(
            &meta,
            &after,
            &meta,
            &candidate(
                json!({"variables":{"tool":"just","new":"y"},"overrides":{"lint":"deny","read":"off"}}),
            ),
        );
        assert!(
            narrowing
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["widens"] == false),
            "{narrowing}"
        );
    }

    #[test]
    fn override_review_uses_selected_profiles_and_both_artifacts() {
        let pack = |decision: Value| {
            json!({
                "schema_version":1,"kind":"pack","id":"acme/tools","version":"1.0.0",
                "description":"Acme","license":"MIT","maintainers":["Acme"],
                "engines":{"shield":"*"},"capabilities":["structured-rules-v1"],
                "rules":[{"id":"inspect","decision":decision,"conditions":{}}]
            })
            .to_string()
        };
        let candidate = |profile: &str, overrides: Value, source: &str| {
            json!({
                "config":json!({"packs":[{
                    "id":"acme/tools","profile":profile,"overrides":overrides
                }]}).to_string(),"packs":[source]
            })
        };
        let source = pack(json!({"loose":"allow","recommended":"ask","strict":"deny"}));
        for (profile, widens) in [("loose", true), ("recommended", false), ("strict", false)] {
            let before = candidate(profile, json!({"inspect":"ask"}), &source);
            let after = candidate(profile, json!({}), &source);
            let changes = settings(&before, &after);
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0]["widens"], widens, "{changes:?}");
        }
        let before = candidate("recommended", json!({}), &pack(json!("deny")));
        let after = candidate(
            "recommended",
            json!({"inspect":"ask"}),
            &pack(json!("allow")),
        );
        assert_eq!(settings(&before, &after)[0]["widens"], true);
        let before = candidate("strict", json!({"inspect":"ask"}), &source);
        let after = candidate("loose", json!({}), &source);
        assert_eq!(settings(&before, &after)[0]["widens"], true);
        let mut gated: Value = serde_json::from_str(&source).unwrap();
        gated["preconditions"] = json!([{
            "id":"gate","conditions":{"domain":"argv","executable":"acme"},
            "requires_any":[{"arguments":{"kind":"exact","values":["inspect"]}}],
            "on_unmet":{"decision":{"loose":"ask","recommended":"ask","strict":"deny"}}
        }]);
        let gated = gated.to_string();
        let before = candidate("loose", json!({"gate":{"on_unmet":"deny"}}), &gated);
        let after = candidate("loose", json!({}), &gated);
        assert_eq!(settings(&before, &after)[0]["widens"], true);
        let before = candidate("recommended", json!({"inspect":"off"}), &source);
        let after = candidate("recommended", json!({"inspect":"allow"}), &source);
        assert_eq!(
            settings(&before, &after)[0]["widens"],
            true,
            "reactivation restores a ranked contribution"
        );
    }
}
