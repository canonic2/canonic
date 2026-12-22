//! Adapter capabilities and terminal launch commands, without host autodiscovery.

use super::model::{Agent, Capabilities};
use crate::workspaces::{Error, Result};
use std::path::Path;

#[cfg(all(unix, any(test, target_os = "macos")))]
pub(crate) use canonic_agent_kit::terminal::terminal_program;
pub(crate) use canonic_agent_kit::terminal::{PROMPT_LIMIT, unsupported};
/// The capabilities of `kind`; `connected` reflects an open host connection.
pub(crate) fn capabilities(kind: &str, connected: bool) -> Result<Capabilities> {
    Ok(super::adapter(kind)?.capabilities(connected))
}

pub(crate) fn is_available(capabilities: &Capabilities, name: &str) -> bool {
    capabilities
        .get(name)
        .is_some_and(|capability| capability.status == "available")
}

pub(crate) fn available(capabilities: &Capabilities, name: &str) -> Result<()> {
    if is_available(capabilities, name) {
        return Ok(());
    }
    let reason = capabilities
        .get(name)
        .map_or("Unknown host capability.", |c| c.reason);
    let mut error = Error::new(
        "agent_capability",
        format!("{name}: {reason} Use the terminal launch command instead."),
    );
    error.context.insert("capability".into(), name.into());
    Err(error)
}

pub(crate) fn shell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(all(unix, any(test, target_os = "macos")))]
pub(crate) fn terminal_invocation<'a>(
    kind: &str,
    model: Option<&str>,
    prompt: Option<&'a str>,
) -> Result<canonic_agent_kit::terminal::TerminalInvocation<'a>> {
    canonic_agent_kit::terminal::terminal_invocation(
        kind,
        model,
        prompt,
        crate::execution::process::plan::MAX_ARGUMENT_BYTES,
    )
    .map_err(|e| Error::new(e.code, e.message))
}
/// A quoted terminal command that runs `kind` in the workspace's `checkout`,
/// resuming `agent`'s verified host thread where the adapter supports it.
/// The command never contains a prompt.
pub(crate) fn terminal_command(
    kind: &str,
    address: &str,
    root: &Path,
    checkout: &Path,
    agent: Option<&Agent>,
    model: Option<&str>,
) -> Result<String> {
    let prefix = format!(
        "hub --project {} -w {}",
        shell(&crate::workspaces::project::root_of(root).to_string_lossy()),
        shell(address)
    );
    super::adapter(kind)?.terminal_command(&prefix, root, checkout, agent, model)
}

pub(crate) fn validate(model: Option<&str>, prompt: Option<&str>) -> Result<()> {
    canonic_agent_kit::terminal::validate(model, prompt).map_err(|e| Error::new(e.code, e.message))
}
