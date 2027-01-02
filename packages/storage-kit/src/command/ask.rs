//! Questions for the person at the terminal.

use super::{Error, Result};
use canonic_tui_kit::{picker::Choice, runtime::prompts};
use std::io::Write as _;

/// The longest path a person can type.
const PATH_BYTES: usize = 4096;

/// A person's answers. Every question ends in one or in [`Error::Cancelled`].
pub(super) trait Ask {
    /// Pick one of `choices` and return its ID. The first one is the default.
    fn choose(&mut self, title: &str, context: &str, choices: Vec<Choice>) -> Result<String>;
    fn text(&mut self, title: &str) -> Result<String>;
    /// Show `review` and go on only if the person accepts it.
    fn confirm(&mut self, review: &str) -> Result<()>;
}

pub(super) struct Terminal;

impl Ask for Terminal {
    fn choose(&mut self, title: &str, context: &str, choices: Vec<Choice>) -> Result<String> {
        let first = choices.first().map(|choice| choice.id.clone());
        prompts::choose_choices(title, context, choices, first.as_deref())?.ok_or(Error::Cancelled)
    }

    fn text(&mut self, title: &str) -> Result<String> {
        let mut text = String::new();
        match prompts::read(title, &mut text, false, PATH_BYTES, &mut |_| Ok(()))? {
            prompts::Answer::Submitted => Ok(text),
            prompts::Answer::Back | prompts::Answer::Cancelled => Err(Error::Cancelled),
        }
    }

    fn confirm(&mut self, review: &str) -> Result<()> {
        write!(
            std::io::stdout().lock(),
            "{}",
            prompts::setup::review(review)
        )?;
        let choices = vec![Choice::new("cancel", "Cancel"), Choice::new("move", "Move")];
        if self.choose("Move the settings?", "", choices)? == "move" {
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    }
}
