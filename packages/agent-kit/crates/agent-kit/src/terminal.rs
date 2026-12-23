//! Reviewed interactive CLI launch syntax, folder trust and terminal observations.
pub mod claude;
#[cfg(target_os = "macos")]
pub mod claude_hooks;
pub mod codex;
pub mod codex_trust;
pub mod folder_trust;
mod provider;
pub mod stream;

pub use provider::{Capabilities, Capability, NAMES, Provider, unsupported};
pub(crate) use provider::{Integration, Observation, launch_capabilities};

/// Why an observable interactive terminal cannot take a new turn now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalBusy {
    /// A permission, confirmation or choice prompt is on screen.
    Prompt,
    /// The latest screen update shows a running turn.
    Working,
    /// The latest screen update shows no marker, while the terminal's
    /// progress report says a turn runs. This cannot show that a prompt
    /// drawn earlier in the turn was answered.
    Running,
    /// The latest screen update shows no recognizable input prompt.
    Unknown,
}

impl TerminalBusy {
    #[must_use]
    pub fn state(self) -> &'static str {
        match self {
            Self::Prompt => "waiting_prompt",
            Self::Working | Self::Running => "working",
            Self::Unknown => "unknown",
        }
    }

    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::Prompt => "the agent is waiting on a prompt that only its user answers",
            Self::Working | Self::Running => "the agent is running a turn",
            Self::Unknown => "the terminal output does not show the agent waiting for input",
        }
    }
}

/// Screen classification for a terminal the caller can positively observe.
pub trait TerminalScreen: Sync {
    fn progress_report_max(&self) -> usize;
    fn progress(&self, bytes: &[u8]) -> Option<bool>;
    fn frame_start(&self, output: &[u8]) -> usize;
    /// Check whether the latest observed terminal output is ready for input.
    ///
    /// # Errors
    /// Returns the reason input cannot safely be delivered.
    fn input_ready(&self, output: &[u8], running: bool) -> std::result::Result<(), TerminalBusy>;
    fn prompt_kind(&self, output: &[u8]) -> &'static str;
    fn excerpt(&self, output: &[u8]) -> String;
    fn interrupted(&self, output: &[u8]) -> bool;
    /// The choice question on `screen`, the terminal's current screen as plain
    /// text, or `None` when it shows no whole question.
    fn question(&self, screen: &str) -> Option<Question> {
        let _ = screen;
        None
    }
}

/// A question an agent asks with numbered options, as its screen shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub text: String,
    pub options: Vec<Choice>,
    /// The index of the option Enter would choose.
    pub highlighted: usize,
    /// Several options can be chosen before submitting.
    pub multi_select: bool,
}

/// One option of a [`Question`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    pub description: String,
    /// Choosing it opens a text field instead of answering.
    pub free_text: bool,
}

/// The bytes that enter `prompt` as one pasted turn and submit it. Only
/// newlines and tabs are allowed as controls, so a message can never send a
/// key press that answers a prompt.
#[must_use]
pub fn submission(prompt: &str) -> Option<Vec<u8>> {
    if prompt.trim().is_empty()
        || prompt
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        return None;
    }
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend_from_slice(prompt.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~\r");
    Some(bytes)
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}
impl Error {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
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
