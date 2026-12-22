//! Reviewed interactive CLI launch syntax, folder trust and terminal observations.
pub mod claude;
#[cfg(target_os = "macos")]
pub mod claude_hooks;
pub mod codex;
pub mod codex_trust;
pub mod folder_trust;
pub mod stream;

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

/// CLI integrations with reviewed native foreground protocols.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provider {
    Codex,
    Claude,
    Gemini,
    Agy,
    CopilotCli,
    Opencode,
}

impl Provider {
    pub const ALL: [Self; 6] = [
        Self::Codex,
        Self::Claude,
        Self::Gemini,
        Self::Agy,
        Self::CopilotCli,
        Self::Opencode,
    ];
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }
    #[must_use]
    pub fn from_client(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|p| p.client_names().contains(&name))
    }
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
            Self::Agy => "agy",
            Self::CopilotCli => "copilot-cli",
            Self::Opencode => "opencode",
        }
    }
    #[must_use]
    pub const fn program(self) -> &'static str {
        if matches!(self, Self::CopilotCli) {
            "copilot"
        } else {
            self.id()
        }
    }
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Gemini => "Gemini CLI",
            Self::Agy => "Antigravity CLI",
            Self::CopilotCli => "GitHub Copilot CLI",
            Self::Opencode => "OpenCode",
        }
    }
    #[must_use]
    pub const fn client_names(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &["codex", "codex-mcp-client"],
            Self::Claude => &["claude-code"],
            Self::Gemini => &["gemini-cli", "gemini"],
            Self::Agy => &["antigravity", "antigravity-cli", "agy"],
            Self::CopilotCli => &["copilot-cli", "github-copilot-cli"],
            Self::Opencode => &["opencode"],
        }
    }
    #[must_use]
    pub const fn supports_resume(self) -> bool {
        !matches!(self, Self::Claude)
    }
    #[must_use]
    pub const fn observable(self) -> bool {
        matches!(self, Self::Claude | Self::Codex)
    }
    #[must_use]
    pub fn screen(self) -> Option<&'static dyn TerminalScreen> {
        match self {
            Self::Claude => Some(&claude::ClaudeScreen),
            _ => None,
        }
    }
    /// Only apply after the caller verifies that its external policy is active.
    #[must_use]
    pub const fn automatic_mode(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Claude => Some(&["--permission-mode", "auto"]),
            _ => None,
        }
    }
    #[must_use]
    pub const fn folder_trust(self) -> Option<folder_trust::FolderTrust> {
        use folder_trust::FolderTrust;
        match self {
            Self::Gemini => Some(FolderTrust::GeminiEnvironment),
            Self::Agy => Some(FolderTrust::AntigravitySettings),
            Self::CopilotCli => Some(FolderTrust::AgentOnly),
            Self::Opencode => Some(FolderTrust::NotAsked),
            Self::Claude | Self::Codex => None,
        }
    }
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

/// The recorded CLI executable for an identified local agent.
#[must_use]
pub fn terminal_program(kind: &str) -> Option<&'static str> {
    if let Some(provider) = Provider::from_id(kind) {
        return Some(provider.program());
    }
    let host = crate::surface(kind)?;
    match host.executables {
        [program] => Some(program),
        // Kiro's editor and CLI share a configuration surface. Use the
        // vendor's distinct CLI name for explicit terminal launches only.
        [] if kind == "kiro" => Some("kiro-cli"),
        _ => None,
    }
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
    let provider = Provider::from_id(kind);
    let mut argv = vec![program.to_owned()];
    match kind {
        "gemini" => argv.push("--screen-reader".into()),
        "cline-cli" => argv.push("-i".into()),
        "kiro" => argv.push("chat".into()),
        _ => {}
    }
    if let Some(model) = model {
        let flag = (provider.is_some() || matches!(kind, "qwen" | "kimi" | "cline-cli" | "kiro"))
            .then_some("--model=");
        let Some(flag) = flag else {
            return Err(Error::new(
                "agent_capability",
                "omit model and select it in the agent terminal; this CLI launch has no reviewed model flag",
            ));
        };
        argv.push(format!("{flag}{model}"));
    }
    let syntax = match kind {
        "claude" | "codex" | "cline-cli" | "droid" | "kiro" => {
            PromptSyntax::PositionalAfterSeparator
        }
        "gemini" | "agy" | "qwen" => PromptSyntax::FlagEquals(INTERACTIVE_PROMPT),
        "copilot-cli" => PromptSyntax::FlagEquals("--interactive="),
        "opencode" => PromptSyntax::FlagEquals("--prompt="),
        _ => PromptSyntax::Manual,
    };
    let pending_prompt = prompt.filter(|&prompt| {
        match syntax {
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

use serde::Serialize;
use std::collections::BTreeMap;
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Capability {
    pub status: &'static str,
    pub reason: &'static str,
}
pub type Capabilities = BTreeMap<&'static str, Capability>;
/// Every capability an adapter can advertise, in the order the specs list them.
pub const NAMES: [&str; 9] = [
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

#[must_use]
pub fn unsupported() -> Capabilities {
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

impl Provider {
    #[must_use]
    pub fn capabilities(self, connected: bool) -> Capabilities {
        if self == Self::Codex {
            let mut capabilities = unsupported();
            for name in ["terminal_launch", "terminal_resume"] {
                capabilities.insert(
                    name,
                    Capability {
                        status: "available",
                        reason: "Verified explicit-checkout terminal launch/resume syntax.",
                    },
                );
            }
            capabilities.insert(
                "terminal_message",
                Capability {
                    status: "available",
                    reason: "A terminal can receive a new turn only while Codex reports that it is idle.",
                },
            );
            for name in ["inspect", "reconcile"] {
                capabilities.insert(
                name,
                Capability {
                    status: if connected { "available" } else { "unavailable" },
                    reason: "Requires an explicit local Codex control socket and a validated protocol response.",
                },
            );
            }
            for name in ["start", "turn_start", "turn_message", "archive"] {
                capabilities.insert(
                name,
                Capability {
                    status: "unverified",
                    reason: "The protocol adapter exists; live host environment, approvals and UI acceptance are not established.",
                },
            );
            }
            return capabilities;
        }
        let mut capabilities = unsupported();
        capabilities.insert(
            "terminal_launch",
            Capability {
                status: "available",
                reason: "Verified fresh-session terminal launch syntax.",
            },
        );
        if self == Self::Claude {
            capabilities.insert(
            "terminal_message",
            Capability {
                status: "available",
                reason: "A terminal can receive a new turn only while its output shows Claude Code waiting for input.",
            },
        );
        }
        capabilities
    }
    /// Positional resume syntax before the checkout and verified thread ID.
    #[must_use]
    pub const fn resume_prefix(self) -> Option<[&'static str; 2]> {
        match self {
            Self::Codex => Some(["resume", "-C"]),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::submission;

    #[test]
    fn submissions_paste_text_and_refuse_key_presses() {
        assert_eq!(
            submission("Fix it\n\tnow").unwrap(),
            b"\x1b[200~Fix it\n\tnow\x1b[201~\r"
        );
        for refused in ["", "  \n", "1\r", "go\x1b[201~\r1", "\x03", "y\u{7f}"] {
            assert_eq!(submission(refused), None, "{refused:?}");
        }
    }
}
