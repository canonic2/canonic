//! Claude Code's fresh-session terminal launch and message delivery to a
//! Hub-owned terminal; thread identity is never inferred.

#[cfg(any(test, target_os = "macos"))]
use super::TerminalBusy as Busy;
#[cfg(target_os = "macos")]
use super::TerminalScreen;
#[cfg(all(unix, any(test, target_os = "macos")))]
use super::capabilities::PromptSyntax;
use super::{AgentAdapter, model::Capability};

#[cfg(target_os = "macos")]
pub(crate) mod profile;

#[cfg(target_os = "macos")]
pub(crate) fn attended_command(
    root: &std::path::Path,
    workspace: &str,
    executable: &str,
) -> String {
    use crate::interface::output::shell_quote;
    crate::workspaces::project::command(
        root,
        &format!(
            "-w {} -- {}",
            shell_quote(workspace),
            shell_quote(executable)
        ),
    )
}

pub(super) struct Claude;

impl AgentAdapter for Claude {
    fn id(&self) -> &'static str {
        "claude"
    }

    fn capabilities(&self, _connected: bool) -> super::model::Capabilities {
        let mut capabilities = super::capabilities::unsupported();
        capabilities.insert(
            "terminal_launch",
            Capability {
                status: "available",
                reason: "Verified fresh-session terminal launch syntax.",
            },
        );
        capabilities.insert(
            "terminal_message",
            Capability {
                status: "available",
                reason: "A macOS terminal this MCP connection started receives a prompt only while its output shows Claude Code waiting for input; otherwise Hub refuses with agent_busy.",
            },
        );
        capabilities
    }

    fn client_names(&self) -> &'static [&'static str] {
        &["claude-code"]
    }

    fn workspace_handoff_instructions(&self, selection: super::ProjectSelection) -> String {
        format!(
            "After checkout readiness, offer `{} -w PROJECT#WORKSPACE -- claude` with concrete shell-quoted values; {}; Hub receives no Claude Code thread ID, so offer a fresh terminal session rather than inventing resume identity.",
            selection.command(),
            selection.condition()
        )
    }

    fn uses_published_config(&self) -> bool {
        true
    }

    fn supports_detached_terminal(&self) -> bool {
        true
    }

    fn terminal_program(&self) -> Option<&'static str> {
        Some("claude")
    }

    fn terminal_model_flag(&self) -> Option<&'static str> {
        Some("--model=")
    }

    #[cfg(all(unix, any(test, target_os = "macos")))]
    fn terminal_prompt_syntax(&self) -> PromptSyntax {
        PromptSyntax::PositionalAfterSeparator
    }

    #[cfg(target_os = "macos")]
    fn prepare_terminal(
        &self,
        root: &std::path::Path,
        state: &crate::workspaces::model::Registry,
        workspace: &crate::workspaces::model::Workspace,
        program: String,
    ) -> crate::workspaces::Result<crate::workspaces::client::agent_terminal::TerminalSetup> {
        Ok(
            profile::prepare(root, state, workspace, &program)?.unwrap_or_else(|| {
                crate::workspaces::client::agent_terminal::TerminalSetup {
                    program,
                    arguments: Vec::new(),
                    codex_hook_review: false,
                    launch_files: None,
                    fallback: None,
                }
            }),
        )
    }

    #[cfg(target_os = "macos")]
    fn shield_permission_mode_arguments(&self) -> Option<&'static [&'static str]> {
        Some(&["--permission-mode", "auto"])
    }

    fn terminal_turn_observable(&self) -> bool {
        true
    }

    #[cfg(target_os = "macos")]
    fn terminal_screen(&self) -> Option<&'static dyn TerminalScreen> {
        Some(&ClaudeScreen)
    }

    fn supports_relay(&self) -> bool {
        true
    }

    fn reporting_agent(&self) -> Option<crate::features::reporting::Agent> {
        Some(crate::features::reporting::Agent::CLAUDE)
    }

    #[cfg(target_os = "macos")]
    fn relay_config(&self) -> Option<super::relay::AdapterConfig> {
        Some(super::relay::AdapterConfig::Claude)
    }
}

#[cfg(target_os = "macos")]
struct ClaudeScreen;

#[cfg(target_os = "macos")]
impl TerminalScreen for ClaudeScreen {
    fn progress_report_max(&self) -> usize {
        PROGRESS_REPORT_MAX
    }

    fn progress(&self, bytes: &[u8]) -> Option<bool> {
        progress(bytes)
    }

    fn frame_start(&self, output: &[u8]) -> usize {
        frame_start(output)
    }

    fn input_ready(&self, output: &[u8], running: bool) -> Result<(), Busy> {
        input_ready(output, running)
    }

    fn prompt_kind(&self, output: &[u8]) -> &'static str {
        prompt_kind(output)
    }

    fn excerpt(&self, output: &[u8]) -> String {
        excerpt(output)
    }

    fn interrupted(&self, output: &[u8]) -> bool {
        interrupted(output)
    }

    fn submission(&self, prompt: &str) -> Option<Vec<u8>> {
        submission(prompt)
    }
}

/// Controls Claude Code shows only while asking the user to choose or
/// confirm. Keep these to interface chrome: phrases such as "do you want"
/// also occur in the agent's own answer, which would refuse every reply to a
/// question the agent asked.
#[cfg(any(test, target_os = "macos"))]
const PROMPT_MARKERS: &[&str] = &[
    "esc to cancel",
    "esc to answer later",
    "enter to confirm",
    "enter to select",
    "(y/n)",
    "[y/n]",
    "❯ 1.",
    "press enter to continue",
];
/// Text Claude Code shows while a turn runs.
#[cfg(any(test, target_os = "macos"))]
const WORKING_MARKERS: &[&str] = &["esc to interrupt"];
/// Text Claude Code's empty input prompt shows while waiting for a new turn:
/// the shortcuts hint in the default permission mode, or the mode line, such
/// as "auto mode on (shift+tab to cycle)", in any other. A running turn adds
/// "esc to interrupt" to that mode line, which is checked first.
#[cfg(any(test, target_os = "macos"))]
const IDLE_MARKERS: &[&str] = &["? for shortcuts", "shift+tab to cycle"];

#[cfg(any(test, target_os = "macos"))]
fn is_elicitation(text: &str) -> bool {
    text.contains("esc to answer later")
        || (text.contains("mcp server") && text.contains("requests your input"))
}

#[cfg(any(test, target_os = "macos"))]
fn is_working_frame(text: &str) -> bool {
    WORKING_MARKERS.iter().any(|marker| text.contains(marker))
        || text.lines().any(|line| {
            line.contains("running ") && (line.contains(" hooks…") || line.contains(" hooks..."))
        })
}

/// The trimmed text after a leading spinner glyph, if `text` starts with one.
#[cfg(any(test, target_os = "macos"))]
fn after_spinner(text: &str) -> Option<&str> {
    const SPINNERS: [char; 6] = ['✶', '✻', '✽', '✢', '✳', '·'];
    Some(text.trim().strip_prefix(SPINNERS)?.trim())
}

#[cfg(any(test, target_os = "macos"))]
fn is_active_spinner_line(line: &str) -> bool {
    after_spinner(line)
        .is_some_and(|rest| !rest.is_empty() && (rest.contains('…') || rest.contains("...")))
}

#[cfg(any(test, target_os = "macos"))]
fn is_spinner_tick(text: &str) -> bool {
    // A bare glyph, a counter, or a partial timer/token redraw such as
    // "✻ 1m 12s · ↓ 450 tokens".
    after_spinner(text).is_some_and(|rest| {
        rest.is_empty()
            || (rest.starts_with(|c: char| c.is_ascii_digit())
                && rest.split_whitespace().all(|part| {
                    part == "tokens"
                        || part.chars().all(|c| {
                            c.is_ascii_digit()
                                || matches!(c, 's' | 'm' | 'h' | '.' | ',' | '·' | '↓' | '↑' | 'k')
                        })
                }))
    })
}

/// Judges the latest screen update in `output`, the terminal's recent bytes.
/// A new turn is allowed only when that update positively shows the idle
/// input prompt and nothing that asks for a decision or shows a running turn.
/// Anything else, including output Hub cannot recognize, refuses.
///
/// `running` is the terminal's latest [`progress`] report. Claude Code
/// 2.1.339 redraws only the spinner cell on each tick of a running turn, so
/// the latest update rarely shows the footer's "esc to interrupt"; an update
/// without any recognized marker is [`Busy::Running`] while that report says
/// one runs. It never makes a screen count as idle on its own.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn input_ready(output: &[u8], running: bool) -> Result<(), Busy> {
    let frame = &output[frame_start(output)..];
    let text = visible_text(frame).to_lowercase();
    let frame_cleared = progress(frame) == Some(false);
    if PROMPT_MARKERS.iter().any(|marker| text.contains(marker)) || is_elicitation(&text) {
        return Err(Busy::Prompt);
    }
    if is_working_frame(&text) {
        return Err(Busy::Working);
    }
    if IDLE_MARKERS.iter().any(|marker| text.contains(marker))
        || (!running && frame_cleared && text.lines().any(|line| line.trim() == "❯"))
    {
        Ok(())
    } else if running
        || (!frame_cleared && (is_spinner_tick(&text) || text.lines().any(is_active_spinner_line)))
    {
        Err(Busy::Running)
    } else {
        Err(Busy::Unknown)
    }
}

/// The state of the last complete terminal progress report
/// (`OSC 9;4;STATE[;PROGRESS]`, ended by BEL or ST) in `bytes`: `Some(true)`
/// for the indeterminate state 3, which Claude Code 2.1.339 sets when a turn
/// starts, and `Some(false)` for another state, such as the 0 it sets when
/// the turn ends. Unterminated and malformed reports are skipped.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn progress(bytes: &[u8]) -> Option<bool> {
    memchr::memmem::rfind_iter(bytes, PROGRESS_REPORT).find_map(|start| {
        let rest = &bytes[start + PROGRESS_REPORT.len()..];
        let end = memchr::memchr2(b'\x07', b'\x1b', rest)?;
        if rest[end] == b'\x1b' && rest.get(end + 1) != Some(&b'\\') {
            return None;
        }
        match &rest[..end] {
            [state @ b'0'..=b'4', tail @ ..]
                if matches!(tail, [] | [b';', ..])
                    && tail.iter().skip(1).all(u8::is_ascii_digit) =>
            {
                Some(*state == b'3')
            }
            _ => None,
        }
    })
}

/// The prefix of a terminal progress report, before its state.
#[cfg(any(test, target_os = "macos"))]
pub(crate) const PROGRESS_REPORT: &[u8] = b"\x1b]9;4;";
/// The longest complete progress report `progress` reads, so a report split
/// across output chunks can be found again: prefix, state, `;100` and ST.
#[cfg(target_os = "macos")]
const PROGRESS_REPORT_MAX: usize = PROGRESS_REPORT.len() + 7;

/// Where the latest screen update starts in `output`: after the last
/// full-line or full-screen erase, or the last synchronized-update start,
/// where a terminal UI starts redrawing; otherwise 4 KiB before the end.
/// Claude Code 2.1.337 opens every redraw with a synchronized update and
/// rarely erases, so without it a finished turn's frame would still hold the
/// running turn's "esc to interrupt".
///
/// Updates that draw no visible text, such as a cursor move or an erase of
/// the footer's right side after a turn, are passed over to the update
/// before them: 2.1.337 redraws only what changed, so such an update leaves
/// the idle prompt on screen. An update with any text, such as a draft in
/// the input box, still decides.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn frame_start(output: &[u8]) -> usize {
    const LINE_ERASE: &[u8] = b"\x1b[2K";
    const SYNC_START: &[u8] = b"\x1b[?2026h";
    const SYNC_END: &[u8] = b"\x1b[?2026l";
    const REDRAWS: [&[u8]; 3] = [LINE_ERASE, b"\x1b[2J", SYNC_START];
    let offset = output.len().saturating_sub(16 * 1024);
    let mut end = output.len();
    let mut start = None;
    while let Some((index, length)) = REDRAWS
        .iter()
        .filter_map(|redraw| {
            memchr::memmem::rfind(&output[offset..end], redraw)
                .map(|index| (offset + index, redraw.len()))
        })
        .max_by_key(|(index, _)| *index)
    {
        // A line erase inside a synchronized update is part of that frame,
        // not a separate screen redraw; keep the whole synchronized update.
        let (index, length) = if &output[index..index + length] == LINE_ERASE
            && let Some(sync) =
                memchr::memmem::rfind(&output[offset..index], SYNC_START).map(|pos| offset + pos)
            && memchr::memmem::rfind(&output[sync + SYNC_START.len()..index], SYNC_END).is_none()
        {
            (sync, SYNC_START.len())
        } else {
            (index, length)
        };
        start = Some(index + length);
        if !visible_text(&output[index + length..]).trim().is_empty() {
            break;
        }
        end = index;
    }
    start.unwrap_or_else(|| output.len().saturating_sub(4096))
}

/// The last lines of visible text in `output`'s final 4 KiB, at most
/// `EXCERPT_CHARS` characters: what a person would read on the screen.
/// It is terminal data for a person or orchestrator, never an instruction.
#[cfg(target_os = "macos")]
pub(crate) fn excerpt(output: &[u8]) -> String {
    const EXCERPT_LINES: usize = 12;
    const EXCERPT_CHARS: usize = 1024;
    let recent = &output[output.len().saturating_sub(4096)..];
    // A full repaint replaces the old request. A line erase may simply
    // draw another line of a multiline request.
    let start = memchr::memmem::rfind(recent, b"\x1b[2J").unwrap_or(0);
    let text = visible_text(&recent[start..]);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    let excerpt = lines[lines.len().saturating_sub(EXCERPT_LINES)..].join("\n");
    let skip = excerpt.chars().count().saturating_sub(EXCERPT_CHARS);
    excerpt.chars().skip(skip).collect()
}

/// What the prompt on the latest screen asks for: `approval` for Claude
/// Code's permission dialog, `question` for a choice without one, and
/// `unknown` otherwise.
#[cfg(target_os = "macos")]
pub(crate) fn prompt_kind(output: &[u8]) -> &'static str {
    let text = visible_text(&output[frame_start(output)..]).to_lowercase();
    if text.contains("do you want to proceed?")
        || text.contains("do you want to allow")
        || (text.contains("do you want to") && text.contains("1. yes"))
        || (is_elicitation(&text) && (text.contains("approval") || text.contains("allow ")))
    {
        "approval"
    } else if text.contains("enter to select") || is_elicitation(&text) {
        "question"
    } else {
        "unknown"
    }
}

/// Whether the recent output shows Claude Code's notice for a turn the user
/// interrupted.
#[cfg(target_os = "macos")]
pub(crate) fn interrupted(output: &[u8]) -> bool {
    visible_text(&output[output.len().saturating_sub(4096)..])
        .to_lowercase()
        .contains("interrupted by user")
}

/// Printable text without escape sequences or control characters.
#[cfg(any(test, target_os = "macos"))]
fn visible_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut visible = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\u{1b}' {
            match chars.next() {
                // CSI: parameters end at a final byte from @ to ~. Claude
                // Code 2.1.337 places words with cursor moves instead of
                // spaces, so a forward or column move reads as a space;
                // without it, "? for shortcuts" reads "?forshortcuts".
                Some('[') => {
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            if matches!(next, 'C' | 'G') {
                                visible.push(' ');
                            }
                            break;
                        }
                    }
                }
                // OSC and string controls end at BEL or ST.
                Some(']' | 'P' | '_' | '^') => {
                    while let Some(next) = chars.next() {
                        if next == '\u{7}'
                            || (next == '\u{1b}' && chars.next_if_eq(&'\\').is_some())
                        {
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if character == '\n' || character == '\r' {
            visible.push('\n');
        } else if !character.is_control() {
            visible.push(character);
        }
    }
    visible
}

/// The bytes that enter `prompt` as one pasted turn and submit it. Only
/// newlines and tabs are allowed as controls, so a message can never send a
/// key press that answers a prompt.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn submission(prompt: &str) -> Option<Vec<u8>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: &[u8] = b"\x1b[2K\x1b[1A\x1b[2K\x1b[G\xe2\x95\xad\xe2\x94\x80\xe2\x95\xae\r\n\xe2\x94\x82 > \x1b[7m \x1b[27m \xe2\x94\x82\r\n  \x1b[2m? for shortcuts\x1b[22m";

    const PERMISSION: &[u8] = b"\x1b[2K\x1b[G Bash command\r\n rm -rf build\r\n Do you want to proceed?\r\n \x1b[36m\xe2\x9d\xaf 1. Yes\x1b[39m\r\n   2. No\r\n Esc to cancel";

    #[test]
    fn only_a_recognized_idle_prompt_accepts_a_turn() {
        assert_eq!(input_ready(IDLE, false), Ok(()));
        // An earlier running turn does not affect the latest redraw.
        let mut after_turn =
            b"\x1b[2K\xe2\x9c\xbb Thinking\xe2\x80\xa6 (esc to interrupt)".to_vec();
        after_turn.extend_from_slice(IDLE);
        assert_eq!(input_ready(&after_turn, false), Ok(()));
    }

    #[test]
    fn claude_code_2_1_337_screens_place_words_with_cursor_moves() {
        // The settled screen after a turn in auto mode, as Claude Code
        // 2.1.337 drew it: no spaces between words, only column moves.
        let idle = "\u{2500}\u{2500}\u{2500}\x1b[39m\r\r\n\u{276f} \r\r\n\x1b[3G\x1b[38;2;255;193;7m\u{23f5}\u{23f5}\x1b[6Gauto\x1b[11Gmode\x1b[16Gon\x1b[38;2;153;153;153m (shift+tab\x1b[30Gto\x1b[33Gcycle)\x1b[39m\r\r\n\x1b[2C\x1b[3A\x1b[?25h";
        assert_eq!(input_ready(idle.as_bytes(), false), Ok(()));
        let working = "\x1b[3G\u{23f5}\u{23f5}\x1b[6Gauto\x1b[11Gmode\x1b[16Gon (shift+tab\x1b[30Gto\x1b[33Gcycle) \u{b7}\x1b[41Gesc\x1b[45Gto\x1b[48Ginterrupt";
        assert_eq!(input_ready(working.as_bytes(), false), Err(Busy::Working));
        // It opens every redraw with a synchronized update and doesn't erase,
        // so the finished turn's frame starts there, after the running one.
        let finished = format!("\x1b[?2026h{working}\x1b[?2026l\x1b[?2026h{idle}\x1b[?2026l");
        assert_eq!(input_ready(finished.as_bytes(), false), Ok(()));
        // It then redraws only what changes: a later update that draws no
        // text leaves the idle prompt on screen, while a draft still decides.
        let trimmed =
            format!("{finished}\x1b[?2026h\x1b[3B\r\x1b[60C\x1b[1A\x1b[K\x1b[2C\x1b[3A\x1b[?2026l");
        assert_eq!(input_ready(trimmed.as_bytes(), false), Ok(()));
        let drafted = format!("{trimmed}\x1b[?2026h\x1b[3G> draft\x1b[?2026l");
        assert_eq!(input_ready(drafted.as_bytes(), false), Err(Busy::Unknown));
        // The default mode's hint, drawn the same way.
        assert_eq!(
            input_ready(b"\x1b[2K\x1b[3G?\x1b[5Gfor\x1b[9Gshortcuts", false),
            Ok(())
        );
    }

    #[test]
    fn claude_code_2_1_339_spinner_ticks_during_a_turn_are_working() {
        // As Claude Code 2.1.339 drew a turn: one full frame whose footer
        // shows "esc to interrupt", a progress report, then one partial
        // update per spinner tick that redraws only the spinner and counters.
        let footer = "\x1b[?2026h\x1b[3G\u{23f5}\u{23f5}\x1b[6Gauto\x1b[11Gmode\x1b[16Gon (shift+tab\x1b[30Gto\x1b[33Gcycle)\x1b[40G\u{b7}\x1b[42Gesc\x1b[46Gto\x1b[49Ginterrupt\x1b[?2026l";
        let start = "\x1b]0;\u{25d0} Acme task\x07\x1b]9;4;3;\x07";
        let tick = "\x1b[?2026h\x1b[?25l\x1b[2D\x1b[4B\r\x1b[7A\x1b[38;2;215;119;87m\u{2736}\x1b[25G\x1b[38;2;153;153;153m7\x1b[39m\r\r\n\r\n\r\n\x1b[2C\x1b[4A\x1b[?25h\x1b[?2026l";
        let running = format!("{footer}{start}{}", tick.repeat(3));
        assert_eq!(progress(running.as_bytes()), Some(true));
        // The spinner itself is enough even if capture missed the report.
        assert_eq!(input_ready(running.as_bytes(), false), Err(Busy::Running));
        assert_eq!(input_ready(running.as_bytes(), true), Err(Busy::Running));
        // The turn ends with a summary line, an empty prompt and a cleared
        // progress report. With both the empty prompt and cleared report, the
        // incremental turn-end screen is idle; without an empty prompt or with
        // a draft it stays unrecognized.
        let end = "\x1b[?2026h\x1b[2K\x1b[G\x1b[1A\r\x1b[6A\u{273b}\x1b[3GBaked for 2s\x1b[K\r\x1b[3B\u{276f} \x1b[?2026l\x1b]0;\u{2733} Acme task\x07\x1b]9;4;0;\x07";
        let finished = format!("{running}{end}");
        assert_eq!(progress(finished.as_bytes()), Some(false));
        assert_eq!(input_ready(finished.as_bytes(), false), Ok(()));
        let summary_only = format!(
            "{running}\x1b[?2026h\x1b[2K\x1b[G\u{273b}\x1b[3GBaked for 2s\x1b[?2026l\x1b]9;4;0;\x07"
        );
        assert_eq!(
            input_ready(summary_only.as_bytes(), false),
            Err(Busy::Unknown)
        );
        let drafted_end =
            format!("{running}\x1b[?2026h\x1b[2K\x1b[G\u{276f} draft\x1b[?2026l\x1b]9;4;0;\x07");
        assert_eq!(
            input_ready(drafted_end.as_bytes(), false),
            Err(Busy::Unknown)
        );
        // A running report never hides a prompt.
        assert_eq!(input_ready(PERMISSION, true), Err(Busy::Prompt));
    }

    #[test]
    fn mcp_elicitation_prompts_and_active_working_frames_are_classified() {
        let elicitation = concat!(
            "\x1b[?2026h",
            "MCP server \u{201c}hub\u{201d} requests your input\r\n",
            "Claude Code approval \u{b7} execution 0123456789abcdef0123456789abcdef\r\n",
            "Allow \"Bash\" once?\r\n",
            "  Accept    \u{276f} Decline\r\n",
            "\u{2191}/\u{2193} to navigate \u{b7} esc to answer later",
            "\x1b[?2026l\x1b]9;Claude Code needs your input\x07",
        );
        assert_eq!(
            input_ready(elicitation.as_bytes(), false),
            Err(Busy::Prompt)
        );
        assert_eq!(input_ready(elicitation.as_bytes(), true), Err(Busy::Prompt));
        #[cfg(target_os = "macos")]
        assert_eq!(prompt_kind(elicitation.as_bytes()), "approval");

        let form = concat!(
            "\x1b[?2026h",
            "MCP server \"acme\" requests your input\r\n",
            "Choose a target environment\r\n",
            "  Accept    \u{276f} Decline\r\n",
            "\u{2191}/\u{2193} to navigate \u{b7} esc to answer later\x1b[?2026l",
        );
        assert_eq!(input_ready(form.as_bytes(), false), Err(Busy::Prompt));
        #[cfg(target_os = "macos")]
        assert_eq!(prompt_kind(form.as_bytes()), "question");

        // A line erase inside a synchronized update must not drop "esc to interrupt".
        let sync_with_erase = concat!(
            "\x1b[?2026h",
            "\u{2736} Creating\u{2026}\r\n",
            "esc to interrupt \u{b7} \u{2190} 1 agent\r\n",
            "\x1b[2K\x1b[GAllowed by auto mode",
            "\x1b[?2026l",
        );
        assert_eq!(
            input_ready(sync_with_erase.as_bytes(), false),
            Err(Busy::Working)
        );
        // Active hook progress (standalone or parenthesized) classifies as Working
        // even without OSC 9;4;3.
        let hooks = "\x1b[?2026hrunning PreToolUse hooks\u{2026} 0/2\x1b[?2026l";
        assert_eq!(input_ready(hooks.as_bytes(), false), Err(Busy::Working));
        let inline_hooks = "\x1b[?2026h\u{273d} Elucidating\u{2026} (running SessionStart hooks\u{2026} 1/2 \u{b7} 0s)\x1b[?2026l";
        assert_eq!(
            input_ready(inline_hooks.as_bytes(), false),
            Err(Busy::Working)
        );
        // Bare spinner-verb and timer/token redraws classify as Running (never
        // Unknown and never resolving a pending prompt on their own).
        let spinner_verb = "\x1b[?2026h\u{2736} Creating\u{2026} (12s)\x1b[?2026l";
        assert_eq!(
            input_ready(spinner_verb.as_bytes(), false),
            Err(Busy::Running)
        );
        let spinner_timer = "\x1b[?2026h\u{2736} 1m 12s \u{b7} \u{2193} 450 tokens\x1b[?2026l";
        assert_eq!(
            input_ready(spinner_timer.as_bytes(), false),
            Err(Busy::Running)
        );
        // Full idle redraw with a transcript line starting with a spinner glyph
        // and ellipsis must remain idle when idle markers are present.
        let idle_with_transcript_bullet =
            "\x1b[2J\u{b7} Loading config\u{2026}\r\n\u{276f} \r\n? for shortcuts";
        assert_eq!(
            input_ready(idle_with_transcript_bullet.as_bytes(), false),
            Ok(())
        );
    }

    #[test]
    fn progress_reads_the_last_complete_report() {
        assert_eq!(progress(b""), None);
        assert_eq!(
            progress(b"\x1b]9;Claude is waiting for your input\x07"),
            None
        );
        // A report split before its state is incomplete until the rest arrives.
        assert_eq!(progress(b"\x1b]9;4;"), None);
        assert_eq!(progress(b"\x1b]9;4;0;\x07 \x1b]9;4;3;\x07"), Some(true));
        assert_eq!(progress(b"\x1b]9;4;3;\x07 \x1b]9;4;0;\x07"), Some(false));
        assert_eq!(progress(b"\x1b]9;4;3;\x07 \x1b]9;4;2;100\x07"), Some(false));
        assert_eq!(
            progress(b"\x1b]9;4;3;\x07 \x1b]9;4;x\x07 \x1b]9;4;"),
            Some(true)
        );
        assert_eq!(progress(b"\x1b]9;4;3;\x1b\\"), Some(true));
        // A state before its terminator, a cut terminator or a malformed
        // payload does not replace the last complete report.
        for pending in [
            &b"\x1b]9;4;0"[..],
            b"\x1b]9;4;0;",
            b"\x1b]9;4;0;\x1b",
            b"\x1b]9;4;0x\x07",
            b"\x1b]9;4;0;1a\x07",
            b"\x1b]9;4;0\x1b[?2026h",
        ] {
            let mut bytes = b"\x1b]9;4;3;\x07".to_vec();
            bytes.extend_from_slice(pending);
            assert_eq!(progress(&bytes), Some(true), "{pending:?}");
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_redrawn_choice_does_not_repeat_the_previous_permission_request() {
        assert_eq!(prompt_kind(PERMISSION), "approval");
        let mut screen = PERMISSION.to_vec();
        screen.extend_from_slice(b"\x1b[2JDo you want to see more?\r\nEnter to select");
        assert_eq!(prompt_kind(&screen), "question");
        assert!(!excerpt(&screen).contains("Bash command"));
    }

    #[test]
    fn an_agent_question_in_its_answer_text_is_not_a_prompt() {
        // The agent asked the orchestrator a question and went idle; its
        // answer text is redrawn above the idle input prompt.
        let mut asked = b"\x1b[2K\x1b[G Do you want me to also update the docs? Would you like option 1. Yes?\r\n".to_vec();
        asked.extend_from_slice(b"\xe2\x94\x82 > \xe2\x94\x82\r\n ? for shortcuts");
        assert_eq!(input_ready(&asked, false), Ok(()));
    }

    #[test]
    fn prompts_running_turns_and_unrecognized_output_refuse() {
        assert_eq!(input_ready(PERMISSION, false), Err(Busy::Prompt));
        // A prompt that still shows the shortcut hint is still a prompt.
        let mut both = PERMISSION.to_vec();
        both.extend_from_slice(b"\r\n ? for shortcuts");
        assert_eq!(input_ready(&both, false), Err(Busy::Prompt));
        let working =
            b"\x1b[2K\x1b[G\xe2\x9c\xbb Thinking\xe2\x80\xa6 (esc to interrupt)\r\n ? for shortcuts";
        assert_eq!(input_ready(working, false), Err(Busy::Working));
        assert_eq!(input_ready(b"", false), Err(Busy::Unknown));
        assert_eq!(input_ready(b"\x1b[2Kloading", false), Err(Busy::Unknown));
        // A partial redraw after the idle screen is unrecognized, not idle.
        let mut partial = IDLE.to_vec();
        partial.extend_from_slice(b"\x1b[2K\x1b[G> draft");
        assert_eq!(input_ready(&partial, false), Err(Busy::Unknown));
    }

    #[test]
    fn escape_sequences_cannot_hide_or_fake_markers() {
        assert_eq!(
            visible_text(b"\x1b]0;title? for shortcuts\x07Do \x1b[1myou\x1b[0m want"),
            "Do you want"
        );
    }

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
