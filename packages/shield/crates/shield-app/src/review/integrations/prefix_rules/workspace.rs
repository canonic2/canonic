//! Give a Hub workspace the Codex rules its main project already publishes.
use super::{
    Error, Retained, codex_path, files, registration,
    retained::{generated_patterns, wrote},
};
use crate::{
    agents::{self, hub_workspace::ManagedRoots},
    configuration::Evaluator,
    review::{
        self, Context,
        integrations::{host_definition::HUB, native, pending},
        model::State,
        storage::Store,
    },
};
use serde_json::Value;
use std::path::Path;

/// Write the rules the workspace's own policy generates when the main project
/// already publishes every prefix they need. A person's own changes stay:
/// rules that were removed or edited here wait for the ordinary review, as
/// does anything this cannot verify. The caller holds the checkout's
/// publication lease.
pub(in crate::review::integrations) fn follow_main_project(
    context: &Context,
    state: &State,
    evaluator: &Evaluator,
) -> Result<(), Error> {
    let root = Path::new(&context.project_root);
    if !state.settings.enabled() || evaluator.codex_prefixes().is_empty() {
        return Ok(());
    }
    // A file Shield can't read or doesn't own needs a person.
    let Ok(changes) = super::plan(root, &state.operator, evaluator.codex_prefixes()) else {
        return Ok(());
    };
    if !safe_to_write(root, &state.operator, &changes) {
        return Ok(());
    }
    let Some(main) = ManagedRoots::verified_project(root) else {
        return Ok(());
    };
    let paths = changes
        .iter()
        .map(|file| file.path.as_str())
        .collect::<Vec<_>>();
    if super::ignored(&main, &paths).len() != paths.len()
        || super::ignored(root, &paths).len() != paths.len()
        || !hooks_decide(root, state).unwrap_or(false)
        || !published_in(&main, &changes).unwrap_or(false)
    {
        return Ok(());
    }
    files::validate_before(root, &changes)?;
    super::retain(context, &changes, None)?;
    // Git probes and the checkpoint write can outlive the original binding.
    if !ManagedRoots::verifies_workspace(root, &main) {
        return Err(Error::StaleSnapshot);
    }
    files::publish(root, &changes)
}

/// Whether `changes` bring the rules file up to date without undoing what a
/// person did. A missing file was never published here, and an existing one is
/// exactly what Shield last wrote. Its ignore file can only be new.
fn safe_to_write(root: &Path, operator: &Value, changes: &[files::Change]) -> bool {
    let is_rules = |change: &files::Change| Some(change.path.as_str()) == codex_path();
    changes.iter().any(is_rules)
        && changes.iter().all(|change| match &change.before {
            None if is_rules(change) => Retained::read(root, operator) == Retained::default(),
            None => true,
            Some(before) => is_rules(change) && wrote(operator, before),
        })
}

/// Whether this workspace's own published hooks run its registered Shield.
/// They decide every command the rules let Codex run outside its sandbox.
fn hooks_decide(root: &Path, state: &State) -> Result<bool, Error> {
    let Some(registered) = registration(&state.operator)? else {
        return Ok(false);
    };
    let Some(definition) = registered.definition.as_ref() else {
        return Ok(false);
    };
    Ok(definition.host() == &HUB
        && definition.covers("codex")
        && definition.pinned_to(&registered.binary)
        && executable(&registered.binary)
        && !files::private_exposed(root, &HUB)
        && files::read(root, HUB.path)?.as_ref() == Some(&definition.shared)
        && files::read(root, HUB.local_path)?.as_ref() == Some(&definition.local)
        && native::published_hooks(root, "codex", &registered.binary, &[])? == Some(true))
}

fn executable(path: &Path) -> bool {
    let name = path.file_name().and_then(std::ffi::OsStr::to_str);
    path.parent()
        .zip(name)
        .is_some_and(|(folder, name)| canonic_agent_kit::on_path(name, &[folder.into()]))
}

/// Whether the main project publishes every prefix in `changes` now: explicit
/// policy enforces them, and its rules file holds exactly the patterns that
/// policy generates. The rest of the two policies can differ, and it doesn't
/// matter when or how the file was first published.
fn published_in(main: &Path, changes: &[files::Change]) -> Result<bool, Error> {
    let (source, upgrade) = Store::inspect(main)?.read_diagnostic_checkpoint()?;
    source.check_operations()?;
    if upgrade
        || Path::new(&source.project_root) != main
        || !source.settings.enabled()
        || pending(&source.operator)?.is_some()
        || registration(&source.operator)?.is_none_or(|parent| !parent.covers("codex"))
    {
        return Ok(false);
    }
    let (Some(adapter), Some(path)) = (agents::find("codex"), codex_path()) else {
        return Ok(false);
    };
    let needed = changes
        .iter()
        .find(|change| change.path == path)
        .and_then(|change| generated_patterns(change.after.as_deref()?));
    let published = files::read(main, path)?
        .filter(|rules| adapter.owns_prefix_rules(rules))
        .and_then(|rules| generated_patterns(&rules));
    let (Some(needed), Some(published)) = (needed, published) else {
        return Ok(false);
    };
    if !needed.is_subset(&published) {
        return Ok(false);
    }
    let policy = review::files::load(main)?.evaluator;
    let active = adapter
        .prefix_rules(policy.codex_prefixes())
        .and_then(|rules| generated_patterns(&rules));
    Ok(policy.effective().explicit_access() && active == Some(published))
}
