//! Questions for the person at the terminal.

use crate::{Error, Result};
use canonic_connection_kit_store::ENTRY_BYTES;
use canonic_tui_kit::{picker::Choice, runtime::prompts};
use std::io::Write as _;
use zeroize::Zeroizing;

/// A person's answers. Every question ends in one or in [`Error::Cancelled`].
pub(super) trait Ask {
    /// Pick one of `choices` and return its ID.
    fn choose(&mut self, title: &str, context: &str, choices: Vec<Choice>) -> Result<String>;
    fn text(&mut self, title: &str) -> Result<String>;
    /// Read something the terminal must not show.
    fn secret(&mut self, title: &str) -> Result<Zeroizing<String>>;
    /// Show `review` and go on only if the person accepts it.
    fn confirm(&mut self, review: &str, question: &str, accept: &str) -> Result<()>;
    fn say(&mut self, text: &str) -> Result<()>;
}

pub(super) struct Terminal;

impl Ask for Terminal {
    fn choose(&mut self, title: &str, context: &str, choices: Vec<Choice>) -> Result<String> {
        let first = choices.first().map(|choice| choice.id.clone());
        prompts::choose_choices(title, context, choices, first.as_deref())?.ok_or(Error::Cancelled)
    }

    fn text(&mut self, title: &str) -> Result<String> {
        let mut text = String::new();
        read(title, &mut text, false)?;
        Ok(text)
    }

    fn secret(&mut self, title: &str) -> Result<Zeroizing<String>> {
        let mut secret = Zeroizing::new(String::new());
        read(title, &mut secret, true)?;
        Ok(secret)
    }

    fn confirm(&mut self, review: &str, question: &str, accept: &str) -> Result<()> {
        self.say(review)?;
        let choices = vec![
            Choice::new("cancel", "Cancel"),
            Choice::new("accept", accept),
        ];
        // The first choice is the default, so a stray Enter accepts nothing.
        if self.choose(question, "", choices)? == "accept" {
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    }

    fn say(&mut self, text: &str) -> Result<()> {
        write!(std::io::stdout().lock(), "{}", prompts::setup::review(text))?;
        Ok(())
    }
}

/// Anything typed may go to the credential store, so its limit applies.
fn read(title: &str, text: &mut String, hidden: bool) -> Result<()> {
    match prompts::read(title, text, hidden, ENTRY_BYTES, &mut |_| Ok(()))? {
        prompts::Answer::Submitted => Ok(()),
        prompts::Answer::Back | prompts::Answer::Cancelled => Err(Error::Cancelled),
    }
}
