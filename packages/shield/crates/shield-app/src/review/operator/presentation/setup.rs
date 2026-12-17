//! Human reviews of project initialization and agent integration plans: what
//! each agent gains or loses and each owned file's status, plus the receipts.
//! Shield only changes its own entries in these files, which the agent lines
//! name, so file contents are not repeated.
use super::label;
use serde_json::Value;
use std::fmt::Write;

/// The review for an initialization or integration operation, if `value` is one.
pub(super) fn review(value: &Value) -> Option<String> {
    let mut output = String::new();
    match value["operation"].as_str()? {
        "enable Shield" | "disable Shield" => {
            let _ = writeln!(
                output,
                "{} in {}\nCurrently {}.\n{}\n{}\n{}\n",
                label(&value["operation"]),
                label(&value["project"]),
                label(&value["before"]),
                label(&value["effect"]),
                label(&value["preserved"]),
                label(&value["restart"])
            );
            for file in value["files"].as_array().into_iter().flatten() {
                let _ = writeln!(
                    output,
                    "  {}: {}",
                    label(&file["path"]),
                    label(&file["change"])
                );
            }
            if value["codex_prefixes"]
                .as_array()
                .is_some_and(|prefixes| !prefixes.is_empty())
            {
                output.push_str(&super::policy::codex_prefixes(
                    &serde_json::json!({"added":value["codex_prefixes"]}),
                ));
            } else if value["after"] == "enabled"
                && value["files"]
                    .as_array()
                    .is_some_and(|files| !files.is_empty())
            {
                output.push_str(
                    "The restored Codex rules can run matching commands outside its sandbox.\n",
                );
            }
            if let Some(trust) = value["state_trust"].as_str() {
                let _ = writeln!(output, "{}", label(&Value::String(trust.into())));
            }
        }
        "initialize project" => {
            let _ = writeln!(
                output,
                "Initialize Shield in {}\n",
                label(&value["project"])
            );
            if let Some(packs) = value["packs"].as_array() {
                let _ = writeln!(output, "Shield starts with enforcement enabled.");
                for pack in packs {
                    let _ = writeln!(
                        output,
                        "  {} {} · {} profile",
                        label(&pack["id"]),
                        label(&pack["version"]),
                        label(&pack["profile"])
                    );
                }
            } else {
                policy(&mut output, value);
            }
            integrations(&mut output, &value["integration_setup"]);
        }
        "reconcile project" => {
            let _ = writeln!(
                output,
                "Reconcile Shield in {}\nActive policy {} is kept.\n",
                label(&value["project"]),
                super::short(&value["policy_revision"])
            );
            integrations(&mut output, &value["integration_setup"]);
        }
        "set up agent integrations" | "remove Shield integrations" | "keep integrations" => {
            integrations(&mut output, value);
        }
        "change protected file access" => {
            let _ = writeln!(output, "Change protected file access");
            access_lines(&mut output, &value["before"], &value["after"]);
            if value["after"]["agent_settings_change"] == "allow"
                && value["before"]["agent_settings_change"] != "allow"
            {
                let _ = writeln!(
                    output,
                    "  Agents will be able to remove Shield's hooks and turn protection off, or remove the host confirmation that MCP policy changes rely on."
                );
            }
            output.push('\n');
        }
        _ => return None,
    }
    Some(output)
}

/// Each protected file group's access, marking the ones that change.
fn access_lines(output: &mut String, before: &Value, after: &Value) {
    for (key, name) in [
        ("agent_settings_read", "Reading agent settings"),
        ("agent_settings_change", "Changing agent settings"),
    ] {
        let now = access_word(&after[key]);
        let was = access_word(&before[key]);
        if now == was {
            let _ = writeln!(output, "  {name:<30}{now}");
        } else {
            let _ = writeln!(output, "  {name:<30}{was} → {now}");
        }
    }
}

fn access_word(value: &Value) -> &'static str {
    match value.as_str() {
        Some("allow") => "allowed",
        Some("ask") => "asks first",
        _ => "denied",
    }
}

/// The receipt of `shield protection set`.
pub(super) fn protection(value: &Value) -> String {
    let mut output = String::from(if value["changed"] == true {
        "Protected file access updated.\n"
    } else {
        "Protected file access unchanged.\n"
    });
    let access = &value["path_access"];
    access_lines(&mut output, access, access);
    output
}

pub(super) fn policy(output: &mut String, value: &Value) {
    let _ = writeln!(output, "Policy");
    let config = crate::configuration::layers::merged(&value["policy"]).unwrap_or_default();
    let selections = &config["packs"];
    let packs = value["policy"]["packs"].as_array();
    if packs.is_none_or(Vec::is_empty) {
        let _ = writeln!(output, "  No permission packs");
    }
    for (index, bytes) in packs.into_iter().flatten().enumerate() {
        let Some(text) = bytes.as_str() else { continue };
        let pack = crate::policy::parse::<Value>(text).unwrap_or_default();
        let _ = writeln!(
            output,
            "  {} {} · {} profile · {} · digest {}",
            label(&pack["id"]),
            label(&pack["version"]),
            label(&selections[index]["profile"]),
            super::packs::rule_count(&pack),
            &crate::policy::fingerprint(text.as_bytes())[..12]
        );
        if pack["description"].is_string() {
            let _ = writeln!(output, "    {}", label(&pack["description"]));
        }
    }
    if packs.is_some_and(|packs| !packs.is_empty())
        && let Some(verification) = value["registry_verification"].as_str()
    {
        let _ = writeln!(output, "  Registry: {verification}");
    }
    if !config["access_paths"].is_null() {
        let _ = writeln!(
            output,
            "  Access paths: {}",
            super::policy::access_paths(&config["access_paths"])
        );
    }
    let rules = value["policy"]["rules"]
        .as_str()
        .and_then(|s| crate::policy::parse::<Value>(s).ok())
        .and_then(|document| document["rules"].as_array().cloned())
        .unwrap_or_default();
    for rule in &rules {
        let _ = writeln!(output, "  Rule {}", super::policy::rule(rule));
    }
    output.push('\n');
}

/// The receipt of `shield init`.
pub(super) fn initialized(value: &Value) -> String {
    let packs = value["installed_packs"]["packs"]
        .as_array()
        .map_or(0, Vec::len);
    let mut output = format!(
        "Shield is set up in {} with {}.\n",
        label(&value["project_root"]),
        super::plural(packs, "pack", "packs")
    );
    output.push_str(&connected(value));
    output
}

/// The receipt of `shield setup`.
pub(super) fn project_setup(value: &Value) -> String {
    if value["setup_status"] == "unchanged"
        && value["state"] == "configured"
        && value["next"].is_null()
        && value["summary"].is_null()
    {
        return "✓ Shield is configured.\n".into();
    }
    let outcome = match value["setup_status"].as_str() {
        Some("unchanged") if value["summary"].is_string() => "Shield setup made no changes",
        Some("unchanged") => "Shield setup is current",
        Some("initialized") => "Shield set up",
        Some("repaired") => "Restored Shield’s private Hub configuration",
        Some("resumed") => "Shield setup resumed",
        Some("cancelled") => "Shield setup cancelled",
        Some("configured") => "Shield integrations configured",
        Some("rules_published") => "Codex command rules published",
        _ => return configured(value),
    };
    let mut output = format!("{outcome}.\n");
    if value["summary"].is_string() {
        let _ = writeln!(output, "{}", label(&value["summary"]));
    }
    if let Some(next) = value["next_action"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        let _ = writeln!(output, "{}", label(&Value::String(next.into())));
    }
    output
}

/// The receipt of `shield mcp setup`.
pub(super) fn configured(value: &Value) -> String {
    connected(value)
}

/// Which agents are connected, and what the operator still has to do.
fn connected(value: &Value) -> String {
    let coverage = &value["coverage"];
    let targets = value["maintenance_scope"]["targets"].as_array();
    let selected =
        |id: &str| targets.is_none_or(|targets| targets.iter().any(|target| target == id));
    let agents: Vec<_> = coverage["installed_integrations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| selected(row["agent"].as_str().unwrap_or_default()))
        .map(|row| crate::agents::label(row["agent"].as_str().unwrap_or("an agent")))
        .collect();
    let mcp_only: Vec<_> = coverage["mcp_only_integrations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["owned"] == true && selected(row["agent"].as_str().unwrap_or_default()))
        .map(|row| crate::agents::label(row["agent"].as_str().unwrap_or("an agent")))
        .collect();
    let host = coverage["host_integration"]["agent"]
        .as_str()
        .and_then(crate::review::integrations::host_definition::find_receipt)
        .filter(|host| selected(host.id));
    let mut output = if agents.is_empty()
        && mcp_only.is_empty()
        && host.is_none()
        && targets.is_some()
    {
        "Selected agent integrations removed.\n".to_owned()
    } else if agents.is_empty() && mcp_only.is_empty() && host.is_none() {
        "No agent is connected. Connect one with shield mcp setup.\n".to_owned()
    } else if agents.is_empty() {
        String::new()
    } else {
        format!(
            "Connected {}. Restart it, trust this project and approve Shield's hooks and MCP server.\n",
            agents.join(" and ")
        )
    };
    if !mcp_only.is_empty() {
        let _ = writeln!(
            output,
            "Connected {} (MCP server only; no native hook enforcement). Restart it and approve Shield's MCP server.",
            mcp_only.join(" and ")
        );
    }
    if let Some(host) = host {
        output.push_str(host.next_step);
        output.push('\n');
    }
    if value["repair_needed"] == true || value.get("setup_error").is_some() {
        output.push_str("Something still needs repair: run shield doctor.\n");
    }
    output
}

fn integrations(output: &mut String, value: &Value) {
    let _ = writeln!(output, "Agent integrations");
    match value["operation"].as_str() {
        Some("keep integrations") | None => {
            let _ = writeln!(
                output,
                "  None selected. Set them up later with shield mcp setup.\n"
            );
            return;
        }
        Some("remove Shield integrations") => {
            let _ = writeln!(output, "  Remove Shield's hooks and MCP servers.");
        }
        _ => {}
    }
    if let Some(reason) = value["maintenance_scope"]["reason"].as_str() {
        let _ = writeln!(output, "  Broader review: {reason}");
    }
    for agent in value["agents"].as_array().into_iter().flatten() {
        agent_row(output, agent, &value["default_modes"]);
    }
    tool_permissions(output, value);
    super::admin::prefix_summary(output, value);
    for connection in value["connections"].as_array().into_iter().flatten() {
        let _ = writeln!(
            output,
            "  MCP {} → {} / {} · {} · {}\n    Settings: {}\n    Pack associations: {}",
            label(&connection["id"]),
            label(&connection["agent"]),
            label(&connection["alias"]),
            label(&connection["source"]),
            label(&connection["projection"]),
            label(&connection["settings"]),
            label(&connection["packs"])
        );
    }
    let _ = writeln!(output, "\n  Files");
    let width = value["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["path"].as_str())
        .map(str::len)
        .max()
        .unwrap_or(0);
    for file in value["files"].as_array().into_iter().flatten() {
        file_change(output, file, width);
    }
    if let Some(access) = value["private_definition_access"].as_str() {
        let _ = writeln!(output, "  {access}");
    }
    if value["adopt_existing_entries"] == true {
        let _ = writeln!(
            output,
            "  Shield entries already in these files are adopted as they are."
        );
    }
    let _ = writeln!(output, "  Other settings in these files are preserved.\n");
    if value["operation"] == "set up agent integrations" {
        let has_hooks = value["agents"]
            .as_array()
            .is_none_or(|rows| rows.is_empty() || rows.iter().any(|row| row["mcp_only"] != true));
        let next = if has_hooks {
            "After confirming, restart each agent, trust this project, review its hooks and approve the MCP server.\n"
        } else {
            "After confirming, restart each agent, trust this project and approve the MCP server.\n"
        };
        let _ = writeln!(output, "{next}");
    }
    host_steps(output, &value["host"]);
}

fn agent_row(output: &mut String, agent: &Value, default_modes: &Value) {
    if let Some(host) = agent["agent"]
        .as_str()
        .and_then(crate::review::integrations::host_definition::find_receipt)
    {
        host_row(output, host, agent, default_modes);
        return;
    }
    let hooks: Vec<_> = agent["hooks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(label)
        .collect();
    if agent["mcp_only"] == true {
        let _ = write!(
            output,
            "  {:<12}{} · MCP server {} (MCP only; no native hook enforcement)",
            crate::agents::label(agent["agent"].as_str().unwrap_or("Agent")),
            label(&agent["change"]),
            label(&agent["mcp_server"])
        );
    } else {
        let _ = write!(
            output,
            "  {:<12}{} · hooks {} · MCP server {}",
            crate::agents::label(agent["agent"].as_str().unwrap_or("Agent")),
            label(&agent["change"]),
            hooks.join(", "),
            label(&agent["mcp_server"])
        );
    }
    if let Some(setting) = agent["agent"]
        .as_str()
        .and_then(|id| default_modes.get(id))
        .filter(|setting| !setting["after"].is_null())
    {
        output.push_str(&mode_change(setting));
    }
    output.push('\n');
    if agent["mcp_ownership"] == "external" {
        output.push_str("    Preserve the external MCP entry unchanged; Shield checks it but never rewrites or removes it.\n");
    }
}

/// The publisher line: its change and the default modes it carries for its agents.
fn host_row(
    output: &mut String,
    host: &crate::review::integrations::host_definition::Host,
    agent: &Value,
    modes: &Value,
) {
    if host == &crate::review::integrations::host_definition::BOX {
        let _ = writeln!(
            output,
            "  {:<12}{} · retired publisher definition",
            host.label,
            label(&agent["change"])
        );
        return;
    }
    let _ = write!(
        output,
        "  {:<12}{} · Shield MCP server, tool approvals and hooks for {} to publish",
        host.label,
        label(&agent["change"]),
        host.label,
    );
    if agent["change"] != "removed" {
        for (id, setting) in modes.as_object().into_iter().flatten() {
            if !setting["after"].is_null() {
                let _ = write!(
                    output,
                    " ({}{})",
                    crate::agents::label(id),
                    mode_change(setting)
                );
            }
        }
    }
    output.push('\n');
}

/// What Hub still has to do with the definition, and how the direct
/// installations relate to the entries it publishes.
fn host_steps(output: &mut String, value: &Value) {
    let Some(host) = value["agent"]
        .as_str()
        .and_then(crate::review::integrations::host_definition::find)
    else {
        return;
    };
    let name = host.label;
    let adopt = "hub setup --adopt";
    let _ = writeln!(
        output,
        "Then run {} so {name} publishes Shield to the agents each developer chose.",
        host.publish
    );
    let handed: Vec<_> = value["handed_over"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(crate::agents::label)
        .collect();
    if !handed.is_empty() {
        let _ = writeln!(
            output,
            "Shield hands {} over to {name}: it stops managing those installations and leaves their hooks, MCP entries and settings in place. Run {adopt} so {name} takes them over.",
            handed.join(" and ")
        );
    }
    if value["direct_installations"] == true {
        let _ = writeln!(
            output,
            "Shield's direct agent installations stay as they are. {name} adopts identical existing entries with {adopt}; removing a direct installation afterwards with shield mcp setup --remove also deletes the entries {name} then uses."
        );
    }
    output.push('\n');
}

/// Scope the selected Shield tool approvals independently of third-party servers.
fn tool_permissions(output: &mut String, value: &Value) {
    if !value["binary"].is_null() && value["operation"] == "set up agent integrations" {
        let _ = writeln!(
            output,
            "  Hooks and MCP run {} for this project.",
            label(&value["binary"])
        );
        let names = |key: &str| -> Vec<&str> {
            value["tool_approvals"][key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect()
        };
        let (approved, ask) = (names("approved"), names("ask"));
        let _ = writeln!(
            output,
            "  {} of {} Shield MCP tools run without asking; ask each time: {}.",
            approved.len(),
            approved.len() + ask.len(),
            if ask.is_empty() {
                "none".to_owned()
            } else {
                ask.join(", ")
            }
        );
        let _ = writeln!(output, "  Policy changes still require your confirmation.");
        let selected = |id: &str| {
            value["agents"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|agent| agent["agent"] == id)
        };
        let _ = writeln!(
            output,
            "  Agents can read/write their skill folders and system temporary folders.{}{} Session files use each agent's supported mappings.",
            if selected("claude") {
                " Claude can also read/write its memory folder for this project."
            } else {
                ""
            },
            if selected("codex") {
                " Codex can also read its installed plugin files."
            } else {
                ""
            },
        );
    }
}

/// An agent's default mode in words: what happens to an Ask its host cannot
/// put to the person.
pub(super) fn default_mode(mode: &Value) -> &'static str {
    match mode.as_str() {
        Some("allow-asks") => "allow-asks (Asks run without a prompt)",
        _ => "deny-asks (Asks are refused)",
    }
}

fn mode_change(value: &Value) -> String {
    let after = &value["after"];
    let mut text = format!(" · default mode {}", default_mode(after));
    if !value["before"].is_null() && value["before"] != *after {
        let _ = write!(text, " (was: {})", default_mode(&value["before"]));
    }
    text
}

fn file_change(output: &mut String, file: &Value, width: usize) {
    let (before, after) = (file["before"].as_str(), file["after"].as_str());
    let status = match (before, after) {
        (None, None) => return,
        (Some(b), Some(a)) if b == a => "unchanged",
        (None, Some(_)) => "created",
        (Some(_), None) => "removed",
        (Some(_), Some(_)) => "updated",
    };
    let path = file["path"].as_str().unwrap_or_default();
    let publisher = crate::review::integrations::host_definition::owning(path).map(|host| {
        if path == host.path {
            format!("{} MCP definition", host.label)
        } else {
            format!("{} local Shield path", host.label)
        }
    });
    let holds = publisher
        .or_else(|| {
            crate::agents::ADAPTERS.iter().find_map(|a| {
                let spec = a.spec();
                if path == spec.hooks_path {
                    Some(format!("{} hooks", spec.label))
                } else if spec.mcp_path.unwrap_or(".mcp.json") == path {
                    Some(format!("{} MCP server", spec.label))
                } else if spec.prefix_rules_path == Some(path) {
                    Some(format!("{} prefix rules", spec.label))
                } else {
                    None
                }
            })
        })
        .or_else(|| crate::review::integrations::mcp_surfaces::describe_path(path))
        .unwrap_or_default();
    let _ = writeln!(
        output,
        "    {:<width$}  {status:<9}  {holds}",
        label(&file["path"])
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn broader_integration_review_explains_the_shared_change() {
        let plan = json!({"operation":"set up agent integrations",
            "maintenance_scope":{"targets":["claude","codex"],"reason":"The shared Shield tool approvals changed."},
            "agents":[{"agent":"claude","change":"updated","hooks":[]},{"agent":"codex","change":"updated","hooks":[]}],
            "files":[]});
        let shown = review(&plan).unwrap();
        assert!(shown.contains("Broader review: The shared Shield tool approvals changed."));
        assert!(shown.contains("Claude Code") && shown.contains("Codex"));
    }

    #[test]
    fn configured_receipt_scopes_restart_instructions() {
        let mut receipt = json!({"maintenance_scope":{"targets":["claude"]},
            "coverage":{"installed_integrations":[{"agent":"claude"},{"agent":"codex"}],"host_integration":{"agent":"hub","status":"installed"}}});
        let shown = configured(&receipt);
        assert!(shown.contains("Connected Claude Code"));
        assert!(!shown.contains("Codex") && !shown.contains("hub setup"));
        receipt["coverage"]["installed_integrations"] = json!([{"agent":"codex"}]);
        let shown = configured(&receipt);
        assert!(shown.contains("Selected agent integrations removed."));
        assert!(!shown.contains("No agent is connected") && !shown.contains("Codex"));
    }

    #[test]
    fn integration_reviews_summarize_agents_and_list_each_file_once() {
        let plan = json!({"operation":"set up agent integrations","binary":"/usr/local/bin/shield",
        "agents":[{"agent":"codex","change":"added","hooks":["PostToolUse","PreToolUse"],"mcp_server":"shield"}],
        "default_modes":{"codex":{"before":"deny-asks","after":"allow-asks"}},
        "adopt_existing_entries":false,
        "files":[
            {"path":".mcp.json","before":"{}\n","after":"{}\n"},
            {"path":".codex/config.toml","before":"model = \"acme\"\n","after":"model = \"acme\"\n\n[mcp_servers.shield]\ncommand = \"shield\"\n"},
            {"path":".codex/hooks.json","before":null,"after":"{\n  \"hooks\": {}\n}\n"},
        ]});
        let text = review(&plan).expect("integration review");
        assert!(text.contains("Codex       added · hooks PostToolUse, PreToolUse · MCP server shield · default mode allow-asks (Asks run without a prompt) (was: deny-asks (Asks are refused))"), "{text}");
        assert!(
            text.contains(
                "    .mcp.json           unchanged  Claude Code MCP server\n    .codex/config.toml  updated    Codex MCP server\n    .codex/hooks.json   created    Codex hooks\n  Other settings"
            ),
            "{text}"
        );
        // File contents are never repeated; the agent line names what changes.
        assert!(
            !text.contains("model = ") && !text.contains("mcp_servers"),
            "{text}"
        );
        assert!(text.contains("restart each agent"), "{text}");
    }

    #[test]
    fn host_reviews_and_receipts_name_the_host_publication_step() {
        let (id, label, publish) = ("hub", "Hub", "hub setup");
        let path = format!(".{id}/mcp/shield.yml");
        let plan = json!({"operation":"set up agent integrations","binary":"/opt/acme/shield",
        "agents":[{"agent":id,"change":"added","mcp_server":"shield"}],
        "host":{"agent":id,"publish":publish,"direct_installations":false},
        "files":[{"path":".mcp.json","before":null,"after":""},
            {"path":path,"before":null,"after":"schema_version: 1\n"}]});
        let text = review(&plan).expect("integration review");
        assert!(
            text.contains(&format!("{label:<12}added · Shield MCP server")),
            "{text}"
        );
        assert!(
            text.contains(&format!("{path}  created    {label} MCP definition")),
            "{text}"
        );
        assert!(
            text.contains(&format!("Then run {publish} so {label} publishes")),
            "{text}"
        );
        assert!(!text.contains("--adopt"), "{text}");
        let receipt = configured(&json!({"coverage":{"installed_integrations":[],
            "host_integration":{"agent":id,"status":"installed"}}}));
        assert!(!receipt.contains("No agent is connected"), "{receipt}");
        assert!(
            receipt.contains(&format!("Run {publish} so {label}")),
            "{receipt}"
        );
    }

    #[test]
    fn skipped_integrations_point_to_later_setup() {
        let text = review(&json!({"operation":"keep integrations"})).expect("review");
        assert!(text.contains("None selected. Set them up later with shield mcp setup."));
    }
}
