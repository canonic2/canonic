//! Terminal observations and input encoding, independent of the provider catalog.
pub mod claude;
#[cfg(target_os = "macos")]
pub mod claude_hooks;
pub mod codex;
pub mod codex_trust;
#[cfg(all(feature = "runtime", unix))]
pub mod display;
pub mod folder_trust;
pub mod lifetime;
pub mod output;
mod question;
pub use question::{Answer, AnswerError, AnswerKey, Choice, Question};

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

/// A terminal's current screen, as a terminal emulator renders its output.
/// Both texts hold the visible rows, one line each, without trailing spaces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    pub text: String,
    /// The same rows with spaces in place of what is drawn faint.
    pub bright: String,
}

impl Rendered {
    /// Builds a screen from its rows of cells: the text of each, empty for a
    /// blank one, and whether it is drawn faint. Leave out the second cell of
    /// a wide character.
    pub fn from_rows<'a, R>(rows: impl IntoIterator<Item = R>) -> Self
    where
        R: IntoIterator<Item = (&'a str, bool)>,
    {
        let mut screen = Self::default();
        for row in rows {
            let (mut text, mut bright) = (String::new(), String::new());
            for (cell, faint) in row {
                let cell = if cell.is_empty() { " " } else { cell };
                text.push_str(cell);
                bright.push_str(if faint { " " } else { cell });
            }
            for (lines, row) in [(&mut screen.text, text), (&mut screen.bright, bright)] {
                lines.push_str(row.trim_end());
                lines.push('\n');
            }
        }
        screen
    }
}

/// What ends a rendered screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Layout {
    /// The text of an open dialog that asks for a decision.
    Dialog(String),
    /// The box that takes the next message. No dialog is open while it shows.
    InputBox {
        /// Whether the agent waits for a new turn, or `None` when only the
        /// latest output can tell.
        ready: Option<std::result::Result<(), TerminalBusy>>,
        /// Whether the turn above the box was interrupted.
        interrupted: bool,
    },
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
    /// The dialog or the input box that ends `screen`, or `None` when it shows
    /// neither for certain.
    fn layout(&self, screen: &Rendered) -> Option<Layout> {
        let _ = screen;
        None
    }
    /// What the terminal shows after `output`, its recent bytes, which leave
    /// `screen` where the caller renders them. An update draws only what
    /// changed, so the latest one can leave out a dialog or an input box that
    /// is still on screen.
    ///
    /// # Errors
    /// The terminal shows anything but an idle agent.
    fn shown(
        &self,
        output: &[u8],
        running: bool,
        screen: Option<&Rendered>,
    ) -> std::result::Result<(), TerminalBusy> {
        let latest = self.input_ready(output, running);
        let Some(screen) = screen else {
            return latest;
        };
        match self.layout(screen) {
            Some(Layout::Dialog(_)) => Err(TerminalBusy::Prompt),
            // A box that looks idle never outweighs a latest update that
            // reads as running.
            Some(Layout::InputBox {
                ready: Some(ready), ..
            }) if ready == Err(TerminalBusy::Working) || latest != Err(TerminalBusy::Running) => {
                ready
            }
            None if matches!(latest, Err(TerminalBusy::Running | TerminalBusy::Unknown))
                && self.question(&screen.text).is_some() =>
            {
                Err(TerminalBusy::Prompt)
            }
            _ => latest,
        }
    }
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
    #[must_use]
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
