//! A project-bound permission queue. Inspect a pending request before
//! resolving it. The application authenticates users and performs actions.
pub mod broker;
mod durable;
use super::{
    config::Settings,
    definitions::{Effect, Invalid, Resource},
    policy::{Action, Verdict},
};
pub use durable::Durable;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// A single action can touch multiple resources. Use a separate check for
/// every canonical external directory and each target of a batch edit.
#[derive(Clone, Copy)]
pub struct Check<'a> {
    pub action: &'a str,
    pub resource: Resource<'a>,
    /// Pattern proposed by a trusted tool for explicit project approval.
    /// Leave absent when a decision must never be saved.
    pub remember: Option<&'a str>,
}

/// Construct checks for paths the host has canonicalized against the same
/// filesystem snapshot. The application rechecks identities before use.
/// For an external target, check its directory boundary as well as the file.
pub struct Target {
    path: String,
    external: Option<String>,
}

impl Target {
    /// # Errors
    /// Rejects relative paths, traversal, filesystem roots as file targets
    /// and paths that cannot be represented as text.
    pub fn file(
        path: &std::path::Path,
        location: &std::path::Path,
        worktree: Option<&std::path::Path>,
    ) -> Result<Self, Invalid> {
        Self::resolve(path, location, worktree, path.parent().ok_or(Invalid)?)
    }

    /// Check a directory as its own boundary during search and listing.
    ///
    /// # Errors
    /// Rejects relative paths, traversal and non-text names.
    pub fn directory(
        path: &std::path::Path,
        location: &std::path::Path,
        worktree: Option<&std::path::Path>,
    ) -> Result<Self, Invalid> {
        Self::resolve(path, location, worktree, path)
    }

    fn resolve(
        path: &std::path::Path,
        location: &std::path::Path,
        worktree: Option<&std::path::Path>,
        parent: &std::path::Path,
    ) -> Result<Self, Invalid> {
        for p in [Some(path), Some(location), worktree].into_iter().flatten() {
            if !p.is_absolute() || p.components().any(|c| c == std::path::Component::ParentDir) {
                return Err(Invalid);
            }
        }
        let permitted = worktree.filter(|root| root.parent().is_some());
        let internal =
            path.starts_with(location) || permitted.is_some_and(|root| path.starts_with(root));
        let external = if internal {
            None
        } else {
            let parent = parent
                .to_str()
                .ok_or(Invalid)?
                .trim_end_matches(['/', '\\']);
            Some(format!("{parent}/*"))
        };
        let relative = if path == location {
            std::path::Path::new(".")
        } else {
            path.strip_prefix(location).unwrap_or(path)
        };
        Ok(Self {
            path: relative.to_str().ok_or(Invalid)?.to_owned(),
            external,
        })
    }

    fn path_resource(path: &str) -> Resource<'_> {
        if cfg!(windows) {
            Resource::WindowsPath(path)
        } else {
            Resource::Path(path)
        }
    }

    #[must_use]
    pub fn external(&self) -> Option<Check<'_>> {
        self.external.as_deref().map(|dir| Check {
            action: "external_directory",
            resource: Self::path_resource(dir),
            remember: Some(dir),
        })
    }

    pub fn checks<'a>(&'a self, action: &'a str) -> impl Iterator<Item = Check<'a>> {
        self.external().into_iter().chain([Check {
            action,
            resource: Self::path_resource(&self.path),
            remember: None,
        }])
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    action: String,
    pattern: String,
}

/// The host stores these in a private, trusted project record. Do not accept
/// approvals from a checkout or from a provider.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grants {
    version: u8,
    project: String,
    rules: BTreeSet<Grant>,
}

impl Grants {
    fn validate(&self, project: &str) -> Result<(), Invalid> {
        if self.version != 1
            || self.project != project
            || !valid(project)
            || self
                .iter()
                .any(|(action, pattern)| !valid(action) || !valid(pattern))
        {
            return Err(Invalid);
        }
        Ok(())
    }

    fn covers(&self, context: &Context<'_>, check: Check<'_>) -> bool {
        self.iter().any(|(action, pattern)| {
            action == check.action && check.resource.matches(action, pattern, Some(context.home))
        })
    }

    /// # Errors
    /// Rejects empty or malformed project identities.
    pub fn new(project: &str) -> Result<Self, Invalid> {
        if !valid(project) {
            return Err(Invalid);
        }
        Ok(Self {
            version: 1,
            project: project.into(),
            rules: BTreeSet::new(),
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.rules
            .iter()
            .map(|r| (r.action.as_str(), r.pattern.as_str()))
    }

    pub fn revoke(&mut self, action: &str, pattern: &str) -> bool {
        self.rules.remove(&Grant {
            action: action.into(),
            pattern: pattern.into(),
        })
    }
}

fn valid(text: &str) -> bool {
    !text.trim().is_empty() && !text.chars().any(char::is_control)
}

/// Select the fallback explicitly. No tool runs as a side effect of a check.
pub struct Context<'a> {
    pub settings: &'a Settings,
    pub home: &'a str,
    pub fallback: Effect,
}

/// Administrative restrictions for the whole request. These do not
/// authorize an action or supply a grant pattern.
#[derive(Clone, Copy)]
pub struct Controls {
    pub required: bool,
    pub save: bool,
}

impl Context<'_> {
    fn blocked(&self, action: Action, check: Check<'_>, text: &str) -> bool {
        self.settings
            .policies()
            .tool_blocked(action, check.action, check.resource, text)
    }

    /// A required decision cannot be supplied by saved permissions.
    /// A save restriction applies to both the target and proposed patterns.
    #[must_use]
    pub fn controls(&self, request: &Request<'_>) -> Controls {
        let required = request
            .checks
            .iter()
            .any(|&check| self.blocked(Action::AutomaticTool, check, check.resource.raw()));
        let save = !required
            && !request.checks.iter().any(|&check| {
                self.blocked(Action::SavePermission, check, check.resource.raw())
                    || check
                        .remember
                        .is_some_and(|pattern| self.blocked(Action::SavePermission, check, pattern))
            });
        Controls { required, save }
    }

    /// Evaluate one resource without any remembered approvals.
    ///
    /// # Errors
    /// Refuses an unknown agent, empty home, action or resource.
    pub fn decision(&self, agent: &str, check: Check<'_>) -> Result<Effect, Invalid> {
        let Check {
            action, resource, ..
        } = check;
        if !valid(action)
            || !valid(self.home)
            || resource.raw().is_empty()
            || resource.raw().contains('\0')
        {
            return Err(Invalid);
        }
        let policies = self.settings.policies();
        if let Some(unresolved) = resource.unresolved_action()
            && (self.fallback == Effect::Deny
                || policies.statements().any(|(_, kind, pattern, verdict)| {
                    if kind != Action::Tool || verdict != Verdict::Deny {
                        return false;
                    }
                    let prefix = pattern.split(['*', '?']).next().unwrap_or_default();
                    let key = format!("{unresolved}:");
                    prefix.starts_with(&key) || key.starts_with(prefix)
                }))
        {
            return Ok(Effect::Deny);
        }
        let target = resource.normalized(resource.raw());
        if self.blocked(Action::Tool, check, resource.raw())
            || (action == "skill" && policies.blocked(Action::Skill, &target))
        {
            return Ok(Effect::Deny);
        }
        let decision = self
            .settings
            .catalog()
            .evaluate(agent, action, resource, Some(self.home))?
            .unwrap_or(self.fallback);
        if decision != Effect::Deny && self.blocked(Action::AutomaticTool, check, resource.raw()) {
            return Ok(Effect::Ask);
        }
        Ok(decision)
    }
}

/// A request borrows the exact host-approved inputs until resolved or withdrawn.
pub struct Request<'a> {
    pub session: &'a str,
    pub agent: &'a str,
    pub checks: Vec<Check<'a>>,
}

pub enum Review {
    Allow,
    Deny,
    Ask(Ticket),
}

/// Keys are local to one queue and cannot be reused after settlement.
#[derive(Clone)]
pub struct Ticket {
    owner: Arc<()>,
    id: u64,
}

#[derive(Clone, Copy)]
pub enum Choice {
    Once,
    Always,
    Reject,
}

pub struct Settlement {
    pub effect: Effect,
    /// Includes the original request. On rejection also includes all other
    /// pending requests in that session. Notify their waiters once.
    pub settled: Vec<Ticket>,
}

/// Send feedback only to the request the reviewer actually rejected.
/// Other pending requests in the session receive the denial alone.
pub struct Rejection<'a> {
    pub settlement: Settlement,
    target: Ticket,
    feedback: Option<&'a str>,
}

impl<'a> Rejection<'a> {
    #[must_use]
    pub fn feedback(&self, ticket: &Ticket) -> Option<&'a str> {
        if ticket == &self.target {
            self.feedback
        } else {
            None
        }
    }
}

impl PartialEq for Ticket {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && Arc::ptr_eq(&self.owner, &other.owner)
    }
}
impl Eq for Ticket {}

pub struct Queue<'a> {
    owner: Arc<()>,
    sequence: u64,
    grants: Grants,
    pending: BTreeMap<u64, Request<'a>>,
}

impl<'a> Queue<'a> {
    /// # Errors
    /// Refuses a record for another project, invalid grants or future versions.
    pub fn open(project: &str, grants: Grants) -> Result<Self, Invalid> {
        grants.validate(project)?;
        Ok(Self {
            owner: Arc::new(()),
            sequence: 0,
            grants,
            pending: BTreeMap::new(),
        })
    }

    #[must_use]
    pub fn grants(&self) -> &Grants {
        &self.grants
    }

    fn evaluate(&self, context: &Context<'_>, request: &Request<'_>) -> Result<Effect, Invalid> {
        if !valid(request.session) || request.checks.is_empty() {
            return Err(Invalid);
        }
        let controls = context.controls(request);
        let mut outcome = Effect::Allow;
        for &check in &request.checks {
            let effect = context.decision(request.agent, check)?;
            if effect == Effect::Deny {
                return Ok(effect);
            }
            if effect == Effect::Ask && (!controls.save || !self.grants.covers(context, check)) {
                outcome = Effect::Ask;
            }
        }
        Ok(outcome)
    }

    /// All resources must pass before the caller can dispatch this operation.
    ///
    /// # Errors
    /// Rejects invalid checks, exhausted ticket space or a full queue.
    pub fn review(
        &mut self,
        context: &Context<'_>,
        request: Request<'a>,
    ) -> Result<Review, Invalid> {
        match self.evaluate(context, &request)? {
            Effect::Allow => Ok(Review::Allow),
            Effect::Deny => Ok(Review::Deny),
            Effect::Ask => self.enqueue(request).map(Review::Ask),
        }
    }

    fn enqueue(&mut self, request: Request<'a>) -> Result<Ticket, Invalid> {
        if self.pending.len() >= 128 {
            return Err(Invalid);
        }
        self.sequence = self.sequence.checked_add(1).ok_or(Invalid)?;
        self.pending.insert(self.sequence, request);
        Ok(Ticket {
            owner: self.owner.clone(),
            id: self.sequence,
        })
    }

    #[must_use]
    pub fn pending(&self, ticket: &Ticket) -> Option<&Request<'a>> {
        if !Arc::ptr_eq(&ticket.owner, &self.owner) {
            return None;
        }
        self.pending.get(&ticket.id)
    }

    pub fn withdraw(&mut self, ticket: &Ticket) -> bool {
        Arc::ptr_eq(&ticket.owner, &self.owner) && self.pending.remove(&ticket.id).is_some()
    }

    /// Settle all outstanding requests in this session. Keep the reviewer's
    /// feedback private and separate from every prompt and saved approval.
    ///
    /// # Errors
    /// Rejects a foreign, withdrawn or already settled ticket.
    pub fn reject<'b>(
        &mut self,
        ticket: &Ticket,
        feedback: Option<&'b str>,
    ) -> Result<Rejection<'b>, Invalid> {
        let session = self.pending(ticket).ok_or(Invalid)?.session;
        let mut settled = Vec::new();
        self.pending.retain(|&id, r| {
            if r.session != session {
                return true;
            }
            settled.push(Ticket {
                owner: self.owner.clone(),
                id,
            });
            false
        });
        Ok(Rejection {
            target: ticket.clone(),
            feedback,
            settlement: Settlement {
                effect: Effect::Deny,
                settled,
            },
        })
    }

    fn proposal(&self, context: &Context<'_>, request: &Request<'_>) -> Result<Grants, Invalid> {
        if !context.controls(request).save {
            return Err(Invalid);
        }
        let mut next = self.grants.clone();
        for &check in &request.checks {
            if context.decision(request.agent, check)? != Effect::Ask
                || self.grants.covers(context, check)
            {
                continue;
            }
            let pattern = check
                .remember
                .filter(|p| valid(p) && check.resource.matches(check.action, p, Some(context.home)))
                .ok_or(Invalid)?;
            next.rules.insert(Grant {
                action: check.action.into(),
                pattern: pattern.into(),
            });
        }
        Ok(next)
    }

    /// Recheck policy at decision time. Only `Always` requests a durable
    /// write. Publish by comparing the previous trusted record and replacing
    /// it atomically. A failed publication grants nothing.
    ///
    /// # Errors
    /// Rejects a foreign or stale ticket, unsafe proposals and failed writes.
    pub fn reply(
        &mut self,
        context: &Context<'_>,
        ticket: &Ticket,
        choice: Choice,
        publish: impl FnOnce(&Grants, &Grants) -> Result<(), Invalid>,
    ) -> Result<Settlement, Invalid> {
        if matches!(choice, Choice::Reject) {
            return Ok(self.reject(ticket, None)?.settlement);
        }
        let request = self.pending(ticket).ok_or(Invalid)?;
        let effect = self.evaluate(context, request)?;
        if effect == Effect::Ask && matches!(choice, Choice::Always) {
            let next = self.proposal(context, request)?;
            publish(&self.grants, &next)?;
            self.grants = next;
        }
        self.pending.remove(&ticket.id);
        Ok(Settlement {
            effect: if effect == Effect::Deny {
                Effect::Deny
            } else {
                Effect::Allow
            },
            settled: vec![ticket.clone()],
        })
    }
}

#[must_use]
pub fn mcp_name(s: &str) -> String {
    s.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>()
}

/// Identifier used by a native MCP tool permission. The host must detect
/// collisions after sanitization before exposing tools.
#[must_use]
pub fn mcp_action(server: &str, tool: &str) -> String {
    format!("{}_{}", mcp_name(server), mcp_name(tool))
}
