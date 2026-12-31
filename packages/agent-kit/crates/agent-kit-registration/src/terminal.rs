//! Reviewed interactive CLI launch syntax, folder trust and terminal observations.
pub use canonic_agent_kit_terminal::terminal::*;
#[cfg(feature = "runtime")]
pub mod input;
mod provider;
pub mod stream;
mod watch;

pub use watch::{ScreenWatch, Transition};

pub use provider::{Capabilities, Capability, NAMES, Provider, unsupported};
pub(crate) use provider::{Integration, Observation, launch_capabilities};

pub const PROMPT_LIMIT: usize = 128 * 1024;
/// How an interactive CLI accepts an initial prompt at launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptSyntax {
    /// Pass `-- <prompt>` as a positional argument.
    PositionalAfterSeparator,
    /// Pass `<flag><prompt>` (for example `--prompt-interactive=<prompt>`).
    FlagEquals(&'static str),
    /// Return `pending_prompt` for the operator to enter manually after attaching.
    Manual,
}

/// Reviewed syntax for one interactive CLI. Discovery and explicit launch
/// are independent, since a program name may also identify unrelated tools.
#[derive(Clone, Copy)]
pub(crate) struct Launch {
    pub(crate) program: &'static str,
    pub(crate) arguments: &'static [&'static str],
    pub(crate) model_flag: Option<&'static str>,
    pub(crate) prompt: PromptSyntax,
}

/// The recorded CLI executable for an identified local agent.
#[must_use]
pub fn terminal_program(kind: &str) -> Option<&'static str> {
    Some(crate::hosts::get(kind)?.launch?.program)
}

/// The local CLI launch and any first prompt the user must enter after attaching.
pub struct TerminalInvocation<'a> {
    pub argv: Vec<String>,
    pub pending_prompt: Option<&'a str>,
}

/// Prepare a CLI argument vector and any prompt requiring later delivery.
///
/// # Errors
/// Returns an error for invalid input, an unknown adapter or unsupported launch syntax.
pub fn terminal_invocation<'a>(
    kind: &str,
    model: Option<&str>,
    prompt: Option<&'a str>,
    max_argument_bytes: usize,
) -> Result<TerminalInvocation<'a>, Error> {
    validate(model, prompt)?;
    if prompt.is_some_and(|prompt| prompt.contains('\0')) {
        return Err(Error::new(
            "invocation",
            "terminal prompt contains a NUL byte",
        ));
    }
    let launch = crate::hosts::get(kind)
        .and_then(|host| host.launch)
        .ok_or_else(|| Error::new("agent_capability", "unknown local terminal adapter"))?;
    let mut argv = vec![launch.program.to_owned()];
    argv.extend(launch.arguments.iter().map(|arg| (*arg).to_owned()));
    if let Some(model) = model {
        let Some(flag) = launch.model_flag else {
            return Err(Error::new(
                "agent_capability",
                "omit model and select it in the agent terminal; this CLI launch has no reviewed model flag",
            ));
        };
        argv.push(format!("{flag}{model}"));
    }
    let pending_prompt = prompt.filter(|&prompt| {
        match launch.prompt {
            PromptSyntax::PositionalAfterSeparator if prompt.len() <= max_argument_bytes => {
                argv.extend(["--".into(), prompt.into()]);
            }
            PromptSyntax::FlagEquals(flag)
                if prompt.len() <= max_argument_bytes.saturating_sub(flag.len()) =>
            {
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

/// Validates a model name and prompt before any host effect.
///
/// # Errors
/// Returns an error for an invalid model name or an oversized prompt.
pub fn validate(model: Option<&str>, prompt: Option<&str>) -> Result<(), Error> {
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

#[cfg(test)]
mod tests;

/// Foreground protocol selected by the host catalog.
#[cfg(feature = "relay")]
#[derive(Clone, Copy)]
pub enum Protocol {
    Claude,
    Codex,
    Antigravity {
        config: canonic_agent_kit_protocol::AcpConfig,
        questions: bool,
    },
    Acp(canonic_agent_kit_protocol::AcpConfig),
}

#[cfg(feature = "relay")]
impl Provider {
    #[must_use]
    pub const fn protocol(self) -> Protocol {
        self.integration().protocol
    }
}
