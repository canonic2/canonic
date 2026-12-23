//! Review metadata and human-readable reports for the same plan.
use super::{
    Kind, Plan,
    claude::{records_enabled_mcpjson_server, setting_rules},
    hooks,
    servers::server_entry,
};
use crate::{Scope, agents};
use serde_json::{Value, json};

impl Plan {
    /// Review metadata excludes unrelated configuration and credentials.
    #[must_use]
    pub fn review(&self) -> Value {
        let tool_approvals = self.approval_report();
        json!({"product":self.context.product,"scope":self.scope,"root":self.context.root,
            "operation":if self.remove {"remove"} else {"install or repair"},
            "confirmation_required":self.requires_confirmation(),
            "other_scopes":self.other_scopes,
            "version_requirements":self.version_requirements,
            "tool_approvals":tool_approvals,
            "registrations":self.changes.iter().map(|c| {
                let mut row = json!({"agents":c.agents,"path":c.path,
                "change":if c.before == c.after {"unchanged"} else if self.remove {"remove"} else {"write"},
                "pending_recovery":c.record.pending,
                "format_note":if c.path.extension().is_some_and(|e| e == "yaml") {Some("YAML is rewritten as equivalent JSON; comments and formatting are not retained")} else {None}});
                match c.kind {
                    Kind::Server => {
                        row["entry"] = json!(server_entry(c.record.desired.as_ref()));
                        if let Some(hook) = hooks::settings_hook(c.record.desired.as_ref()) {
                            row["prompt_hook"] = json!(hook);
                        }
                    }
                    Kind::Approvals => {
                        row["permission_rules"] = json!(setting_rules(c.record.desired.as_ref()));
                        row["prompt_hook"] = json!(hooks::settings_hook(c.record.desired.as_ref()));
                        if c.record
                            .desired
                            .as_ref()
                            .is_some_and(records_enabled_mcpjson_server)
                        {
                            row["enabled_mcpjson_server"] = json!(true);
                        }
                    }
                    Kind::PromptHook => row["prompt_hook"] = json!(c.record.desired),
                    Kind::Definition => {
                        row["definition"] = json!(c.after);
                        row["entry"] = json!(c.launch);
                        if c.after.is_some() {
                            row["prompt_hook"] = json!(self.context.prompt_hook);
                        }
                    }
                }
                row
            }).collect::<Vec<_>>(),
            "launch_note":(self.scope == Scope::Project && !self.remove).then(|| format!(
                "Project files name {} for PATH lookup so they can be shared; agents must find it on PATH (installed at {})",
                self.context.product, self.context.program.display())),
            "host_action":"Trust/reload the agent and inspect its MCP server list; a file write does not establish a live connection"})
    }

    fn approval_report(&self) -> Option<Value> {
        if self.remove {
            return None;
        }
        let approved = self.approvals.values().next()?;
        let same = self.approvals.values().all(|value| value == approved);
        // Other permission rules only exist for Claude Code.
        let report = |agents: Vec<&String>, approved: &[String]| {
            let (kept, rules): (&[String], &[String]) = if agents.iter().any(|id| *id == "claude") {
                (&self.kept_by_other_rules, &self.other_rules)
            } else {
                (&[], &[])
            };
            json!({"agents":agents,"approved":approved,
                "ask":self.context.tools.iter().filter(|t| !approved.contains(&t.name) && !kept.contains(&t.name)).map(|t| &t.name).collect::<Vec<_>>(),
                "approved_by_other_rules":kept,"other_rules":rules})
        };
        if same && (self.approvals.len() == 1 || self.kept_by_other_rules.is_empty()) {
            return Some(report(self.approvals.keys().collect(), approved));
        }
        let per_agent: Vec<_> = self
            .approvals
            .iter()
            .map(|(id, approved)| report(vec![id], approved))
            .collect();
        let mut value = per_agent.first()?.clone();
        value["per_agent"] = Value::Array(per_agent);
        Some(value)
    }
}

/// A concise human report over the same metadata exposed to JSON callers.
#[must_use]
pub fn human(value: &Value) -> String {
    if value["cancelled_by_user"] == true {
        return "Setup cancelled".into();
    }
    if value["applied"] == true
        && value["status"] == "unchanged"
        && value["operation"] == "install or repair"
        && value["version_requirements"]
            .as_array()
            .is_some_and(Vec::is_empty)
        && value["other_scopes"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|row| row["status"] == "no registration"))
    {
        return "Agent registration unchanged.".into();
    }
    let mut lines = vec![format!(
        "{} MCP setup · {} · {} scope",
        value["product"].as_str().unwrap_or(""),
        value["operation"].as_str().unwrap_or(""),
        value["scope"].as_str().unwrap_or("")
    )];
    if let Some(note) = value["launch_note"].as_str() {
        lines.push(format!("  {note}"));
    }
    for requirement in value["version_requirements"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(format!("  {requirement}"));
    }
    let scope = if value["scope"] == "user" {
        Scope::User
    } else {
        Scope::Project
    };
    for row in value["registrations"].as_array().into_iter().flatten() {
        registration_lines(row, scope, &mut lines);
    }
    approval_lines(&value["tool_approvals"], &mut lines);
    for row in value["other_scopes"].as_array().into_iter().flatten() {
        if row["status"] != "no registration" {
            lines.push(format!(
                "  Other scope {}: {} ({})",
                row["agent"].as_str().unwrap_or(""),
                row["path"].as_str().unwrap_or(""),
                row["status"].as_str().unwrap_or("")
            ));
        }
    }
    if value["applied"] == true {
        lines.push(
            "Configuration verified. Trust/reload your agent and check its MCP server list.".into(),
        );
    }
    lines
        .join("\n")
        .chars()
        .flat_map(|c| {
            if c.is_control() && c != '\n' {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

/// A short review for a confirmation form or terminal. `human` carries detail.
#[must_use]
pub fn summary(value: &Value) -> String {
    use std::fmt::Write as _;
    let label = |value: &Value| -> String {
        value
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(256)
            .map(|ch| if ch.is_control() { '�' } else { ch })
            .collect()
    };
    let names = |value: &Value| {
        value
            .as_array()
            .into_iter()
            .flatten()
            .map(label)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = format!(
        "{} MCP setup · {} · {} scope at {}.\n",
        label(&value["product"]),
        label(&value["operation"]),
        label(&value["scope"]),
        label(&value["root"])
    );
    for row in value["registrations"].as_array().into_iter().flatten() {
        let agents = names(&row["agents"]);
        let change = if row["pending_recovery"] == true {
            "resume".into()
        } else {
            label(&row["change"])
        };
        let _ = writeln!(out, "  {agents}: {change} {}", label(&row["path"]));
        if row["change"] == "write" || row["pending_recovery"] == true {
            if let Some(launch) = launch_line(&row["entry"]) {
                let _ = writeln!(out, "    {launch}");
            }
            let event = hooks::event_label(row["agents"].as_array().map_or(&[], Vec::as_slice));
            for command in prompt_hook_commands(row) {
                let _ = writeln!(out, "    {event}: {command:?}");
            }
        }
        if row["format_note"].is_string() && row["change"] == "write" {
            let _ = writeln!(out, "    {}", label(&row["format_note"]));
        }
    }
    let approvals = &value["tool_approvals"];
    let groups = approvals["per_agent"]
        .as_array()
        .map_or(std::slice::from_ref(approvals), Vec::as_slice);
    for group in groups.iter().filter(|group| group.is_object()) {
        let count = |key: &str| group[key].as_array().map_or(0, Vec::len);
        let agents = names(&group["agents"]);
        let _ = writeln!(
            out,
            "Tools for {agents}: {} approved by setup, {} ask each time, {} allowed by other rules.",
            count("approved"),
            count("ask"),
            count("approved_by_other_rules")
        );
        for (key, label) in [
            ("approved", "Approved by setup"),
            ("approved_by_other_rules", "Allowed by other rules"),
        ] {
            if let Some(tools) = group[key].as_array().filter(|tools| !tools.is_empty()) {
                let tools = tools
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|tool| format!("{tool:?}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let _ = writeln!(out, "  {label}: {tools}");
            }
        }
    }
    let others = value["other_scopes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["status"] != "no registration")
        .count();
    if others > 0 {
        let _ = writeln!(out, "Other scope diagnostics: {others}.");
    }
    out
}

/// One registration's path, change, launch command and notes.
fn registration_lines(row: &Value, scope: Scope, lines: &mut Vec<String>) {
    lines.push(format!(
        "  {}: {} {}",
        row["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        row["change"].as_str().unwrap_or(""),
        row["path"].as_str().unwrap_or("")
    ));
    let event = hooks::event_label(row["agents"].as_array().map_or(&[], Vec::as_slice));
    for command in prompt_hook_commands(row) {
        lines.push(format!("    {event}: {command:?}"));
    }
    let entry = &row["entry"];
    if let Some(launch) = launch_line(entry) {
        lines.push(format!("    {launch}"));
    }
    if let Some(directory) = entry["cwd"].as_str() {
        lines.push(format!("    Folder: {directory}"));
    }
    if row["definition"].is_string()
        && let Some(host) = row["agents"][0].as_str().and_then(agents::config_host)
    {
        lines.push(format!("    {}", host.publish(scope)));
    }
    if let Some(rules) = row["permission_rules"].as_array() {
        lines.push(format!(
            "    Permission rules added by setup: {}",
            rules.len()
        ));
    }
    if let Some(note) = row["format_note"].as_str() {
        lines.push(format!("    {note}"));
    }
}

fn prompt_hook_commands(row: &Value) -> Vec<&str> {
    if let Some(items) = row["prompt_hook"]["hooks"].as_array() {
        items
            .iter()
            .filter_map(|hook| hook["command"].as_str())
            .collect()
    } else if let Some(items) = row["prompt_hook"].as_array() {
        items
            .iter()
            .filter_map(|hook| hook["command"].as_str())
            .collect()
    } else {
        Vec::new()
    }
}

fn launch_line(entry: &Value) -> Option<String> {
    let argv: Vec<_> = if let Some(command) = entry["command"].as_array() {
        command.iter().filter_map(Value::as_str).collect()
    } else {
        let program = entry["command"]
            .as_str()
            .or_else(|| entry["cmd"].as_str())?;
        std::iter::once(program)
            .chain(
                entry["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            )
            .collect()
    };
    (!argv.is_empty()).then(|| {
        format!(
            "Launch: {}",
            argv.iter()
                .map(|arg| format!("{arg:?}"))
                .collect::<Vec<_>>()
                .join(" ")
        )
    })
}

/// Which tools run without asking, for the agents setup writes approvals to.
fn approval_lines(approvals: &Value, lines: &mut Vec<String>) {
    if let Some(per_agent) = approvals["per_agent"].as_array() {
        for approval in per_agent {
            approval_lines(approval, lines);
        }
        return;
    }
    if approvals["agents"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        let names = |key: &str| -> Vec<&str> {
            approvals[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect()
        };
        let (approved, ask) = (names("approved"), names("ask"));
        lines.push(format!(
            "  Tool permissions ({}): {} of {} tools run without asking",
            names("agents").join(", "),
            approved.len(),
            approved.len() + ask.len()
        ));
        lines.push(format!(
            "    Ask each time: {}",
            if ask.is_empty() {
                "none".to_owned()
            } else {
                ask.join(", ")
            }
        ));
        let kept = names("approved_by_other_rules");
        if !kept.is_empty() {
            lines.push(format!(
                "    Still run without asking in Claude Code, through rules setup did not write ({}): {}",
                names("other_rules").join(", "),
                kept.join(", ")
            ));
        }
    }
}
