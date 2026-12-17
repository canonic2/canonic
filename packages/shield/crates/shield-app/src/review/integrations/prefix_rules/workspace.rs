//! Reproduce an existing project publication only while adopting a new Hub
//! checkout. No workspace file or retained denial history proves publication.
use super::{Error, files, registration};
use crate::{
    agents::hub_workspace::ManagedRoots,
    configuration::Evaluator,
    review::{
        self, Context,
        integrations::{host_definition::HUB, native, pending},
        model::State,
        storage::Store,
    },
};
use std::path::Path;

/// The caller holds the checkout's publication lease. A missing or unverifiable
/// source leaves the ordinary review in place. Never edit an existing file.
pub(in crate::review::integrations) fn seed_workspace(
    context: &Context,
    state: &State,
    evaluator: &Evaluator,
) -> Result<(), Error> {
    let root = Path::new(&context.project_root);
    if !state.settings.enabled() || evaluator.codex_prefixes().is_empty() {
        return Ok(());
    }
    let Some(main) = ManagedRoots::verified_project(root) else {
        return Ok(());
    };
    let changes = super::plan(root, &state.operator, evaluator.codex_prefixes())?;
    if !super::unpublished(&changes) || changes.iter().any(|file| file.before.is_some()) {
        return Ok(());
    }
    let paths = changes
        .iter()
        .map(|file| file.path.as_str())
        .collect::<Vec<_>>();
    if super::ignored(&main, &paths).len() != paths.len()
        || super::ignored(root, &paths).len() != paths.len()
        || !matches_project(&main, root, state, &changes).unwrap_or(false)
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

fn matches_project(
    main: &Path,
    root: &Path,
    state: &State,
    changes: &[files::Change],
) -> Result<bool, Error> {
    let (source, upgrade) = Store::inspect(main)?.read_diagnostic_checkpoint()?;
    source.check_operations()?;
    if upgrade
        || Path::new(&source.project_root) != main
        || !source.settings.enabled()
        || pending(&source.operator)?.is_some()
        || pending(&state.operator)?.is_some()
    {
        return Ok(false);
    }
    let (Some(parent), Some(child)) = (
        registration(&source.operator)?,
        registration(&state.operator)?,
    ) else {
        return Ok(false);
    };
    let Some(definition) = child.definition.as_ref() else {
        return Ok(false);
    };
    if definition.host() != &HUB
        || !definition.covers("codex")
        || parent.definition != child.definition
        || parent.binary != child.binary
        || !definition.pinned_to(&child.binary)
    {
        return Ok(false);
    }
    for folder in [main, root] {
        if files::read(folder, HUB.path)?.as_ref() != Some(&definition.shared)
            || files::read(folder, HUB.local_path)?.as_ref() != Some(&definition.local)
            || native::published_hooks(folder, "codex", &child.binary, &[])? != Some(true)
        {
            return Ok(false);
        }
    }
    for file in changes {
        if files::read(main, &file.path)? != file.after {
            return Ok(false);
        }
    }
    Ok(review::files::digest(main)? == review::files::digest(root)?)
}
