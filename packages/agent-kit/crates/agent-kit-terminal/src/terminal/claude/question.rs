//! Claude Code's choice question (`AskUserQuestion`), read from its screen.
use crate::terminal::{Choice, Question};

/// The control that ends a choice question. Permission prompts and folder
/// trust use other controls, so this never reads one of those as a question.
const FOOTER: &str = "enter to select";
/// A question ends the screen. Only a few status lines can follow its footer.
const LINES_BELOW: usize = 6;
const POINTER: char = '❯';

/// The question `screen`, a terminal's current screen as plain text, is
/// asking, or `None` unless a whole one is visible.
#[must_use]
pub fn question(screen: &str) -> Option<Question> {
    let lines: Vec<&str> = screen.lines().collect();
    let (footer, _) = lines
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, line)| !line.trim().is_empty())
        .take(LINES_BELOW + 1)
        .find(|(_, line)| line.to_lowercase().contains(FOOTER))?;
    // The agent's own text can quote a dialog. The input box, a permission
    // prompt or a running turn below it is what a key would really reach.
    if lines[footer + 1..].iter().any(|line| is_control(line)) {
        return None;
    }
    // A live question always highlights one option, which tells the options'
    // column from that of a numbered list inside a description.
    let (pointer, column) = lines[..footer]
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(index, line)| Some((index, Row::parse(line)?)))
        .find(|(_, row)| row.highlighted)
        .map(|(index, row)| (index, row.column))?;
    let first = lines[..=pointer].iter().rposition(|line| {
        Row::parse(line).is_some_and(|row| row.number == 1 && row.column == column)
    })?;
    let text = heading(&lines[..first])?;
    let mut options: Vec<Choice> = Vec::new();
    let mut highlighted = None;
    let mut multi_select = false;
    // A blank line or a rule ends the text that belongs to an option.
    let mut describing = false;
    for line in &lines[first..footer] {
        let row =
            Row::parse(line).filter(|row| row.column == column && row.number == options.len() + 1);
        if let Some(row) = row {
            let (checkbox, label) = checkbox(row.text);
            multi_select |= checkbox;
            if row.highlighted {
                highlighted = Some(options.len());
            }
            options.push(Choice {
                label: column_text(label).to_owned(),
                description: String::new(),
                free_text: label.to_lowercase().starts_with("type something"),
            });
            describing = true;
        } else if line.trim().is_empty() || is_rule(line) {
            describing = false;
        } else if describing && let Some(option) = options.last_mut() {
            if !option.description.is_empty() {
                option.description.push(' ');
            }
            option.description.push_str(column_text(line));
        }
    }
    (options.len() > 1).then_some(Question {
        text,
        options,
        highlighted: highlighted?,
        multi_select,
    })
}

/// Whether a line belongs to another part of the interface that takes input
/// or shows a running turn.
fn is_control(line: &str) -> bool {
    let line = line.to_lowercase();
    line.contains(POINTER)
        || super::is_elicitation(&line)
        || [
            super::PROMPT_MARKERS,
            super::WORKING_MARKERS,
            super::IDLE_MARKERS,
        ]
        .into_iter()
        .flatten()
        .any(|marker| line.contains(marker))
}

/// Whether a line starts a numbered option.
pub(super) fn is_option(line: &str) -> bool {
    Row::parse(line).is_some()
}

/// A numbered option's first line.
struct Row<'a> {
    number: usize,
    /// Where the number starts, which separates an option from a numbered
    /// list inside its description.
    column: usize,
    highlighted: bool,
    text: &'a str,
}

impl<'a> Row<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let rest = line.trim_start();
        let highlighted = rest.starts_with(POINTER);
        let rest = rest.trim_start_matches(POINTER).trim_start();
        let (number, text) = rest.split_once(". ")?;
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        Some(Self {
            number: number.parse().ok()?,
            column: line.chars().count() - rest.chars().count(),
            highlighted,
            text: text.trim(),
        })
    }
}

/// Splits a multiple-choice option's checkbox from its label.
fn checkbox(text: &str) -> (bool, &str) {
    if let Some(label) = text.strip_prefix(['☐', '☑', '☒', '✔']) {
        return (true, label.trim_start());
    }
    if let Some((mark, label)) = text.strip_prefix('[').and_then(|rest| rest.split_once(']'))
        && mark.chars().count() == 1
    {
        return (true, label.trim_start());
    }
    (false, text)
}

/// The left column of a line: a preview can be drawn beside the options.
fn column_text(line: &str) -> &str {
    let line = line.trim();
    line.split_once("  ").map_or(line, |(left, _)| left)
}

fn is_rule(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty()
        && line
            .chars()
            .all(|character| matches!(character, '─' | '╌' | '-'))
}

/// The paragraph above the options, without the dialog's topic tabs.
fn heading(lines: &[&str]) -> Option<String> {
    let mut paragraph: Vec<&str> = lines
        .iter()
        .rev()
        .map(|line| line.trim())
        .skip_while(|line| line.is_empty())
        .take_while(|line| {
            !line.is_empty() && !is_rule(line) && !line.starts_with(['☐', '☑', '☒', '✔', '←'])
        })
        .collect();
    paragraph.reverse();
    (!paragraph.is_empty()).then(|| paragraph.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: &str = "\
⏺ I need one decision first.

────────────────────────────────
 ☐ Format

Which format should the export
use?

  1. CSV
     Opens in a spreadsheet.
     1. Quoted fields
❯ 2. JSON Lines
     One record per line.
  3. Type something.
────────────────────────────────
  4. Chat about this

Enter to select · ↑/↓ to navigate · Esc to cancel";

    fn labels(question: &Question) -> Vec<&str> {
        question
            .options
            .iter()
            .map(|option| option.label.as_str())
            .collect()
    }

    #[test]
    fn a_visible_question_gives_its_text_options_and_highlight() {
        let question = question(SCREEN).unwrap();
        assert_eq!(question.text, "Which format should the export use?");
        assert_eq!(
            labels(&question),
            ["CSV", "JSON Lines", "Type something.", "Chat about this"]
        );
        assert_eq!(
            question.options[0].description,
            "Opens in a spreadsheet. 1. Quoted fields"
        );
        assert_eq!(question.highlighted, 1);
        assert!(question.options[2].free_text && !question.options[1].free_text);
        assert!(!question.multi_select);
    }

    #[test]
    fn checkboxes_and_previews_stay_out_of_the_labels() {
        let multiple = "Which checks?\n\n❯ 1. [ ] Lint\n  2. [✔] Tests\n\nEnter to select";
        let question = super::question(multiple).unwrap();
        assert!(question.multi_select);
        assert_eq!(labels(&question), ["Lint", "Tests"]);
        let preview =
            "Which layout?\n\n❯ 1. Wide      ┌────┐\n  2. Narrow    │ a  │\n\nEnter to select";
        assert_eq!(
            labels(&super::question(preview).unwrap()),
            ["Wide", "Narrow"]
        );
    }

    #[test]
    fn other_prompts_and_partial_or_past_questions_are_not_read() {
        let permission = "Do you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel";
        assert_eq!(question(permission), None);
        // The first options scrolled off a short screen.
        let cut = "❯ 3. JSON\n  4. Text\n\nEnter to select";
        assert_eq!(question(cut), None);
        // An answer can quote a dialog. What takes the keys is below it.
        for below in [
            "later output\n".repeat(LINES_BELOW + 1),
            "────\n❯ a draft\n────\n  ? for shortcuts".into(),
            "✶ Thinking… (esc to interrupt)".into(),
            " Bash command\n rm -rf build\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n Esc to cancel"
                .into(),
        ] {
            assert_eq!(question(&format!("{SCREEN}\n{below}")), None, "{below}");
        }
        assert!(question(&format!("{SCREEN}\n  a status line")).is_some());
        // A half-drawn screen can show the highlight on an option out of order.
        let torn = "Which?\n\n  1. CSV\n  2. JSON\n❯ 4. Text\n\nEnter to select";
        assert_eq!(question(torn), None);
        assert_eq!(question("Choose a format\nEnter to select"), None);
    }
}
