//! Adapter capabilities and terminal launch commands, without host autodiscovery.

use super::model::{Agent, Capabilities, Capability};
use crate::workspaces::{Error, Result};
use std::path::Path;

/// Every capability an adapter can advertise, in the order the specs list them.
pub(crate) const NAMES: [&str; 9] = [
    "terminal_launch",
    "terminal_resume",
    "terminal_message",
    "start",
    "inspect",
    "reconcile",
    "turn_start",
    "turn_message",
    "archive",
];

/// The largest prompt any adapter accepts; an adapter may advertise less.
pub(crate) const PROMPT_LIMIT: usize = 128 * 1024;

pub(crate) fn unsupported() -> Capabilities {
    NAMES
        .into_iter()
        .map(|name| {
            (
                name,
                Capability {
                    status: "unsupported",
                    reason: "This adapter does not provide this host capability.",
                },
            )
        })
        .collect()
}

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

/// How an interactive CLI accepts an initial prompt at launch.
#[cfg(all(unix, any(test, target_os = "macos")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptSyntax {
    /// Pass `-- <prompt>` as a positional argument.
    PositionalAfterSeparator,
    /// Pass `<flag><prompt>` (for example `--prompt-interactive=<prompt>`).
    FlagEquals(&'static str),
    /// Return `pending_prompt` for the operator to enter manually after attaching.
    Manual,
}

/// The recorded CLI executable for an identified local agent.
#[cfg(all(unix, any(test, target_os = "macos")))]
pub(crate) fn terminal_program(kind: &str) -> Option<&'static str> {
    if let Ok(adapter) = super::adapter(kind)
        && let Some(program) = adapter.terminal_program()
    {
        return Some(program);
    }
    let host = crate::integrations::hosts::get(kind)?;
    match host.executables {
        [program] => Some(program),
        // Kiro's editor and CLI share a configuration surface. Use the
        // vendor's distinct CLI name for explicit terminal launches only.
        [] if kind == "kiro" => Some("kiro-cli"),
        _ => None,
    }
}

/// The local CLI launch and any first prompt the user must enter after attaching.
#[cfg(all(unix, any(test, target_os = "macos")))]
pub(crate) struct TerminalInvocation<'a> {
    pub argv: Vec<String>,
    pub pending_prompt: Option<&'a str>,
}

#[cfg(all(unix, any(test, target_os = "macos")))]
pub(crate) fn terminal_invocation<'a>(
    kind: &str,
    model: Option<&str>,
    prompt: Option<&'a str>,
) -> Result<TerminalInvocation<'a>> {
    use crate::execution::process::plan::MAX_ARGUMENT_BYTES;
    const INTERACTIVE_PROMPT: &str = "--prompt-interactive=";

    validate(model, prompt)?;
    if prompt.is_some_and(|prompt| prompt.contains('\0')) {
        return Err(Error::new(
            "invocation",
            "terminal prompt contains a NUL byte",
        ));
    }
    let program = terminal_program(kind)
        .ok_or_else(|| Error::new("agent_capability", "unknown local terminal adapter"))?;
    let adapter = super::adapter(kind)?;
    let mut argv = vec![program.to_owned()];
    match kind {
        "gemini" => argv.push("--screen-reader".into()),
        "cline-cli" => argv.push("-i".into()),
        "kiro" => argv.push("chat".into()),
        _ => {}
    }
    if let Some(model) = model {
        let flag = adapter.terminal_model_flag().or_else(|| {
            matches!(kind, "gemini" | "qwen" | "kimi" | "cline-cli" | "kiro").then_some("--model=")
        });
        let Some(flag) = flag else {
            return Err(Error::new(
                "agent_capability",
                "omit model and select it in the agent terminal; this CLI launch has no reviewed model flag",
            ));
        };
        argv.push(format!("{flag}{model}"));
    }
    let syntax = if adapter.id() == kind {
        adapter.terminal_prompt_syntax()
    } else {
        match kind {
            "cline-cli" | "droid" | "kiro" => PromptSyntax::PositionalAfterSeparator,
            "gemini" | "qwen" => PromptSyntax::FlagEquals(INTERACTIVE_PROMPT),
            _ => PromptSyntax::Manual,
        }
    };
    let pending_prompt = prompt.filter(|&prompt| {
        match syntax {
            PromptSyntax::PositionalAfterSeparator if prompt.len() <= MAX_ARGUMENT_BYTES => {
                argv.extend(["--".into(), prompt.into()]);
            }
            PromptSyntax::FlagEquals(flag) if prompt.len() <= MAX_ARGUMENT_BYTES - flag.len() => {
                argv.push(format!("{flag}{prompt}"));
            }
            _ => return true,
        }
        false
    });
    Ok(TerminalInvocation {
        argv,
        pending_prompt,
    })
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

/// Validates a model name and prompt before any host effect.
pub(crate) fn validate(model: Option<&str>, prompt: Option<&str>) -> Result<()> {
    if model.is_some_and(|model| {
        model.trim().is_empty() || model.len() > 512 || model.chars().any(char::is_control)
    }) {
        return Err(Error::new(
            "invocation",
            "model must contain 1–512 bytes without controls",
        ));
    }
    if prompt.is_some_and(|prompt| prompt.trim().is_empty() || prompt.len() > PROMPT_LIMIT) {
        return Err(Error::new(
            "invocation",
            format!("prompt must contain 1–{PROMPT_LIMIT} UTF-8 bytes"),
        ));
    }
    Ok(())
}
