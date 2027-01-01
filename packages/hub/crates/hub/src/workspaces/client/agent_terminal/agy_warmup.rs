//! Interactive `/mcp` warmup for Antigravity (`agy`) terminals.
//!
//! Antigravity CLI 1.6.x starts configured MCP servers asynchronously after
//! Turn #1 begins when launched with `--prompt-interactive=<prompt>`, leaving
//! Turn #1 without `call_mcp_tool` or `<mcp_servers>` across every step of
//! that turn. Opening `/mcp` once the TUI is ready, waiting for servers to
//! settle, closing the overlay with Escape, and pasting the initial prompt
//! exposes the configured MCP tools on Turn #1.

use std::time::{Duration, Instant};

const PROMPT_FLAG: &str = "--prompt-interactive=";
const READY_TIMEOUT: Duration = Duration::from_secs(15);
const READY_QUIET: Duration = Duration::from_millis(200);
const PANEL_TIMEOUT: Duration = Duration::from_secs(3);
const MIN_PANEL_SETTLE: Duration = Duration::from_millis(600);
const MARKER_FALLBACK: Duration = Duration::from_millis(2500);
const SETTLE_QUIET: Duration = Duration::from_millis(350);
const MCP_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_millis(1500);
const PASTE_DELAY: Duration = Duration::from_millis(150);
const ENTER_DELAY: Duration = Duration::from_millis(100);

/// Removes `--prompt-interactive=<prompt>` from `argv` and returns the prompt
/// when it can be pasted safely into the interactive terminal.
pub(crate) fn extract_prompt(argv: &mut Vec<String>) -> Option<String> {
    let index = argv
        .iter()
        .rposition(|argument| argument.starts_with(PROMPT_FLAG))?;
    let prompt = argv[index].strip_prefix(PROMPT_FLAG)?.to_owned();
    crate::features::agents::submission(&prompt)?;
    argv.remove(index);
    Some(prompt)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    WaitReady {
        ready_since: Option<Instant>,
    },
    WaitMcpPanel {
        sent_at: Instant,
    },
    WaitMcpSettled {
        opened_at: Instant,
        quiet_since: Option<Instant>,
    },
    ClosingPanel {
        sent_at: Instant,
    },
    PastePrompt {
        ready_at: Instant,
    },
    SubmitEnter {
        pasted_at: Instant,
    },
    Done,
}

/// Pure screen-driven state machine for warming up `/mcp` before submitting
/// an `agy` terminal's initial prompt.
pub(crate) struct AgyWarmup {
    prompt: String,
    phase: Phase,
    started: Instant,
}

impl AgyWarmup {
    pub(crate) fn new(prompt: String, now: Instant) -> Self {
        Self {
            prompt,
            phase: Phase::WaitReady { ready_since: None },
            started: now,
        }
    }

    pub(crate) fn is_done(&self) -> bool {
        self.phase == Phase::Done
    }

    /// Cancels any pending input (for example when a local operator attaches).
    pub(crate) fn abort(&mut self) {
        self.phase = Phase::Done;
    }

    /// Inspects the latest visible screen text and returns bytes to write to
    /// the terminal when the next warmup step is ready.
    pub(crate) fn poll(&mut self, screen: &str, now: Instant) -> Option<Vec<u8>> {
        match self.phase {
            Phase::WaitReady { ready_since } => {
                if now.saturating_duration_since(self.started) >= READY_TIMEOUT {
                    self.phase = Phase::Done;
                    return None;
                }
                if tui_ready(screen) {
                    let since = ready_since.unwrap_or(now);
                    if now.saturating_duration_since(since) >= READY_QUIET {
                        self.phase = Phase::WaitMcpPanel { sent_at: now };
                        return Some(b"/mcp\r".to_vec());
                    }
                    self.phase = Phase::WaitReady {
                        ready_since: Some(since),
                    };
                } else {
                    self.phase = Phase::WaitReady { ready_since: None };
                }
                None
            }
            Phase::WaitMcpPanel { sent_at } => {
                if mcp_panel_visible(screen) {
                    self.phase = Phase::WaitMcpSettled {
                        opened_at: now,
                        quiet_since: None,
                    };
                    return None;
                }
                if now.saturating_duration_since(sent_at) >= PANEL_TIMEOUT {
                    self.phase = Phase::PastePrompt { ready_at: now };
                    return Some(b"\x1b".to_vec());
                }
                None
            }
            Phase::WaitMcpSettled {
                opened_at,
                quiet_since,
            } => self.poll_mcp_settled(screen, now, opened_at, quiet_since),
            Phase::ClosingPanel { sent_at } => {
                if !mcp_panel_visible(screen)
                    || now.saturating_duration_since(sent_at) >= CLOSE_TIMEOUT
                {
                    self.phase = Phase::PastePrompt { ready_at: now };
                }
                None
            }
            Phase::PastePrompt { ready_at } => {
                if now.saturating_duration_since(ready_at) < PASTE_DELAY {
                    return None;
                }
                let Some(mut bytes) = crate::features::agents::submission(&self.prompt) else {
                    self.phase = Phase::Done;
                    return None;
                };
                // Send bracketed paste first, then Enter on a later tick so the
                // TUI exits paste mode before submitting multi-line prompts.
                if bytes.last() == Some(&b'\r') {
                    bytes.pop();
                }
                self.phase = Phase::SubmitEnter { pasted_at: now };
                Some(bytes)
            }
            Phase::SubmitEnter { pasted_at } => {
                if now.saturating_duration_since(pasted_at) < ENTER_DELAY {
                    return None;
                }
                self.phase = Phase::Done;
                Some(b"\r".to_vec())
            }
            Phase::Done => None,
        }
    }

    fn poll_mcp_settled(
        &mut self,
        screen: &str,
        now: Instant,
        opened_at: Instant,
        quiet_since: Option<Instant>,
    ) -> Option<Vec<u8>> {
        if !mcp_panel_visible(screen) {
            self.phase = Phase::PastePrompt { ready_at: now };
            return None;
        }
        let elapsed = now.saturating_duration_since(opened_at);
        if elapsed >= MCP_TIMEOUT {
            self.phase = Phase::ClosingPanel { sent_at: now };
            return Some(b"\x1b".to_vec());
        }
        let ready = elapsed >= MIN_PANEL_SETTLE
            && !mcp_initializing(screen)
            && (mcp_settled_marker(screen) || elapsed >= MARKER_FALLBACK);
        if ready {
            let since = quiet_since.unwrap_or(now);
            if now.saturating_duration_since(since) >= SETTLE_QUIET {
                self.phase = Phase::ClosingPanel { sent_at: now };
                return Some(b"\x1b".to_vec());
            }
            self.phase = Phase::WaitMcpSettled {
                opened_at,
                quiet_since: Some(since),
            };
        } else {
            self.phase = Phase::WaitMcpSettled {
                opened_at,
                quiet_since: None,
            };
        }
        None
    }
}

fn tui_ready(screen: &str) -> bool {
    if mcp_panel_visible(screen) || blocking_dialog(screen) {
        return false;
    }
    let has_footer = screen.contains("? for shortcuts");
    let has_prompt = screen.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == ">" || trimmed.starts_with("> ") || trimmed == "❯" || trimmed.starts_with("❯ ")
    });
    has_footer && has_prompt
}

fn blocking_dialog(screen: &str) -> bool {
    let lower = screen.to_ascii_lowercase();
    [
        "do you trust",
        "trust this folder",
        "trust workspace",
        "sign in",
        "enter your api key",
        "select authentication",
        "choose a login",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn mcp_panel_visible(screen: &str) -> bool {
    screen.contains("MCP Servers")
        || (screen.contains("esc exit")
            && (screen.contains("Plugins")
                || screen.contains("Tools:")
                || screen.to_ascii_lowercase().contains("initializing")))
}

fn mcp_initializing(screen: &str) -> bool {
    screen.to_ascii_lowercase().contains("initializing")
        || screen
            .chars()
            .any(|ch| ('\u{2800}'..='\u{28ff}').contains(&ch))
}

fn mcp_settled_marker(screen: &str) -> bool {
    screen.contains('✓')
        || screen.contains('✗')
        || screen.contains('✕')
        || screen.contains('⚠')
        || screen.contains("Tools:")
        || screen.contains("Error:")
        || screen.contains("No MCP servers")
        || {
            let lower = screen.to_ascii_lowercase();
            lower.contains("failed") || lower.contains("disabled") || lower.contains("auth")
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    const READY_SCREEN: &str = "────────────────\n>\n────────────────\n? for shortcuts  Gemini";
    const MCP_LOADING: &str =
        "MCP Servers\n\nPlugins\n>  ⣷ hub  initializing...\n\nKeyboard: ↑/↓ navigate  esc exit";
    const MCP_READY: &str = "MCP Servers\n\nPlugins\n>  ✓ hub  Tools: agent_report\n   ✓ shield  Tools: session_mode_set\n\nKeyboard: ↑/↓ navigate  esc exit";

    #[test]
    fn extracts_only_submittable_prompt_interactive_argument() {
        let mut argv = vec![
            "agy".into(),
            "--settings".into(),
            "{}".into(),
            "--prompt-interactive=Review\nnow".into(),
        ];
        assert_eq!(extract_prompt(&mut argv).as_deref(), Some("Review\nnow"));
        assert_eq!(argv, vec!["agy", "--settings", "{}"]);

        let mut control = vec!["agy".into(), "--prompt-interactive=bad\x1bprompt".into()];
        assert_eq!(extract_prompt(&mut control), None);
        assert_eq!(control.len(), 2);
    }

    #[test]
    fn warms_up_mcp_and_submits_prompt_after_servers_settle() {
        let t0 = Instant::now();
        let mut warmup = AgyWarmup::new("Line 1\nLine 2".into(), t0);

        // Wait for ready + quiet period.
        assert_eq!(warmup.poll(READY_SCREEN, t0), None);
        assert_eq!(
            warmup.poll(READY_SCREEN, t0 + READY_QUIET),
            Some(b"/mcp\r".to_vec())
        );

        // Panel opens and stays loading while initializing / spinner shows.
        let t1 = t0 + READY_QUIET + Duration::from_millis(100);
        assert_eq!(warmup.poll(MCP_LOADING, t1), None);
        assert_eq!(warmup.poll(MCP_LOADING, t1 + Duration::from_secs(2)), None);

        // Servers finish -> settle quiet -> Escape.
        let t2 = t1 + Duration::from_secs(2) + Duration::from_millis(100);
        assert_eq!(warmup.poll(MCP_READY, t2), None);
        assert_eq!(
            warmup.poll(MCP_READY, t2 + SETTLE_QUIET),
            Some(b"\x1b".to_vec())
        );

        // Panel closes -> brief delay -> bracketed paste -> Enter -> Done.
        let t3 = t2 + SETTLE_QUIET + Duration::from_millis(50);
        assert_eq!(warmup.poll(READY_SCREEN, t3), None);
        assert_eq!(
            warmup.poll(READY_SCREEN, t3 + PASTE_DELAY),
            Some(b"\x1b[200~Line 1\nLine 2\x1b[201~".to_vec())
        );
        assert_eq!(
            warmup.poll(READY_SCREEN, t3 + PASTE_DELAY + ENTER_DELAY),
            Some(b"\r".to_vec())
        );
        assert!(warmup.is_done());
        assert_eq!(warmup.poll(READY_SCREEN, t3 + Duration::from_secs(1)), None);
    }

    #[test]
    fn never_types_into_trust_or_login_dialogs_and_aborts_on_timeout_or_attach() {
        let t0 = Instant::now();
        let mut warmup = AgyWarmup::new("hello".into(), t0);
        let trust = "Do you trust this workspace?\n>\n? for shortcuts";
        assert_eq!(warmup.poll(trust, t0), None);
        assert_eq!(warmup.poll(trust, t0 + Duration::from_secs(5)), None);
        assert_eq!(warmup.poll(trust, t0 + READY_TIMEOUT), None);
        assert!(warmup.is_done());

        let mut attached = AgyWarmup::new("hello".into(), t0);
        attached.abort();
        assert!(attached.is_done());
        assert_eq!(attached.poll(READY_SCREEN, t0 + READY_QUIET), None);
    }

    #[test]
    fn mcp_timeout_still_closes_panel_and_delivers_prompt() {
        let t0 = Instant::now();
        let mut warmup = AgyWarmup::new("hello".into(), t0);
        assert_eq!(warmup.poll(READY_SCREEN, t0), None);
        assert_eq!(
            warmup.poll(READY_SCREEN, t0 + READY_QUIET),
            Some(b"/mcp\r".to_vec())
        );
        let t1 = t0 + READY_QUIET + Duration::from_millis(50);
        assert_eq!(warmup.poll(MCP_LOADING, t1), None);
        assert_eq!(
            warmup.poll(MCP_LOADING, t1 + MCP_TIMEOUT),
            Some(b"\x1b".to_vec())
        );
        let t2 = t1 + MCP_TIMEOUT + Duration::from_millis(50);
        assert_eq!(warmup.poll(READY_SCREEN, t2), None);
        assert_eq!(
            warmup.poll(READY_SCREEN, t2 + PASTE_DELAY),
            Some(b"\x1b[200~hello\x1b[201~".to_vec())
        );
        assert_eq!(
            warmup.poll(READY_SCREEN, t2 + PASTE_DELAY + ENTER_DELAY),
            Some(b"\r".to_vec())
        );
        assert!(warmup.is_done());
    }
}
