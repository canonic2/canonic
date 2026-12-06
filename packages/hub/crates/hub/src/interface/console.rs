//! Shared TUI prompts over zeroizing host-owned buffers for guided app setup.
use crate::integrations::mcp_options::Cancelled;
use anyhow::{Result, bail};
use canonic_tui_kit::runtime::prompts::{self, Answer};
use std::io::{self, IsTerminal};
use zeroize::Zeroizing;

const CANCELLED: Cancelled = Cancelled("Cancelled; any existing app and checkpoint are retained");

/// The terminal prompts. They hold no state; each one requires an
/// interactive terminal.
pub(crate) struct Console;
impl Console {
    pub(crate) fn require_interactive() -> Result<()> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            bail!(
                "App creation requires an interactive terminal. Rerun with --dry-run --json to get the terminal review command."
            );
        }
        Ok(())
    }
    pub(crate) fn secret(label: &str) -> Result<Zeroizing<String>> {
        Self::require_interactive()?;
        let mut text = Zeroizing::new(String::new());
        match prompts::read(label, &mut text, true, 8192, &mut |_| Ok(()))? {
            Answer::Submitted => Ok(text),
            Answer::Back | Answer::Cancelled => bail!(CANCELLED),
        }
    }
    fn confirm_choice(label: &str) -> Result<Option<bool>> {
        Self::require_interactive()?;
        match prompts::select(label, vec!["No".into(), "Yes".into()], Some(0))? {
            prompts::Selection::Selected(index) => Ok(Some(index == 1)),
            prompts::Selection::Back => Ok(None),
            prompts::Selection::Cancelled => bail!(CANCELLED),
        }
    }
    pub(crate) fn confirm(label: &str) -> Result<bool> {
        Ok(Self::confirm_choice(label)?.ok_or(CANCELLED)?)
    }
}
