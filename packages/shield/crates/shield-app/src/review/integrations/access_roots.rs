//! Project effective write grants and verified Hub workspaces into each
//! covered agent's directory-access setting, without taking ownership of
//! entries Shield did not add. The codec is `canonic_agent_kit::access`.
use super::{Error, Plan, Registration, files};
use crate::configuration::{AccessPaths, Evaluator};
use canonic_agent_kit::access::{self, Destination, MAX_ROOTS};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(in crate::review) type Roots = BTreeSet<String>;
/// Owned roots by agent ID; an agent with none is absent.
pub(in crate::review) type Ownership = BTreeMap<String, Roots>;

/// The static refusal for a malformed setting or an ambiguous publication in
/// `agent`'s file, which names where the user repairs it.
fn malformed(agent: &str) -> Error {
    Error::Invalid(match agent {
        "codex" => "Codex sandbox_workspace_write.writable_roots must be a string array in a table",
        "claude" => {
            "Claude Code permissions.additionalDirectories must be a string array in an object"
        }
        "gemini" => "Gemini CLI context.includeDirectories must be a string array in an object",
        "opencode" => {
            "OpenCode permission.external_directory must be an object of string decisions"
        }
        _ => "invalid directory-access settings",
    })
}

fn ambiguous(agent: &str) -> Error {
    Error::Invalid(match agent {
        "codex" => "Codex write root ownership is ambiguous. Review or cancel the pending setup",
        _ => "directory-access ownership is ambiguous. Review or cancel the pending setup",
    })
}

/// The roots Shield proved it added, by agent, from a registration.
pub(in crate::review) fn owned(registration: Option<&Registration>) -> Result<Ownership, Error> {
    let mut ownership = Ownership::new();
    let Some(registration) = registration else {
        return Ok(ownership);
    };
    let entries = std::iter::once(("codex", &registration.codex_write_roots)).chain(
        registration
            .access_roots
            .iter()
            .map(|(agent, roots)| (agent.as_str(), roots)),
    );
    for (agent, roots) in entries {
        if roots.is_empty() {
            continue;
        }
        if access::destination(agent).is_none()
            || (agent == "codex" && registration.access_roots.contains_key("codex"))
            || roots.len() > MAX_ROOTS
            || roots
                .iter()
                .any(|root| AccessPaths::validate_root(root).is_err())
        {
            return Err(Error::Invalid("invalid directory-access ownership"));
        }
        ownership.insert(agent.to_owned(), roots.clone());
    }
    Ok(ownership)
}

/// Record `ownership` in `registration`. Codex keeps its own field, which
/// earlier releases read; the other agents share one map.
pub(in crate::review) fn record(registration: &mut Registration, mut ownership: Ownership) {
    registration.codex_write_roots = ownership.remove("codex").unwrap_or_default();
    registration.access_roots = ownership;
}

/// The agents whose roots differ between `owned` and `selected`.
pub(super) fn changed(owned: &Ownership, selected: &Ownership) -> Vec<String> {
    let mut agents = Vec::new();
    for agent in owned.keys().chain(selected.keys()) {
        if owned.get(agent) != selected.get(agent) && !agents.contains(agent) {
            agents.push(agent.clone());
        }
    }
    agents
}

pub(super) fn selected(
    root: &Path,
    desired: Option<&Registration>,
    evaluator: &Evaluator,
) -> Result<Ownership, Error> {
    if !crate::review::settings::read(root)?
        .unwrap_or_default()
        .values()
        .enabled()
    {
        return Ok(Ownership::new());
    }
    for_enabled(root, desired, evaluator)
}

/// The roots each covered agent should hold: the policy's write grants and
/// the verified Hub folders related to this project, with folders inside
/// another collapsed into it. Read-only grants are never projected. Only
/// Codex receives the project root itself, as its policy grant `.`. Hub's
/// folders are machine paths, so they go only into a settings file Git
/// ignores; [`super::prefix_rules::ignored`] decides.
pub(in crate::review) fn for_enabled(
    root: &Path,
    desired: Option<&Registration>,
    evaluator: &Evaluator,
) -> Result<Ownership, Error> {
    let agents: Vec<&Destination> = access::DESTINATIONS
        .iter()
        .filter(|destination| desired.is_some_and(|r| r.native_covers(destination.agent)))
        .collect();
    if agents.is_empty() {
        return Ok(Ownership::new());
    }
    // Policy permits only absolute grants and `.` (the project root).
    let granted: Vec<PathBuf> = evaluator
        .effective()
        .access_paths()
        .write_roots()
        .iter()
        .map(|path| crate::location::lexical_path(&root.join(path)))
        .collect();
    let members = crate::agents::hub_workspace::ManagedRoots::members(root);
    // Only a project with Hub members needs to ask Git.
    let ignored = if members.is_empty() {
        BTreeSet::new()
    } else {
        let files: Vec<&str> = agents.iter().map(|destination| destination.file).collect();
        super::prefix_rules::ignored(root, &files)
    };
    by_agent(
        &agents,
        &crate::location::lexical_path(root),
        granted,
        &members,
        &ignored,
    )
}

/// The roots for each of `agents` in the project `project`: the `granted`
/// roots, plus the Hub `members` where the agent's settings file is in
/// `ignored`, the files Git ignores.
fn by_agent(
    agents: &[&Destination],
    project: &Path,
    granted: Vec<PathBuf>,
    members: &[PathBuf],
    ignored: &BTreeSet<String>,
) -> Result<Ownership, Error> {
    let with_members: Vec<PathBuf> =
        access::collapse(granted.iter().cloned().chain(members.iter().cloned()));
    let granted_only: Vec<PathBuf> = access::collapse(granted);
    let mut ownership = Ownership::new();
    for destination in agents.iter().copied() {
        let collapsed = if ignored.contains(destination.file) {
            &with_members
        } else {
            &granted_only
        };
        let roots = collapsed
            .iter()
            .filter(|path| destination.agent == "codex" || path.as_path() != project)
            .map(|path| {
                let path = path
                    .to_str()
                    .ok_or(Error::Invalid("directory-access root is not UTF-8"))?;
                AccessPaths::validate_root(path)?;
                Ok(path.to_owned())
            })
            .collect::<Result<Roots, Error>>()?;
        if roots.len() > MAX_ROOTS {
            return Err(Error::Invalid(
                "more than 64 directory-access roots; narrow the policy's write grants",
            ));
        }
        if !roots.is_empty() {
            ownership.insert(destination.agent.to_owned(), roots);
        }
    }
    Ok(ownership)
}

fn agents<'a>(previous: &'a Ownership, selected: &'a Ownership) -> BTreeSet<&'a str> {
    previous
        .keys()
        .chain(selected.keys())
        .map(String::as_str)
        .collect()
}

fn destination(agent: &str) -> Result<&'static Destination, Error> {
    access::destination(agent).ok_or(Error::Invalid("invalid directory-access ownership"))
}

pub(in crate::review) fn prepare(
    root: &Path,
    changes: &mut Vec<files::Change>,
    previous: Option<&Registration>,
    desired: Option<&mut Registration>,
    selected: &Ownership,
) -> Result<(), Error> {
    prepare_for(root, changes, previous, desired, selected, &|_| true)
}

/// [`prepare`] for the agents `covered` selects; the others keep their
/// previous ownership and files untouched.
pub(in crate::review) fn prepare_for(
    root: &Path,
    changes: &mut Vec<files::Change>,
    previous: Option<&Registration>,
    desired: Option<&mut Registration>,
    selected: &Ownership,
    covered: &dyn Fn(&str) -> bool,
) -> Result<(), Error> {
    let previous = owned(previous)?;
    let mut ownership: Ownership = previous
        .iter()
        .filter(|(agent, _)| !covered(agent))
        .map(|(agent, roots)| (agent.clone(), roots.clone()))
        .collect();
    let empty = Roots::new();
    for agent in agents(&previous, selected) {
        if !covered(agent) {
            continue;
        }
        let destination = destination(agent)?;
        let before = previous.get(agent).unwrap_or(&empty);
        let wanted = selected.get(agent).unwrap_or(&empty);
        let mut roots = Roots::new();
        files::edit_optional(root, changes, destination.file, |source| {
            let merged =
                access::merge(destination, source, before, wanted).map_err(|_| malformed(agent))?;
            roots = merged.owned;
            Ok(merged.source)
        })?;
        if !roots.is_empty() {
            ownership.insert(agent.to_owned(), roots);
        }
    }
    if let Some(desired) = desired {
        record(desired, ownership);
    }
    Ok(())
}

/// Whether every owned root is still in its agent's file under `root`.
pub(super) fn held(root: &Path, ownership: &Ownership) -> Result<bool, Error> {
    for (agent, roots) in ownership {
        let destination = destination(agent)?;
        let source = files::read(root, destination.file)?;
        if !holds(agent, source.as_deref(), roots)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn holds(agent: &str, source: Option<&str>, roots: &Roots) -> Result<bool, Error> {
    access::holds(destination(agent)?, source, roots).map_err(|_| malformed(agent))
}

pub(super) fn publishes(plan: &Plan) -> bool {
    owned(plan.previous.as_ref()).ok() != owned(plan.desired.as_ref()).ok()
}

/// Pending additions not yet proven written, by agent.
pub(super) fn unproven(plan: &Plan) -> Result<Ownership, Error> {
    let previous = owned(plan.previous.as_ref())?;
    Ok(owned(plan.desired.as_ref())?
        .into_iter()
        .filter_map(|(agent, roots)| {
            let added: Roots = roots
                .difference(previous.get(&agent).unwrap_or(&Roots::new()))
                .cloned()
                .collect();
            (!added.is_empty()).then_some((agent, added))
        })
        .collect())
}

/// The agent whose directory-access setting lives in `path`, if any.
pub(in crate::review) fn agent_for(path: &str) -> Option<&'static str> {
    access::DESTINATIONS
        .iter()
        .find(|destination| destination.file == path)
        .map(|destination| destination.agent)
}

/// Check that pending additions in `path` are present exactly when this
/// invocation's write finished. A started marker proves intent, never a
/// write, so only the post-write check may accept newly present roots.
pub(super) fn validate_publication(
    plan: &Plan,
    path: &str,
    current: Option<&str>,
    finished: bool,
) -> Result<(), Error> {
    let Some(agent) = agent_for(path) else {
        return Ok(());
    };
    let destination = destination(agent)?;
    let previous = owned(plan.previous.as_ref())?;
    let desired = owned(plan.desired.as_ref())?;
    let empty = Roots::new();
    let wanted = desired.get(agent).unwrap_or(&empty);
    let present: BTreeSet<String> = access::present(destination, current)
        .map_err(|_| malformed(agent))?
        .into_iter()
        .collect();
    for root in wanted.difference(previous.get(agent).unwrap_or(&empty)) {
        if present.contains(root) != finished {
            return Err(ambiguous(agent));
        }
    }
    if finished && !wanted.is_subset(&present) {
        return Err(Error::Invalid(
            "directory-access roots changed during publication",
        ));
    }
    Ok(())
}

/// Recover the member of `agent`'s file against `current`. Review republishes
/// the desired roots; cancel keeps only previously proven roots still present.
/// Pending additions are unproven, even when the current value matches.
/// Returns the current file with the recovered member and the proven roots.
pub(super) fn recover(
    plan: &Plan,
    agent: &str,
    current: Option<&str>,
    review: bool,
) -> Result<(Option<String>, Roots), Error> {
    let destination = destination(agent)?;
    let previous = owned(plan.previous.as_ref())?
        .remove(agent)
        .unwrap_or_default();
    let desired = owned(plan.desired.as_ref())?
        .remove(agent)
        .unwrap_or_default();
    let selected = if review {
        desired
    } else {
        let present: BTreeSet<String> = access::present(destination, current)
            .map_err(|_| malformed(agent))?
            .into_iter()
            .collect();
        previous
            .intersection(&desired)
            .filter(|root| present.contains(*root))
            .cloned()
            .collect()
    };
    let merged =
        access::merge(destination, current, &previous, &selected).map_err(|_| malformed(agent))?;
    Ok((merged.source, merged.owned))
}

/// `source` without `agent`'s member, so the rest can be reconciled alone.
pub(super) fn without(agent: &str, source: Option<&str>) -> Result<Option<String>, Error> {
    access::without(destination(agent)?, source).map_err(|_| malformed(agent))
}

/// `source` with `agent`'s member taken from `from`.
pub(super) fn with_member_of(
    agent: &str,
    source: Option<&str>,
    from: Option<&str>,
) -> Result<Option<String>, Error> {
    access::with_member_of(destination(agent)?, source, from).map_err(|_| malformed(agent))
}

#[cfg(test)]
mod tests;
