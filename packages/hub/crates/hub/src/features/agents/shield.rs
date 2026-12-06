//! Compatibility for launch inputs from versions that supplied Shield presets.

use crate::workspaces::{Error, Result};
use std::collections::BTreeMap;

pub(crate) const TOKEN_ENV: &str = "SHIELD_LAUNCH_TOKEN";
pub(crate) const HANDOFF_ENV: &str = "HUB_SHIELD_LAUNCH_REF";
const LAUNCH_ENV: [&str; 2] = [TOKEN_ENV, HANDOFF_ENV];

/// Refuse a requested environment that carries a retired Shield launch reference.
pub(crate) fn refuse_launch_environment(environment: &BTreeMap<String, String>) -> Result<()> {
    if LAUNCH_ENV.iter().any(|key| environment.contains_key(*key)) {
        Err(retired())
    } else {
        Ok(())
    }
}

/// Drop inherited Shield launch references before an environment reaches a command.
pub(crate) fn strip_launch_environment(environment: &mut BTreeMap<String, String>) {
    for key in LAUNCH_ENV {
        environment.remove(key);
    }
}

pub(crate) fn retired() -> Error {
    Error::new(
        "shield_mode_retired",
        "Shield policy is selected in Shield. Omit the launch mode and review the project policy there.",
    )
}

pub(crate) fn validate_mode(mode: Option<&str>) -> Result<()> {
    match mode {
        None | Some("default") => Ok(()),
        Some(_) => Err(retired()),
    }
}
