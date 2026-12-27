//! What ends Claude Code's rendered screen: its input box, or the dialog that
//! takes the box's place while it asks for a decision.
use super::{
    IDLE_MARKERS, PROMPT_MARKERS, interrupted, is_active_spinner_line, is_elicitation,
    is_spinner_tick, is_working_frame, question,
};
use crate::terminal::{Layout, Rendered, TerminalBusy as Busy};

/// Starts the input's first line, and each message in the conversation.
const POINTER: char = '❯';
/// Replaces the pointer while the input takes a shell command.
const SHELL: char = '!';
/// Start the agent's own text and tool calls.
const BULLETS: [char; 2] = ['⏺', '●'];
/// Starts the result of a tool call.
const RESULT: char = '⎿';
/// Names the version above the first message.
const WELCOME: &str = "Claude Code v";

/// The dialog or the input box on `screen`, or `None` when it shows neither
/// for certain.
#[must_use]
pub fn layout(screen: &Rendered) -> Option<Layout> {
    let lines: Vec<&str> = screen.text.lines().collect();
    let Some(bottom) = lines.iter().rposition(|line| is_rule(line)) else {
        // A dialog taller than the screen hides the rule above it. Its
        // controls still come last.
        let last = lines.iter().rfind(|line| !line.is_empty())?;
        return asks(last).then(|| Layout::Dialog(screen.text.clone()));
    };
    let below = lines[bottom + 1..].join("\n");
    let above = lines[..bottom].iter().rposition(|line| is_rule(line));
    // Two rules enclose the input, and only the footer is drawn below them.
    match above.filter(|top| is_input(&lines[top + 1..bottom])) {
        None => asks(&below).then(|| {
            // A question can draw a second rule, between its options.
            let options = above.filter(|top| has_options(&lines[top + 1..bottom]));
            Layout::Dialog(lines[options.unwrap_or(bottom) + 1..].join("\n"))
        }),
        Some(_) if asks(&below) => None,
        Some(top) => {
            let conversation = &lines[..top];
            let bright: Vec<&str> = screen.bright.lines().collect();
            Some(Layout::InputBox {
                ready: ready(
                    conversation,
                    &typed(&lines[top + 1..bottom]),
                    &typed(bright.get(top + 1..bottom)?),
                    &below.to_lowercase(),
                ),
                interrupted: was_interrupted(last_entry(conversation)),
            })
        }
    }
}

/// Whether the box takes a new turn, given the `conversation` above it, the
/// `text` in it, the part of that text not drawn faint and the `footer` below.
fn ready(
    conversation: &[&str],
    text: &str,
    bright: &str,
    footer: &str,
) -> Option<Result<(), Busy>> {
    let entry = last_entry(conversation);
    let first = entry.first().copied().unwrap_or_default();
    // The spinner shows a turn from its start, and the footer names the
    // interrupt key about a second into it.
    if is_working_frame(footer) || is_spinner(first) {
        return Some(Err(Busy::Working));
    }
    // Claude Code suggests a next message in faint text, except for the
    // character under the cursor. Anything else in the box is a draft.
    let suggested = bright.is_empty() || (bright.chars().count() == 1 && text != bright);
    if !suggested {
        return Some(Err(Busy::Unknown));
    }
    // The spinner is gone while an answer arrives, so a turn has ended only
    // once its summary or the notice of an interrupt follows the agent's text.
    // A long answer scrolls every entry off the screen.
    let ended = if entry.is_empty() {
        conversation.iter().any(|line| line.contains(WELCOME))
    } else {
        was_interrupted(entry) || !(is_message(first) || first.ends_with('…'))
    };
    (ended && IDLE_MARKERS.iter().any(|marker| footer.contains(marker))).then_some(Ok(()))
}

/// The last entry of the conversation, with the lines that belong to it.
fn last_entry<'a>(conversation: &'a [&'a str]) -> &'a [&'a str] {
    let start = conversation.iter().rposition(|line| is_entry(line));
    &conversation[start.unwrap_or(conversation.len())..]
}

/// Each entry of the conversation starts with a symbol in the first column.
/// Its other lines are indented.
fn is_entry(line: &str) -> bool {
    let mut start = line.chars();
    start
        .next()
        .is_some_and(|symbol| !symbol.is_alphanumeric() && !symbol.is_whitespace())
        && start.next().is_none_or(char::is_whitespace)
}

/// Whether an entry is the user's or the agent's own, not a status.
fn is_message(entry: &str) -> bool {
    entry.starts_with(BULLETS) || entry.starts_with(POINTER)
}

/// The entry of a running turn, such as "✽ Elucidating… (6s · ↓ 1 tokens)".
/// Its timer tells one with a glyph other than the known ones.
fn is_spinner(entry: &str) -> bool {
    is_spinner_tick(entry)
        || is_active_spinner_line(entry)
        || (!is_message(entry) && entry.contains("… ("))
}

/// Whether the last `entry` is the notice of an interrupt, or a tool call that
/// ends with one. Other text can quote the notice.
fn was_interrupted(entry: &[&str]) -> bool {
    let result = entry
        .iter()
        .rposition(|line| line.trim_start().starts_with(RESULT));
    let notice = entry[result.unwrap_or(0)..]
        .iter()
        .map(|line| line.trim())
        .collect::<Vec<_>>()
        .join(" ");
    !is_message(&notice)
        && notice
            .trim_start_matches(|symbol: char| !symbol.is_alphanumeric())
            .starts_with("Interrupted")
        && interrupted(notice.as_bytes())
}

/// Whether the lines above a rule belong to the question below it, rather than
/// to the conversation.
fn has_options(lines: &[&str]) -> bool {
    lines.iter().any(|line| question::is_option(line))
        && !lines.iter().any(|line| line.starts_with(BULLETS))
}

/// What the lines of the box hold after its pointer.
fn typed(lines: &[&str]) -> String {
    let text = lines.join("\n");
    text.strip_prefix(POINTER)
        .unwrap_or(&text)
        .trim()
        .to_owned()
}

fn is_input(lines: &[&str]) -> bool {
    lines.split_first().is_some_and(|(first, rest)| {
        first.starts_with([POINTER, SHELL])
            && rest
                .iter()
                .all(|line| line.is_empty() || line.starts_with(' '))
    })
}

fn asks(text: &str) -> bool {
    let text = text.to_lowercase();
    PROMPT_MARKERS.iter().any(|marker| text.contains(marker)) || is_elicitation(&text)
}

/// A rule spans the screen from its first column and can carry a name. The
/// agent's own text is indented.
fn is_rule(line: &str) -> bool {
    line.starts_with('─') && line.ends_with('─')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::{TerminalScreen as _, claude::ClaudeScreen};

    const RULE: &str = "────────────────────────────────────────";
    const AUTO: &str = "  ⏵⏵ auto mode on (shift+tab to cycle)";
    const DONE: &str = "⏺ Acme fixture finished.\n\n✻ Baked for 3m 9s · done 2:28 PM";
    const ASKED: &str = "  Bash command\n\n  rm -rf build\n\n  Do you want to proceed?\n  ❯ 1. Yes\n    2. No\n\n  Esc to cancel";

    fn plain(text: String) -> Rendered {
        Rendered {
            bright: text.clone(),
            text,
        }
    }

    /// Claude Code 2.1.358's screen. The part of `input` after a `|` is faint.
    fn screen(turn: &str, input: &str, footer: &str) -> Rendered {
        let (bright, faint) = input.split_once('|').unwrap_or((input, ""));
        let draw = |input: &str| {
            format!("❯ Run the Acme fixture.\n\n{turn}\n\n{RULE}\n{input}\n{RULE}\n{footer}")
        };
        Rendered {
            text: draw(&format!("{bright}{faint}")),
            bright: draw(bright),
        }
    }

    fn ready_and_interrupted(screen: &Rendered) -> (Option<Result<(), Busy>>, bool) {
        match layout(screen) {
            Some(Layout::InputBox { ready, interrupted }) => (ready, interrupted),
            other => panic!("{other:?} on {}", screen.text),
        }
    }

    fn ready_at(screen: &Rendered) -> Option<Result<(), Busy>> {
        ready_and_interrupted(screen).0
    }

    #[test]
    fn a_finished_turn_waits_for_input_unless_the_box_holds_a_draft() {
        for footer in [AUTO, "  ⏸ manual mode on · ? for shortcuts · ← for agents"] {
            for empty in ["❯", "❯ r|un the tests", "❯ |run the tests"] {
                assert_eq!(
                    ready_at(&screen(DONE, empty, footer)),
                    Some(Ok(())),
                    "{empty}"
                );
            }
            // A message would continue the draft, or run as a shell command.
            for draft in ["❯ r", "❯ run the tests", "❯ run the\n  tests", "!", "! ls"] {
                assert_eq!(
                    ready_at(&screen(DONE, draft, footer)),
                    Some(Err(Busy::Unknown)),
                    "{draft}"
                );
            }
        }
        // The rule above the box can carry the session's name.
        let named =
            screen(DONE, "❯", AUTO)
                .text
                .replacen(RULE, "──────────────── acme-review ──", 1);
        assert_eq!(ready_at(&plain(named)), Some(Ok(())));
        // Before the first message, the welcome animation is no spinner.
        let above = |text: &str| ready_at(&plain(format!("{text}\n\n{RULE}\n❯\n{RULE}\n{AUTO}")));
        assert_eq!(
            above(" ▐▛███▛█   Claude Code v2.1.358\n·▜█████▀·  /…/acme"),
            Some(Ok(()))
        );
        // A long answer can fill the screen while it arrives.
        assert_eq!(above("  44. Acme point\n  45. Acme point"), None);
    }

    #[test]
    fn a_turn_counts_as_ended_only_after_its_summary_or_an_interrupt() {
        let interrupt = format!("{AUTO} · esc to interrupt");
        for (turn, footer) in [
            ("✽ Elucidating… (6s · ↓ 1 tokens)", AUTO),
            ("✶", AUTO),
            ("* Elucidating… (3s)", AUTO),
            (
                "✶ Working… (running PreToolUse hooks… 0/2)\n  ⎿  ☐ Read the brief",
                AUTO,
            ),
            ("⏺ Reading", interrupt.as_str()),
        ] {
            assert_eq!(
                ready_at(&screen(turn, "❯", footer)),
                Some(Err(Busy::Working)),
                "{turn}"
            );
        }
        // While an answer arrives there is no spinner. What it quotes does not
        // end it, and a cut line can be a notice or a turn.
        for turn in [
            "⏺ Acme fixture",
            "⏺ Bash(ls)\n  ⎿  acme.txt",
            "● Acme",
            "",
            "⏺ It asks:\n  What should Claude do instead?",
            "⏺ Bash(cat acme.md)\n  ⎿  Ask: What should Claude do instead?",
            "⚠ acme.md is too lo…",
        ] {
            assert_eq!(
                ready_and_interrupted(&screen(turn, "❯", AUTO)),
                (None, false),
                "{turn}"
            );
        }
        // An earlier line that looks like a spinner does not run.
        let quoted = format!("· Loading config…\n\n{DONE}");
        assert_eq!(ready_at(&screen(&quoted, "❯", AUTO)), Some(Ok(())));
        // Text and a tool call show an interrupt differently, and a narrow
        // terminal wraps it.
        let stopped = "⏺ Reading\n  ⎿  Interrupted · What should Claude do instead?";
        for turn in [
            stopped,
            "⏺ Acme\n\n∷ Interrupted · What should Claude do\n  instead?",
        ] {
            assert_eq!(
                ready_and_interrupted(&screen(turn, "❯", AUTO)),
                (Some(Ok(())), true),
                "{turn}"
            );
        }
        let next = format!("{stopped}\n\n❯ Again.\n\n{DONE}");
        assert_eq!(
            ready_and_interrupted(&screen(&next, "❯", AUTO)),
            (Some(Ok(())), false)
        );
    }

    #[test]
    fn a_dialog_takes_the_place_of_the_box() {
        // The agent's text above a dialog can draw anything, even a box.
        let quoted = format!("⏺ As drawn:\n  {RULE}\n  ❯\n  {RULE}\n  ? for shortcuts");
        let named = "──── acme ────\n❯ Again.\n\n⏺ Bash(rm -rf build)".to_owned();
        for above in [quoted, named] {
            let screen = plain(format!("{above}\n{RULE}\n{ASKED}"));
            assert_eq!(layout(&screen), Some(Layout::Dialog(ASKED.to_owned())));
        }
        // After input that chose nothing, the controls read differently.
        let offer = "  Make auto mode your default permission mode?\n\n  ❯ Yes\n    No\n\n  Not answered yet · ↑/↓ to choose · esc to decline";
        assert_eq!(
            layout(&plain(format!("{DONE}\n{RULE}\n{offer}"))),
            Some(Layout::Dialog(offer.to_owned()))
        );
        // A question can have a rule between its options.
        let split = format!(
            " ☐ Format\n\nWhich format?\n\n❯ 1. CSV\n  2. JSON\n{RULE}\n  3. Chat about this\n\nEnter to select"
        );
        assert_eq!(
            layout(&plain(format!("⏺ 1. First\n{RULE}\n{split}"))),
            Some(Layout::Dialog(split))
        );
        // One taller than the screen has no rule on it.
        let cut = plain(format!("{ASKED}\n"));
        assert_eq!(layout(&cut), Some(Layout::Dialog(cut.text.clone())));
        // A status line can say anything below the box, so it opens no dialog.
        assert_eq!(
            layout(&screen(DONE, "❯ draft", "  acme [y/n]\n  ? for shortcuts")),
            None
        );
    }

    #[test]
    fn other_screens_are_left_to_the_latest_output() {
        assert_eq!(ready_at(&screen(DONE, "❯", "  acme status line")), None);
        for text in [
            format!("{RULE}\n{RULE}\n{AUTO}"),
            format!("  Esc to cancel\n{RULE}\n⏺ Done"),
            "Esc to cancel\n\n❯\n  ? for shortcuts".to_owned(),
            String::new(),
        ] {
            assert_eq!(layout(&plain(text.clone())), None, "{text}");
        }
    }

    #[test]
    fn the_box_decides_except_against_a_turn_that_still_reports_running() {
        let idle = screen(DONE, "❯", AUTO);
        let shown = |output: &str, running: bool, screen: &Rendered| {
            ClaudeScreen.shown(output.as_bytes(), running, Some(screen))
        };
        // The end of a turn as the latest output, then one that quotes the
        // interrupt key or a prompt's controls.
        for output in [
            "\x1b[H✻ Baked for 7s · done 2:28 PM",
            "\x1b[H⏺ Press esc to interrupt it",
            "\x1b[H⏺ It says Esc to cancel",
        ] {
            assert_eq!(shown(output, false, &idle), Ok(()), "{output}");
        }
        assert_eq!(shown("\x1b[H✶", false, &idle), Err(Busy::Running));
        assert_eq!(shown("\x1b[Hdraft", true, &idle), Err(Busy::Running));
        // An answer that is still arriving never reads as idle.
        let arriving = screen("⏺ Acme fixture", "❯", AUTO);
        assert_eq!(shown("\x1b[Hfixture", false, &arriving), Err(Busy::Unknown));
        // Text drawn above an open dialog does not close it.
        let asking = plain(format!("⏺ esc to interrupt\n{RULE}\n{ASKED}"));
        assert_eq!(
            shown("\x1b[H⏺ esc to interrupt", false, &asking),
            Err(Busy::Prompt)
        );
    }
}
