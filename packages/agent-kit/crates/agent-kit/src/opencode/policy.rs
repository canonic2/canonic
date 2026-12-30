//! Administrative restrictions are independent from agent permissions.
//! An exception lifts an earlier policy restriction. It grants no authority.
use super::definitions::{Invalid, Resource, matches_pattern};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Use host-assigned authority. Never accept this field from a project document.
/// Depth counts from the outermost directory, starting at zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// Configuration from a connected well-known origin. Its settings
    /// rank below user settings, its policy above user policy.
    Origin,
    Global,
    Project(usize),
    Hidden(usize),
    Workspace,
    System,
    Managed,
}

impl Source {
    fn priority(self) -> (u8, std::cmp::Reverse<usize>) {
        let (rank, depth) = match self {
            Self::Hidden(n) => (0, n),
            Self::Project(n) => (1, n),
            Self::Global => (2, 0),
            Self::Origin | Self::Workspace => (3, 0),
            Self::System => (4, 0),
            Self::Managed => (5, 0),
        };
        (rank, std::cmp::Reverse(depth))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    #[serde(rename = "provider.use")]
    Provider,
    #[serde(rename = "tool.use")]
    Tool,
    #[serde(rename = "experimental.tool.auto")]
    AutomaticTool,
    #[serde(rename = "experimental.permission.save")]
    SavePermission,
    #[serde(rename = "integration.connect")]
    Connect,
    #[serde(rename = "integration.use")]
    Integration,
    #[serde(rename = "mcp.use")]
    Mcp,
    #[serde(rename = "skill.use")]
    Skill,
    #[serde(rename = "plugin.use")]
    Plugin,
    #[serde(rename = "websearch.use")]
    Search,
    #[serde(rename = "experimental.server.pair")]
    Pair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Allow,
    Deny,
}

/// The source and zero-based statement index let the host explain the result
/// without echoing private resource names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub source: Source,
    pub index: usize,
    pub verdict: Verdict,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Statement {
    action: Action,
    resource: String,
    effect: Verdict,
}

impl Statement {
    fn normalize(&mut self) -> Result<(), Invalid> {
        if self.action == Action::Integration {
            for (prefix, action) in [
                ("mcp:", Action::Mcp),
                ("skill:", Action::Skill),
                ("plugin:", Action::Plugin),
            ] {
                if let Some(name) = self.resource.strip_prefix(prefix) {
                    self.action = action;
                    self.resource = name.to_owned();
                    break;
                }
            }
        }
        if self.resource.trim().is_empty() || self.resource.chars().any(char::is_control) {
            return Err(Invalid);
        }
        Ok(())
    }
}

/// Rebuild with each complete, authenticated workspace or configuration
/// snapshot. Nothing persists or refreshes grants independently.
#[derive(Default)]
pub struct Policies {
    rules: Vec<(Source, usize, Statement)>,
}

fn applies_to(pattern: &str, input: &str) -> bool {
    matches_pattern(pattern, input)
        || pattern
            .strip_suffix(" *")
            .is_some_and(|p| matches_pattern(p, input))
}

impl Policies {
    pub(super) fn collect(&mut self, source: Source, layer: &mut Value) -> Result<(), Invalid> {
        let legacy = layer
            .get_mut("experimental")
            .and_then(Value::as_object_mut)
            .and_then(|o| o.remove("policies"));
        let current = layer.as_object_mut().ok_or(Invalid)?.remove("policies");
        let mut index = 0;
        for statements in legacy.into_iter().chain(current) {
            let rules: Vec<Statement> = serde_json::from_value(statements).map_err(|_| Invalid)?;
            for mut statement in rules {
                statement.normalize()?;
                self.rules.push((source, index, statement));
                index += 1;
            }
        }
        Ok(())
    }

    pub(super) fn order(&mut self) {
        self.rules.sort_by_key(|(source, _, _)| source.priority());
    }

    /// Return normalized statements in evaluation order for inspection.
    pub fn statements(&self) -> impl Iterator<Item = (Source, Action, &str, Verdict)> {
        self.rules
            .iter()
            .map(|(s, _, r)| (*s, r.action, r.resource.as_str(), r.effect))
    }

    /// Inspect a resource. For plugins with a distinct configured name, use
    /// `plugin` so denials apply to both the alias and the resolved identity.
    #[must_use]
    pub fn decision(&self, action: Action, resource: &str) -> Option<Decision> {
        self.lookup(action, resource, None, action == Action::Plugin)
    }

    /// Review a verified package name, absolute local path or canonical
    /// remote source from the host resolver. Remote allows must be exact
    /// or a single star. Denies also match the original configuration.
    #[must_use]
    pub fn plugin(&self, configured: &str, resolved: &str, remote: bool) -> Option<Decision> {
        self.lookup(Action::Plugin, resolved, Some(configured), remote)
    }

    fn lookup(
        &self,
        action: Action,
        resource: &str,
        alias: Option<&str>,
        exact: bool,
    ) -> Option<Decision> {
        self.rules.iter().rev().find_map(|(source, index, rule)| {
            if rule.action != action {
                return None;
            }
            let pattern = &rule.resource;
            let matches = |input: &str| applies_to(pattern, input);
            let applies = match rule.effect {
                Verdict::Deny => matches(resource) || alias.is_some_and(matches),
                Verdict::Allow if exact => pattern == "*" || pattern == resource,
                Verdict::Allow => matches(resource),
            };
            applies.then_some(Decision {
                source: *source,
                index: *index,
                verdict: rule.effect,
            })
        })
    }

    #[must_use]
    pub fn blocked(&self, action: Action, resource: &str) -> bool {
        self.decision(action, resource)
            .is_some_and(|d| d.verdict == Verdict::Deny)
    }

    pub(super) fn tool_blocked(
        &self,
        action: Action,
        tool: &str,
        resource: Resource<'_>,
        text: &str,
    ) -> bool {
        let key = resource.normalized(&format!("{tool}:{text}"));
        self.rules.iter().rev().find_map(|(_, _, rule)| {
            if rule.action != action {
                return None;
            }
            let pattern = resource.normalized(&rule.resource);
            applies_to(&pattern, &key).then_some(rule.effect)
        }) == Some(Verdict::Deny)
    }

    /// A configured provider must pass both the provider check and the
    /// selected integration account check.
    #[must_use]
    pub fn provider_blocked(
        &self,
        provider: &str,
        integration: &str,
        account: Option<&str>,
    ) -> bool {
        let Ok(id) = integration_key(integration, account) else {
            return true;
        };
        self.blocked(Action::Provider, provider) || self.blocked(Action::Integration, &id)
    }

    /// Only administrative denials suppress a connected source's
    /// settings and MCP entries. Its own policy remains authoritative.
    pub(super) fn withhold(&self, key: &str) -> bool {
        self.decision(Action::Integration, key)
            .is_some_and(|decision| {
                matches!(decision.source, Source::System | Source::Managed)
                    && decision.verdict == Verdict::Deny
            })
    }
}

pub(super) fn integration_key(integration: &str, account: Option<&str>) -> Result<String, Invalid> {
    let valid =
        |s: &str| !s.trim().is_empty() && !s.contains('#') && !s.chars().any(char::is_control);
    if !valid(integration) || account.is_some_and(|a| !valid(a)) {
        return Err(Invalid);
    }
    Ok(account.map_or_else(|| integration.to_owned(), |a| format!("{integration}#{a}")))
}
