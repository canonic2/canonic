//! Attachment grants for the optional browser plugin. State and
//! transport ownership stay with the application.
use super::{Catalog, Effect, Invalid, Rule, matches_pattern};

const ACCESS: [(&str, &str); 2] = [("browser", "*"), ("skill", "browser")];

pub(super) fn access(effect: Effect) -> [Rule; 2] {
    ACCESS.map(|(action, resource)| Rule {
        action: action.into(),
        resource: resource.into(),
        effect,
    })
}

fn grant(rule: &Rule) -> bool {
    rule.effect == Effect::Allow && ACCESS.contains(&(rule.action.as_str(), rule.resource.as_str()))
}

/// Compute the session permission replacement for a verified attachment
/// or revocation. A matching user-written grant cannot be distinguished
/// from an attachment grant. Return `None` for a no-op, or persist the
/// replacement before using the session. Reconcile on restart.
#[must_use]
pub fn reconcile(current: &[Rule], attached: bool) -> Option<Vec<Rule>> {
    let mut next = current
        .iter()
        .filter(|rule| !grant(rule))
        .cloned()
        .collect::<Vec<_>>();
    if attached {
        next.extend(access(Effect::Allow));
    }
    (current != next).then_some(next)
}

impl Catalog {
    /// Apply the plugin's denial check to an already authenticated,
    /// attached session. An attachment must not override a configured
    /// denial. A non-denial is never authorization to open a browser.
    /// Recheck host policy, ownership and the attachment before dispatch.
    ///
    /// # Errors
    /// Refuses missing roles and empty operations.
    pub fn browser_denied(
        &self,
        agent: &str,
        session: &[Rule],
        operation: &str,
        windows: bool,
    ) -> Result<bool, Invalid> {
        if operation.is_empty() {
            return Err(Invalid);
        }
        let matches = |pattern: &str, target: &str| {
            if windows {
                matches_pattern(&pattern.to_lowercase(), &target.to_lowercase())
            } else {
                matches_pattern(pattern, target)
            }
        };
        Ok(self
            .configured_rules_for(agent)?
            .chain(session.iter().filter(|rule| !grant(rule)))
            .rev()
            .find(|rule| matches(&rule.action, "browser") && matches(&rule.resource, operation))
            .is_some_and(|rule| rule.effect == Effect::Deny))
    }
}
