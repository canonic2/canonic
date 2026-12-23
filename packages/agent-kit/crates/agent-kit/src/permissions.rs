//! Translate resolved tool exposure and approval decisions into native settings.
pub use crate::codex::ToolDecision as Decision;
use crate::hosts::{Feature, Surface};
use serde_json::Value;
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
    let require = |feature, action: &str| {
        if let Some(reason) = host.support(feature).reason() {
            return Err(format!("cannot {action}: {reason}"));
        }
        match host.tool_rules {
            Some(RuleWriter::Entry(_)) => Ok(()),
            Some(RuleWriter::Separate(_)) if feature != Feature::ToolExposure => Ok(()),
            _ => Err(format!("cannot {action}: no native writer for {}", host.id)),
        }
    };
    if server.exposure.is_some() {
        require(Feature::ToolExposure, "limit tool exposure by exact name")?;
    }
    if enabled {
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
    }
    match host.tool_rules {
        Some(RuleWriter::Entry(write)) => write(server, enabled, entry),
        Some(RuleWriter::Separate(write)) if enabled => return write(server),
        Some(RuleWriter::Separate(_)) | None => {}
    }
    Ok(Vec::new())
}

/// Native decisions live either in the server entry or in separate permission lists.
#[derive(Clone, Copy)]
pub(crate) enum RuleWriter {
    /// Exposure always applies. The flag controls approval and denial decisions only.
    Entry(fn(&Policy<'_>, bool, &mut Value)),
    /// Translate exact decisions to standalone rules when permissions are enabled.
    Separate(fn(&Policy<'_>) -> Result<Vec<Rule>, String>),
}

pub use crate::agents::claude::permissions::{claude_tool_matches, claude_tool_pattern};
pub use crate::agents::codex::permissions::{
    CodexDecisionChange, codex_adds_approval, codex_decision_change, codex_inherited,
    codex_permission_change,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosts::get;
    use serde_json::json;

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

    #[test]
    fn disabling_approvals_still_limits_tool_exposure() {
        let exposed = ["read".into()];
        let policy = Policy {
            alias: "acme",
            default: Decision::Allow,
            exposure: Some(&exposed),
            tools: BTreeMap::from([("read", Decision::Deny)]),
        };
        let mut entry = json!({"command":"acme"});
        let rules = project(&policy, get("codex").unwrap(), false, &mut entry).unwrap();
        assert!(rules.is_empty());
        assert_eq!(entry, json!({"command":"acme", "enabled_tools":["read"]}));
        assert!(project(&policy, get("claude").unwrap(), false, &mut json!({})).is_err());
    }

    #[test]
    fn a_capability_claim_without_a_writer_cannot_grant_access() {
        let policy = Policy {
            alias: "acme",
            default: Decision::Allow,
            exposure: None,
            tools: BTreeMap::new(),
        };
        let host = Surface {
            tool_rules: None,
            ..crate::agents::codex::HOST
        };
        let mut entry = json!({"command":"acme"});
        assert!(project(&policy, &host, true, &mut entry).is_err());
        assert_eq!(entry, json!({"command":"acme"}));
    }

    #[test]
    fn grants_only_reach_hosts_with_a_reviewed_permission_writer() {
        let policy = Policy {
            alias: "acme",
            default: Decision::Ask,
            exposure: None,
            tools: BTreeMap::from([("read", Decision::Allow)]),
        };
        for host in crate::hosts::SURFACES {
            let mut entry = json!({"command":"acme"});
            let rules = project(&policy, host, true, &mut entry);
            match host.id {
                "claude" => {
                    let rules = rules.unwrap();
                    assert_eq!(rules.len(), 1);
                    assert_eq!(rules[0].decision, "allow");
                    assert_eq!(rules[0].name, "mcp__acme__read");
                    assert_eq!(entry, json!({"command":"acme"}));
                }
                "codex" => {
                    assert!(rules.unwrap().is_empty());
                    assert_eq!(entry["tools"]["read"]["approval_mode"], "approve");
                }
                _ => {
                    assert!(rules.is_err(), "{}", host.id);
                    assert_eq!(entry, json!({"command":"acme"}));
                }
            }
        }
    }
}
