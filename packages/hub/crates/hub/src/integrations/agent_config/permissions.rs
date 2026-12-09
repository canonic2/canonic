//! Native tool permission projection. Resolution owns the layered intent;
//! this module checks what a host can express without broadening that intent.

use super::{
    Error, Result,
    model::{Decision, DefaultDecision},
    resolve::Server,
};
use crate::integrations::{
    agent_setup::agents,
    hosts::{Feature, Surface},
};
use serde_json::{Value, json};

pub(super) struct Rule {
    pub(super) decision: &'static str,
    pub(super) name: String,
}

pub(super) fn decision(server: &Server, tool: &str) -> Decision {
    server.permissions.tools.get(tool).map_or(
        match server.permissions.default.value {
            DefaultDecision::Ask => Decision::Ask,
            DefaultDecision::Allow => Decision::Allow,
            DefaultDecision::Deny => Decision::Deny,
        },
        |tool| tool.value,
    )
}

pub(super) fn project(
    server: &Server,
    host: &Surface,
    enabled: bool,
    entry: &mut Value,
) -> Result<Vec<Rule>> {
    let refuse = |reason: &str| {
        Error::CapabilityUnavailable(format!("{} on {}: {reason}", server.id, host.id))
    };
    let require = |feature, action: &str| {
        host.support(feature).reason().map_or(Ok(()), |reason| {
            Err(refuse(&format!("cannot {action}: {reason}")))
        })
    };
    let exposure = server.exposure.value.tools.as_ref();
    if let Some(tools) = exposure {
        require(Feature::ToolExposure, "limit tool exposure by exact name")?;
        entry["enabled_tools"] = json!(tools);
    }
    if !enabled {
        return Ok(Vec::new());
    }
    let default = server.permissions.default.value;
    let tools = &server.permissions.tools;
    if default == DefaultDecision::Deny {
        require(Feature::ToolDeny, "deny tools by default")?;
    } else if let Some((name, _)) = tools.iter().find(|(_, tool)| tool.value == Decision::Deny) {
        require(Feature::ToolDeny, &format!("deny tool {name}"))?;
    }
    if default == DefaultDecision::Allow || tools.values().any(|tool| tool.value == Decision::Allow)
    {
        require(Feature::ToolApproval, "approve tools without asking")?;
    }
    if tools.values().any(|tool| tool.value == Decision::Ask) {
        require(Feature::ToolApproval, "make an exact tool ask for approval")?;
    }
    match host.id {
        "claude" => claude(server, &refuse),
        "codex" => {
            codex(server, entry);
            Ok(Vec::new())
        }
        _ => Ok(Vec::new()),
    }
}

fn claude(server: &Server, refuse: &impl Fn(&str) -> Error) -> Result<Vec<Rule>> {
    let alias = server.alias("claude");
    let default = server.permissions.default.value;
    let tools = &server.permissions.tools;
    if default == DefaultDecision::Deny {
        return Err(refuse(
            "cannot deny all current and future tools exactly in Claude Code; deny tools by name",
        ));
    }
    let mut rules = Vec::new();
    if default == DefaultDecision::Allow {
        rules.push(Rule {
            decision: "allow",
            name: format!("mcp__{alias}"),
        });
    }
    for (name, tool) in tools {
        let decision = match tool.value {
            Decision::Allow if default == DefaultDecision::Allow => continue,
            Decision::Ask => "ask",
            Decision::Allow => "allow",
            Decision::Deny => "deny",
        };
        if !claude_name(name) {
            return Err(refuse(&format!(
                "tool {name} cannot be named exactly in a Claude Code permission rule"
            )));
        }
        rules.push(Rule {
            decision,
            name: agents::claude_rule(alias, name),
        });
    }
    if !rules.is_empty() && (!claude_name(alias) || alias.ends_with('_')) {
        return Err(refuse(&format!(
            "alias {alias} cannot be named exactly in a Claude Code permission rule; use a simple alias"
        )));
    }
    Ok(rules)
}

/// Claude uses `__` as a separator and normalizes punctuation in tool names.
fn claude_name(name: &str) -> bool {
    !name.contains("__")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn codex(server: &Server, entry: &mut Value) {
    let default = server.permissions.default.value;
    let tools = &server.permissions.tools;
    if default == DefaultDecision::Deny {
        entry["enabled_tools"] = json!(
            tools
                .iter()
                .filter(|(name, decision)| {
                    decision.value != Decision::Deny
                        && server
                            .exposure
                            .value
                            .tools
                            .as_ref()
                            .is_none_or(|names| names.contains(name))
                })
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        );
    }
    let denied: Vec<_> = tools
        .iter()
        .filter(|(_, tool)| tool.value == Decision::Deny)
        .map(|(name, _)| name)
        .collect();
    if !denied.is_empty() {
        entry["disabled_tools"] = json!(denied);
    }
    entry["default_tools_approval_mode"] = json!(if default == DefaultDecision::Allow {
        "approve"
    } else {
        "prompt"
    });
    let decisions: serde_json::Map<_, _> = tools
        .iter()
        .filter_map(|(name, tool)| {
            let mode = match tool.value {
                Decision::Ask => "prompt",
                Decision::Allow => "approve",
                Decision::Deny => return None,
            };
            Some((name.clone(), json!({"approval_mode": mode})))
        })
        .collect();
    if !decisions.is_empty() {
        entry["tools"] = Value::Object(decisions);
    }
}

/// The tool approval settings of a Codex server table: its default mode, its
/// deny list and each tool's `approval_mode`.
const CODEX_APPROVALS: [&str; 2] = ["default_tools_approval_mode", "disabled_tools"];

/// `entry` without its Codex tool approval settings, and those settings.
/// When Hub's own value for a server sets none of them, the ones in the file
/// belong to someone else, such as Shield.
pub(super) fn split_codex_approvals(entry: &Value) -> (Value, serde_json::Map<String, Value>) {
    let mut rest = entry.clone();
    let mut approvals = serde_json::Map::new();
    let Some(table) = rest.as_object_mut() else {
        return (rest, approvals);
    };
    for key in CODEX_APPROVALS {
        if let Some(value) = table.remove(key) {
            approvals.insert(key.into(), value);
        }
    }
    if let Some(Value::Object(tools)) = table.get_mut("tools") {
        let mut modes = serde_json::Map::new();
        tools.retain(|name, tool| {
            let Some(settings) = tool.as_object_mut() else {
                return true;
            };
            if let Some(mode) = settings.remove("approval_mode") {
                modes.insert(name.clone(), json!({"approval_mode": mode}));
            }
            !settings.is_empty()
        });
        if tools.is_empty() {
            table.remove("tools");
        }
        if !modes.is_empty() {
            approvals.insert("tools".into(), Value::Object(modes));
        }
    }
    (rest, approvals)
}

/// `entry` with `approvals` from [`split_codex_approvals`] added back.
pub(super) fn with_codex_approvals(
    entry: &Value,
    approvals: &serde_json::Map<String, Value>,
) -> Value {
    let mut value = entry.clone();
    for (key, approval) in approvals {
        if key == "tools" {
            for (tool, mode) in approval.as_object().into_iter().flatten() {
                value["tools"][tool]["approval_mode"] = mode["approval_mode"].clone();
            }
        } else {
            value[key] = approval.clone();
        }
    }
    value
}

/// Codex merges project and user tables. A missing exact tool mode can inherit
/// a user approval, while a project list can replace a user restriction.
pub(super) fn codex_inherited(server: &str, project: &Value, user: &Value) -> Result<Vec<String>> {
    let refuse = |reason: &str| {
        Error::CapabilityUnavailable(format!(
            "{server} on codex: {reason}. Reconcile the matching entry in Codex user settings before setup."
        ))
    };
    let exposed = project["enabled_tools"]
        .as_array()
        .or_else(|| user["enabled_tools"].as_array());
    let disabled = project["disabled_tools"]
        .as_array()
        .or_else(|| user["disabled_tools"].as_array());
    if let Some(tools) = user["tools"].as_object() {
        for (tool, setting) in tools {
            let named = |names: &[Value]| {
                names
                    .iter()
                    .any(|name| name.as_str() == Some(tool.as_str()))
            };
            if exposed.is_some_and(|names| !named(names))
                || disabled.is_some_and(|names| named(names))
            {
                continue;
            }
            let inherited = setting["approval_mode"].as_str();
            let exact = project["tools"][tool]["approval_mode"].as_str();
            if inherited.is_some_and(|mode| mode != "prompt")
                && exact.is_none()
                && project["default_tools_approval_mode"] == "prompt"
            {
                return Err(refuse(&format!(
                    "user settings can approve `{tool}` despite the project Ask default"
                )));
            }
            if inherited == Some("prompt") && exact == Some("approve") {
                return Err(refuse(&format!(
                    "project Allow would replace the user Ask rule for `{tool}`"
                )));
            }
        }
    }

    if let (Some(user), Some(project)) = (
        user["enabled_tools"].as_array(),
        project["enabled_tools"].as_array(),
    ) && project.iter().any(|name| !user.contains(name))
    {
        return Err(refuse(
            "the project exposure list would widen the user exposure list",
        ));
    }
    if let (Some(user), Some(project)) = (
        user["disabled_tools"].as_array(),
        project["disabled_tools"].as_array(),
    ) && user
        .iter()
        .any(|name| !project.contains(name) && exposed.is_none_or(|tools| tools.contains(name)))
    {
        return Err(refuse("the project deny list would replace a user denial"));
    }
    let restrictions = ["enabled_tools", "disabled_tools"]
        .into_iter()
        .any(|key| user[key].is_array() && project[key].is_null());
    Ok(if restrictions {
        vec![format!(
            "{server}: Codex also applies a tool restriction from user settings"
        )]
    } else {
        Vec::new()
    })
}
