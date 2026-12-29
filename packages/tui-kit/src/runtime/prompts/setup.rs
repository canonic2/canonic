//! Common MCP setup interaction labels and safe final confirmation.
use super::{Host, Outcome, PickerPrompt};
use crate::{
    output::{Role, paint_ink, sanitize},
    picker::Choice,
    text::wrapped_prose,
    theme::{ColorMode, Presentation, Symbols},
};
use std::io;

/// Format a completed review for a terminal before opening its confirmation.
/// The first line names the task. Indented evidence stays under its parent.
/// Callers retain the original text for JSON, pipes and confirmation forms.
#[must_use]
pub fn review(text: &str) -> String {
    let width = crate::runtime::terminal_size().map_or(80, |(width, _)| width);
    review_with(text, width, super::presentation())
}

/// Render the same inert review at a specific width and color profile.
#[must_use]
pub fn review_with(text: &str, width: u16, profile: Presentation) -> String {
    if profile.colors == ColorMode::NoColor {
        let mut plain = sanitize(text);
        if !plain.ends_with('\n') {
            plain.push('\n');
        }
        return plain;
    }
    let mut result = String::new();
    let width = width.clamp(12, 120);
    let bullet = if profile.symbols == Symbols::Ascii {
        "- "
    } else {
        "• "
    };
    for (index, line) in sanitize(text).lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        let nested = indent > 2;
        let prefix = if index == 0 {
            String::new()
        } else if nested {
            " ".repeat(indent.min(8))
        } else {
            Role::Accent.paint(profile, bullet)
        };
        let cells = if index == 0 {
            0
        } else if nested {
            indent.min(8)
        } else {
            2
        };
        let room = width.saturating_sub(u16::try_from(cells).unwrap_or(0));
        for (row, part) in wrapped_prose(&line[indent..], room).iter().enumerate() {
            if row == 0 {
                result.push_str(&prefix);
            } else {
                result.push_str(&" ".repeat(cells));
            }
            if index == 0 {
                result.push_str(&paint_ink(profile.tokens().info, part, true));
            } else {
                result.push_str(part);
            }
            result.push('\n');
        }
    }
    result
}

/// The operation selected before choosing agents. This conveys intent only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Install or repair the selected registrations.
    Install,
    /// Remove only owned registrations for the selected agents.
    Remove,
}

/// Build the common action page without acquiring the terminal.
/// # Errors
/// Returns invalid choice descriptors.
pub fn action_prompt() -> io::Result<PickerPrompt<'static>> {
    PickerPrompt::single(
        "MCP integration action",
        "Review changes before saving.",
        vec![
            Choice::new("install", "Install or repair"),
            Choice::new("remove", "Remove owned registrations"),
        ],
        Some("install"),
    )
}

/// Build the common agent page. Consumers supply supported agents, status,
/// disabled reasons and the appropriate saved/detected preselection.
/// # Errors
/// Duplicate IDs or no enabled agents return errors before terminal acquisition.
pub fn agent_prompt(
    choices: Vec<Choice>,
    marked: &[&str],
    remove: bool,
) -> io::Result<PickerPrompt<'static>> {
    let context = if remove {
        "Remove only this tool's entries from marked agents."
    } else {
        "Connect or repair marked agents. Leave the others unchanged."
    };
    PickerPrompt::multiple(
        "Select agents",
        context,
        choices,
        if remove { &[] } else { marked },
        1,
        "continue",
    )
}

/// Run the common agent page, returning no selection on cancellation.
/// # Errors
/// Invalid choices and terminal failures are returned.
pub fn agents(
    choices: Vec<Choice>,
    marked: &[&str],
    remove: bool,
) -> io::Result<Option<Vec<String>>> {
    let mut prompt = agent_prompt(choices, marked, remove)?;
    Ok(match Host::open(16)?.pick(&mut prompt)? {
        Outcome::Submitted(ids) => Some(ids),
        Outcome::Back | Outcome::Cancelled => None,
    })
}

/// Choose install/repair or removal; cancellation changes nothing.
/// # Errors
/// Returns terminal acquisition, input, rendering and restoration failures.
pub fn action() -> io::Result<Option<Action>> {
    Ok(match Host::open(12)?.pick(&mut action_prompt()?)? {
        Outcome::Submitted(ids) if ids.first().is_some_and(|id| id == "install") => {
            Some(Action::Install)
        }
        Outcome::Submitted(ids) if ids.first().is_some_and(|id| id == "remove") => {
            Some(Action::Remove)
        }
        _ => None,
    })
}

/// Confirm a printed setup plan with the common safe default.
/// # Errors
/// Returns terminal acquisition, input, rendering and restoration failures.
pub fn confirm_changes() -> io::Result<bool> {
    confirm("Only the changes above will be saved.")
}

/// Confirm an already printed complete review, defaulting to Cancel. The
/// consumer owns publication and must validate that the reviewed plan is current.
/// # Errors
/// Returns terminal acquisition, input, rendering and restoration failures.
pub fn confirm(context: &str) -> io::Result<bool> {
    Ok(
        matches!(Host::open(12)?.pick(&mut confirmation_prompt(context)?)?, Outcome::Submitted(ids) if ids.first().is_some_and(|id| id == "apply")),
    )
}

/// Build the safe final page for a consumer with an existing checkpoint owner.
/// # Errors
/// Returns invalid choice descriptors.
pub fn confirmation_prompt(context: &str) -> io::Result<PickerPrompt<'_>> {
    PickerPrompt::single(
        "Apply MCP setup?",
        context,
        vec![
            Choice::new("cancel", "Cancel"),
            Choice::new("apply", "Apply reviewed changes"),
        ],
        Some("cancel"),
    )
}
