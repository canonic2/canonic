//! Codex stores exact tool decisions in the MCP entry.
mod review;
pub use review::{
    CodexDecisionChange, codex_adds_approval, codex_decision_change, codex_permission_change,
};

use crate::permissions::{Decision, Policy};
use serde_json::{Value, json};

pub(super) fn project(server: &Policy<'_>, enabled: bool, entry: &mut Value) {
    if let Some(exposure) = server.exposure {
        entry["enabled_tools"] = json!(exposure);
    }
    if !enabled {
        return;
    }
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
