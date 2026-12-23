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

/// Tool pattern of a Claude settings rule that applies to this MCP alias.
/// Bare servers and the all-server selector cover every tool. Settings
/// rules with argument constraints do not apply to MCP calls.
#[must_use]
pub fn claude_tool_pattern<'a>(alias: &str, rule: &'a str) -> Option<&'a str> {
    if rule.contains('(') {
        return None;
    }
    let selector = rule.strip_prefix("mcp__")?;
    if selector == "*" || selector == alias {
        return Some("*");
    }
    selector.strip_prefix(alias)?.strip_prefix("__")
}

/// Match a pattern from [`claude_tool_pattern`] against a complete tool name.
/// Only `*` is special. Match each inner literal once, from left to right.
#[must_use]
pub fn claude_tool_matches(pattern: &str, tool: &str) -> bool {
    let mut parts = pattern.split('*');
    let prefix = parts.next().unwrap_or_default();
    let Some(suffix) = parts.next_back() else {
        return pattern == tool;
    };
    let Some(mut remaining) = tool
        .strip_prefix(prefix)
        .and_then(|s| s.strip_suffix(suffix))
    else {
        return false;
    };
    for literal in parts {
        let Some((_, after)) = remaining.split_once(literal) else {
            return false;
        };
        remaining = after;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_are_scoped_to_whole_aliases_and_match_complete_names() {
        assert_eq!(claude_tool_pattern("acme", "mcp__acme2__read"), None);
        assert_eq!(claude_tool_pattern("acme", "mcp__acme__read(*)"), None);
        for rule in ["mcp__*", "mcp__acme", "mcp__acme__*"] {
            assert_eq!(claude_tool_pattern("acme", rule), Some("*"));
        }
        let pattern = claude_tool_pattern("acme", "mcp__acme__read**_a*_end").unwrap();
        assert!(claude_tool_matches(pattern, "read_é_a1_end"));
        assert!(!claude_tool_matches(pattern, "unread_a1_end"));
        assert!(!claude_tool_matches(pattern, "read_a1_end2"));
        assert!(!claude_tool_matches("abc*bc", "abc"));
    }
}
