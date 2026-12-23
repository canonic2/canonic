//! Process launch plans, native supervision and bounded readiness/log adapters.

#[cfg(unix)]
pub(crate) mod controller;
pub(crate) mod model;
pub(crate) use canonic_hub_execution::process::native;
#[cfg(target_os = "macos")]
pub(crate) mod ownership;
pub(crate) mod plan;
#[cfg(unix)]
pub(crate) use canonic_hub_execution::process::probes;
pub(crate) use canonic_hub_execution::process::sandbox;
#[cfg(unix)]
pub(crate) use canonic_hub_execution::process::working_directory;
#[cfg(unix)]
mod supervisor;
pub(crate) mod temporary;
#[cfg(unix)]
pub(crate) use crate::execution::process::supervisor::guard_elsewhere;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use canonic_hub_execution::process::process as command;
pub(crate) mod terminal;
#[cfg(test)]
#[cfg(unix)]
mod tests;

#[cfg(not(unix))]
use crate::workspaces::model::Error;
use crate::workspaces::model::Result;
use std::path::Path;

pub(crate) fn guard(plan: &Path, service: &str) -> Result<()> {
    #[cfg(unix)]
    return supervisor::run(plan, service);
    #[cfg(not(unix))]
    {
        let _ = (plan, service);
        Err(Error::new(
            "runtime_platform",
            "native runtime requires macOS",
        ))
    }
}

pub(crate) fn digest(value: &impl serde::Serialize) -> Result<String> {
    Ok(crate::interface::hash::digest(
        &crate::workspaces::storage::encode(value)?,
    ))
}
