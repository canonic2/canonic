//! Supply reviewed checkout receipts and Hub's exact sandboxed command.
use super::trust;
use crate::execution::process::{self, model::Command as Launch, plan::MAX_ARGUMENT_BYTES};
use crate::integrations::agent_config::publication::checkout::codex_hook_slots;
use crate::workspaces::{Result, project};
use canonic_agent_kit::control::hooks;
use std::{collections::BTreeMap, path::Path};
pub(crate) fn prepare(
    root: &Path,
    launch: &mut Launch,
    inherited: &BTreeMap<String, String>,
    relayed: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let root = project::root_of(root);
    let checkout = &launch.cwd.path;

    let args = hooks::prepare(
        &hooks::Launch {
            root,
            checkout,
            environment: &launch.environment,
            inherited,
            relayed,
            argument_limit: MAX_ARGUMENT_BYTES,
            client: "canonic-hub",
            version: env!("CARGO_PKG_VERSION"),
        },
        || trust::reviewed(root, checkout),
        |source| codex_hook_slots(source, checkout).ok(),
        |arguments| {
            let mut probe = launch.clone();
            probe.arguments = arguments;
            process::command(&probe).ok()
        },
        cancelled,
    )
    .map_err(super::super::protocol::host_error)?;
    launch.arguments.splice(..0, args);
    Ok(())
}
