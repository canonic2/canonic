//! Translate resolved tool exposure and approval decisions into native settings.
pub use crate::codex::ToolDecision as Decision;
use crate::hosts::{Feature, Surface};
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub struct Policy<'a> {
    pub alias: &'a str,
    pub exposure: Option<&'a [String]>,
    pub default: Decision,
    pub tools: BTreeMap<&'a str, Decision>,
}

pub struct Rule {
    pub decision: &'static str,
    pub name: String,
}

/// Apply to a fresh server entry. Discard it on error. Returned rules go in
/// the corresponding native permission lists, independent of the entry.
///
/// # Errors
/// Returns an error if the entry is malformed or the host cannot enforce the requested decisions.
pub fn project(
    server: &Policy<'_>,
    host: &Surface,
    enabled: bool,
    entry: &mut Value,
) -> Result<Vec<Rule>, String> {
    if !entry.is_object() {
        return Err("expected a native MCP server object".into());
    }
    let refuse = |reason: &str| reason.to_owned();
    let require = |feature, action: &str| {
        host.support(feature).reason().map_or(Ok(()), |reason| {
            Err(refuse(&format!("cannot {action}: {reason}")))
        })
    };
    let exposure = server.exposure;
    if let Some(tools) = exposure {
        require(Feature::ToolExposure, "limit tool exposure by exact name")?;
        entry["enabled_tools"] = json!(tools);
    }
    if !enabled {
        return Ok(Vec::new());
    }
    let default = server.default;
    let tools = &server.tools;
    if default == Decision::Deny {
        require(Feature::ToolDeny, "deny tools by default")?;
    } else if let Some((name, _)) = tools.iter().find(|(_, tool)| **tool == Decision::Deny) {
        require(Feature::ToolDeny, &format!("deny tool {name}"))?;
    }
    if default == Decision::Allow || tools.values().any(|tool| *tool == Decision::Allow) {
        require(Feature::ToolApproval, "approve tools without asking")?;
    }
    if tools.values().any(|tool| *tool == Decision::Ask) {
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

fn claude(server: &Policy<'_>, refuse: &impl Fn(&str) -> String) -> Result<Vec<Rule>, String> {
    let alias = server.alias;
    let default = server.default;
    let tools = &server.tools;
    if default == Decision::Deny {
        return Err(refuse(
            "cannot deny all current and future tools exactly in Claude Code; deny tools by name",
        ));
    }
    let mut rules = Vec::new();
    if default == Decision::Allow {
        rules.push(Rule {
            decision: "allow",
            name: format!("mcp__{alias}"),
        });
    }
    for (name, tool) in tools {
        let decision = match tool {
            Decision::Allow if default == Decision::Allow => continue,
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
            name: crate::claude_rule(alias, name),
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
    !name.is_empty()
        && !name.contains("__")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn codex(server: &Policy<'_>, entry: &mut Value) {
    let default = server.default;
    let tools = &server.tools;
    if default == Decision::Deny {
        entry["enabled_tools"] = json!(
            tools
                .iter()
                .filter(|(name, decision)| {
                    **decision != Decision::Deny
                        && server
                            .exposure
                            .is_none_or(|names| names.iter().any(|item| item == **name))
                })
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        );
    }
    let denied: Vec<_> = tools
        .iter()
        .filter(|(_, tool)| **tool == Decision::Deny)
        .map(|(name, _)| name)
        .collect();
    if !denied.is_empty() {
        entry["disabled_tools"] = json!(denied);
    }
    entry["default_tools_approval_mode"] = json!(if default == Decision::Allow {
        "approve"
    } else {
        "prompt"
    });
    let decisions: serde_json::Map<_, _> = tools
        .iter()
        .filter_map(|(name, tool)| {
            let mode = match tool {
                Decision::Ask => "prompt",
                Decision::Allow => "approve",
                Decision::Deny => return None,
            };
            Some(((*name).to_owned(), json!({"approval_mode": mode})))
        })
        .collect();
    if !decisions.is_empty() {
        entry["tools"] = Value::Object(decisions);
    }
}

/// Codex merges project and user tables. A missing exact tool mode can inherit
/// a user approval, while a project list can replace a user restriction.
///
/// # Errors
/// Returns an error when merging the tables could bypass a user or project restriction.
pub fn codex_inherited(server: &str, project: &Value, user: &Value) -> Result<Vec<String>, String> {
    let refuse = |reason: &str| {
        format!(
            "{server} on codex: {reason}. Reconcile the matching entry in Codex user settings before setup."
        )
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosts::get;
    #[test]
    fn default_denial_intersects_exact_grants_with_exposure() {
        let exposed = ["read".into(), "write".into()];
        let policy = Policy {
            alias: "acme",
            default: Decision::Deny,
            exposure: Some(&exposed),
            tools: BTreeMap::from([
                ("read", Decision::Ask),
                ("write", Decision::Deny),
                ("hidden", Decision::Allow),
            ]),
        };
        let mut entry = json!({"command":"acme"});
        project(&policy, get("codex").expect("host"), true, &mut entry).expect("supported");
        assert_eq!(entry["enabled_tools"], json!(["read"]));
        assert_eq!(entry["disabled_tools"], json!(["write"]));
        assert_eq!(entry["tools"]["read"]["approval_mode"], "prompt");
        assert!(codex_inherited("acme", &entry, &json!({"enabled_tools":["other"]})).is_err());
        assert!(project(&policy, get("claude").expect("host"), true, &mut json!({})).is_err());
    }
}
