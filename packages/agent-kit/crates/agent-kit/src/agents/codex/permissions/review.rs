//! Review native Codex approval and exposure changes before publication.
use crate::permissions::Decision;
use serde_json::Value;
use std::collections::BTreeSet;

/// An explicit approval added to a native entry or one of its tool tables.
#[must_use]
pub fn codex_adds_approval(before: Option<&Value>, after: &Value) -> bool {
    let Some(fields) = after.as_object() else {
        return false;
    };
    fields.iter().any(|(key, value)| {
        let previous = before.and_then(|before| before.get(key));
        (matches!(
            key.as_str(),
            "approval_mode" | "default_tools_approval_mode"
        ) && value == "approve"
            && previous != Some(value))
            || codex_adds_approval(previous, value)
    })
}

/// Removing an exposure or deny list can make tools callable again. Removing
/// an exact prompt can also expose the server's existing allow default.
#[must_use]
pub fn codex_permission_change(before: Option<&Value>, after: &Value) -> bool {
    if codex_adds_approval(before, after) {
        return true;
    }
    for field in ["enabled_tools", "disabled_tools"] {
        if before.and_then(|value| value.get(field)) != after.get(field) {
            return true;
        }
    }
    after["default_tools_approval_mode"] == "approve"
        && before
            .and_then(|value| value.get("tools"))
            .and_then(Value::as_object)
            .is_some_and(|tools| {
                tools.iter().any(|(name, previous)| {
                    previous["approval_mode"] == "prompt"
                        && after["tools"][name.as_str()]["approval_mode"] != "prompt"
                })
            })
}

/// First changed tool decision in name order, or a change to the default.
/// Hidden tools and unknown modes have no named decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodexDecisionChange<'a> {
    pub tool: Option<&'a str>,
    pub before: Option<Decision>,
    pub after: Option<Decision>,
}

fn codex_mode(value: &Value) -> Option<Decision> {
    match value.as_str()? {
        "prompt" => Some(Decision::Ask),
        "approve" => Some(Decision::Allow),
        _ => None,
    }
}

/// Whether `list` in a Codex entry names `tool`.
fn codex_lists(value: &Value, list: &str, tool: &str) -> bool {
    value[list]
        .as_array()
        .is_some_and(|names| names.iter().any(|name| name.as_str() == Some(tool)))
}

/// A Codex tool's decision as projected in a server entry: a denied
/// tool is listed in `disabled_tools` and has no mode of its own; a tool
/// left out of `enabled_tools` may be denied by default or only hidden, so
/// it has no nameable mode; otherwise its own mode, or the default.
fn codex_tool_mode(value: Option<&Value>, tool: &str) -> Option<Decision> {
    let value = value?;
    if codex_lists(value, "disabled_tools", tool) {
        return Some(Decision::Deny);
    }
    if value["enabled_tools"].is_array() && !codex_lists(value, "enabled_tools", tool) {
        return None;
    }
    let mode = value["tools"][tool]
        .get("approval_mode")
        .unwrap_or(&value["default_tools_approval_mode"]);
    codex_mode(mode)
}

/// The first tool, or the default (`None`), whose Codex decision differs
/// between two entry values, with both modes.
#[must_use]
pub fn codex_decision_change<'a>(
    approved: Option<&'a Value>,
    proposed: Option<&'a Value>,
) -> Option<CodexDecisionChange<'a>> {
    let mut tools = BTreeSet::new();
    for value in [approved, proposed].into_iter().flatten() {
        let own = value["tools"]
            .as_object()
            .into_iter()
            .flat_map(|t| t.keys());
        tools.extend(own.map(String::as_str));
        for list in ["disabled_tools", "enabled_tools"] {
            let names = value[list].as_array().into_iter().flatten();
            tools.extend(names.filter_map(Value::as_str));
        }
    }
    for tool in tools {
        let modes = (
            codex_tool_mode(approved, tool),
            codex_tool_mode(proposed, tool),
        );
        if modes.0 != modes.1 {
            return Some(CodexDecisionChange {
                tool: Some(tool),
                before: modes.0,
                after: modes.1,
            });
        }
    }
    let default = |value: Option<&Value>| codex_mode(&value?["default_tools_approval_mode"]);
    let modes = (default(approved), default(proposed));
    (modes.0 != modes.1).then_some(CodexDecisionChange {
        tool: None,
        before: modes.0,
        after: modes.1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn removing_a_prompt_can_expose_an_existing_default() {
        let before = json!({"default_tools_approval_mode":"approve","tools":{"write":{"approval_mode":"prompt"}}});
        let after = json!({"default_tools_approval_mode":"approve"});
        assert!(!codex_adds_approval(Some(&before), &after));
        assert!(codex_permission_change(Some(&before), &after));
        assert_eq!(
            codex_decision_change(Some(&before), Some(&after)),
            Some(CodexDecisionChange {
                tool: Some("write"),
                before: Some(Decision::Ask),
                after: Some(Decision::Allow)
            })
        );
    }

    #[test]
    fn unknown_exact_modes_do_not_inherit_an_approving_default() {
        let before = json!({"default_tools_approval_mode":"approve","tools":{"write":{"approval_mode":"unknown"}}});
        let after = json!({"default_tools_approval_mode":"approve","tools":{"write":{"approval_mode":"approve"}}});
        let change = codex_decision_change(Some(&before), Some(&after)).unwrap();
        assert_eq!(change.before, None);
        assert_eq!(change.after, Some(Decision::Allow));
    }

    #[test]
    fn hidden_and_denied_tools_have_distinct_decisions() {
        let restricted = json!({"disabled_tools":["write"]});
        let hidden = json!({"enabled_tools":[],"default_tools_approval_mode":"approve"});
        let change = codex_decision_change(Some(&restricted), Some(&hidden)).unwrap();
        assert_eq!(change.tool, Some("write"));
        assert_eq!(change.before, Some(Decision::Deny));
        assert_eq!(change.after, None);
    }
}
