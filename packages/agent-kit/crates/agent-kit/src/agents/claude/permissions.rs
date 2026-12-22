//! Claude Code permission patterns are stored separately from the MCP entry.
use crate::permissions::{Decision, Policy, Rule};

pub(super) fn project(server: &Policy<'_>) -> Result<Vec<Rule>, String> {
    let alias = server.alias;
    let default = server.default;
    let tools = &server.tools;
    if default == Decision::Deny {
        return Err(
            "cannot deny all current and future tools exactly in Claude Code; deny tools by name"
                .into(),
        );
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
            return Err(format!(
                "tool {name} cannot be named exactly in a Claude Code permission rule"
            ));
        }
        rules.push(Rule {
            decision,
            name: crate::claude_rule(alias, name),
        });
    }
    if !rules.is_empty() && (!claude_name(alias) || alias.ends_with('_')) {
        return Err(format!(
            "alias {alias} cannot be named exactly in a Claude Code permission rule; use a simple alias"
        ));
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
