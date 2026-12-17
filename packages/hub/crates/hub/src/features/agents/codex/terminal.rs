//! Codex CLI terminal status observation through OSC 7501 reports.
//!
//! Codex emits `ESC ] 7501 ; <key>=<value>(:<key>=<value>)* (BEL | ST)` with
//! `state` in `{idle, working, done, blocked, clear}`, optional `app=codex`,
//! and `kind` / `id` while blocked on user input.

/// The prefix of an OSC 7501 terminal status report.
const STATUS_REPORT: &[u8] = b"\x1b]7501;";
/// Largest accepted payload between `STATUS_REPORT` and its terminator.
const MAX_PAYLOAD_BYTES: usize = 240;
/// Longest complete OSC 7501 sequence [`report`] reads, so a sequence split
/// across output chunks can be rescanned without losing it.
#[cfg(target_os = "macos")]
pub(crate) const STATUS_REPORT_MAX: usize = STATUS_REPORT.len() + MAX_PAYLOAD_BYTES + 2;

/// The latest recognized Codex terminal state from an OSC 7501 report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    /// Codex is at its idle input prompt or reported a finished turn.
    Idle,
    /// Codex is running a turn.
    Working,
    /// Codex is waiting for a person to answer a prompt.
    Blocked {
        /// Hub milestone kind: `approval`, `question` or `unknown`.
        kind: &'static str,
        /// Optional identifier from `:id=...`, used only when the screen has
        /// no visible excerpt yet.
        id: Option<String>,
    },
}

/// One complete OSC 7501 status update in a byte slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Report {
    /// A recognized Codex terminal state.
    Status(Status),
    /// `state=clear`: forget the last reported status.
    Clear,
}

/// Every complete, well-formed Codex OSC 7501 report in `bytes`, in forward
/// order, each paired with the byte offset immediately after its terminator
/// (BEL or ST). Unterminated, overlong, malformed or non-Codex reports are
/// skipped.
pub(crate) fn reports(bytes: &[u8]) -> Vec<(usize, Report)> {
    let mut found = Vec::new();
    let mut cursor = 0;
    for start in memchr::memmem::find_iter(bytes, STATUS_REPORT) {
        if start < cursor {
            continue;
        }
        let rest = &bytes[start + STATUS_REPORT.len()..];
        let bounded = &rest[..rest.len().min(MAX_PAYLOAD_BYTES + 1)];
        let Some(end) = memchr::memchr2(b'\x07', b'\x1b', bounded) else {
            continue;
        };
        let terminator = if rest[end] == b'\x1b' {
            if rest.get(end + 1) != Some(&b'\\') {
                continue;
            }
            2
        } else {
            1
        };
        let after = start + STATUS_REPORT.len() + end + terminator;
        if let Some(report) = parse_payload(&rest[..end]) {
            found.push((after, report));
        }
        cursor = after;
    }
    found
}

fn parse_payload(raw: &[u8]) -> Option<Report> {
    if raw.iter().any(u8::is_ascii_control) {
        return None;
    }
    let payload = std::str::from_utf8(raw).ok()?;
    let mut state = None;
    let mut app = None;
    let mut kind = None;
    let mut id = None;
    for field in payload.split(':') {
        let (key, value) = field.split_once('=')?;
        if key.is_empty() || value.is_empty() {
            return None;
        }
        match key {
            "state" => state = Some(value),
            "app" => app = Some(value),
            "kind" => kind = Some(value),
            "id" => id = Some(value),
            _ => {}
        }
    }
    if app.is_some_and(|name| name != "codex") {
        return None;
    }
    match state? {
        "idle" | "done" => Some(Report::Status(Status::Idle)),
        "working" => Some(Report::Status(Status::Working)),
        "blocked" => Some(Report::Status(Status::Blocked {
            kind: match kind {
                Some("permission") => "approval",
                Some("question") => "question",
                _ => "unknown",
            },
            id: id.map(str::to_owned),
        })),
        "clear" => Some(Report::Clear),
        _ => None,
    }
}

/// The last lines of visible text in `output`'s final 4 KiB, at most
/// `EXCERPT_CHARS` characters, turning Codex's cursor-positioned cells
/// (`CSI row;col H`) back into readable lines and words. Falls back to `id`
/// when no visible text is present yet.
pub(crate) fn excerpt(output: &[u8], id: Option<&str>) -> String {
    const EXCERPT_LINES: usize = 12;
    const EXCERPT_CHARS: usize = 1024;
    let recent = &output[output.len().saturating_sub(4096)..];
    let start = memchr::memmem::rfind(recent, b"\x1b[2J").unwrap_or(0);
    let text = visible_text(&recent[start..]);
    let mut lines: Vec<_> = text
        .lines()
        .rev()
        .map(str::trim_end)
        .filter(|line| line.chars().filter(|c| c.is_alphabetic()).take(2).count() >= 2)
        .take(EXCERPT_LINES + 1)
        .collect();
    if lines.is_empty() {
        return id.unwrap_or_default().to_owned();
    }
    let clipped = lines.len() > EXCERPT_LINES;
    lines.truncate(EXCERPT_LINES);
    lines.reverse();
    let mut excerpt = lines.join("\n");
    if clipped {
        excerpt.insert(0, '…');
    }
    if excerpt.chars().count() > EXCERPT_CHARS
        && let Some((start, _)) = excerpt.char_indices().nth_back(EXCERPT_CHARS - 2)
    {
        excerpt.replace_range(..start, "…");
    }
    excerpt
}

/// Printable text from Codex's TUI output without escape sequences or control
/// characters. Ratatui positions words and rows with `CSI row;col H`, so a
/// row change becomes a newline and a move on the same row becomes a space.
fn visible_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut visible = String::with_capacity(text.len());
    let mut params = String::new();
    let mut chars = text.chars().peekable();
    let mut row: Option<u32> = None;
    while let Some(character) = chars.next() {
        if character == '\u{1b}' {
            match chars.next() {
                Some('[') => {
                    params.clear();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            match next {
                                'C' | 'G' => visible.push(' '),
                                'H' | 'f' => {
                                    let next_row = params
                                        .split(';')
                                        .next()
                                        .and_then(|part| part.parse::<u32>().ok())
                                        .unwrap_or(1);
                                    if !visible.is_empty() && !visible.ends_with('\n') {
                                        if row == Some(next_row) {
                                            visible.push(' ');
                                        } else {
                                            visible.push('\n');
                                        }
                                    }
                                    row = Some(next_row);
                                }
                                _ => {}
                            }
                            break;
                        }
                        if params.len() < 32 {
                            params.push(next);
                        }
                    }
                }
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
            row = None;
        } else if !character.is_control() {
            visible.push(character);
        }
    }
    visible
}

#[cfg(test)]
mod tests {
    use super::*;

    fn last(bytes: &[u8]) -> Option<Report> {
        reports(bytes).into_iter().last().map(|(_, report)| report)
    }

    #[test]
    fn report_reads_every_codex_state_and_terminator() {
        assert_eq!(last(b""), None);
        assert_eq!(
            last(b"\x1b]7501;state=idle:app=codex\x1b\\"),
            Some(Report::Status(Status::Idle))
        );
        assert_eq!(
            last(b"\x1b]7501;state=working:app=codex\x07"),
            Some(Report::Status(Status::Working))
        );
        assert_eq!(
            last(b"\x1b]7501;state=done:app=codex\x1b\\"),
            Some(Report::Status(Status::Idle))
        );
        assert_eq!(
            last(b"\x1b]7501;state=blocked:app=codex:kind=permission:id=startup/hooks\x1b\\"),
            Some(Report::Status(Status::Blocked {
                kind: "approval",
                id: Some("startup/hooks".into()),
            }))
        );
        assert_eq!(
            last(b"\x1b]7501;state=blocked:app=codex:kind=question:id=ask\x07"),
            Some(Report::Status(Status::Blocked {
                kind: "question",
                id: Some("ask".into()),
            }))
        );
        assert_eq!(
            last(b"\x1b]7501;state=blocked:app=codex:kind=auth\x1b\\"),
            Some(Report::Status(Status::Blocked {
                kind: "unknown",
                id: None,
            }))
        );
        assert_eq!(last(b"\x1b]7501;state=clear\x1b\\"), Some(Report::Clear));
        let sequence =
            b"\x1b]7501;state=working:app=codex\x1b\\done\x1b]7501;state=done:app=codex\x07";
        let parsed: Vec<_> = reports(sequence)
            .into_iter()
            .map(|(_, report)| report)
            .collect();
        assert_eq!(
            parsed,
            [
                Report::Status(Status::Working),
                Report::Status(Status::Idle),
            ]
        );
    }

    #[test]
    fn malformed_unterminated_overlong_and_foreign_reports_are_skipped() {
        let prefix = "state=blocked:app=codex:kind=permission:id=";
        let exact_id = "x".repeat(MAX_PAYLOAD_BYTES - prefix.len());
        for terminator in ["\x07", "\x1b\\"] {
            let exact = format!("\x1b]7501;{prefix}{exact_id}{terminator}");
            assert_eq!(
                last(exact.as_bytes()),
                Some(Report::Status(Status::Blocked {
                    kind: "approval",
                    id: Some(exact_id.clone()),
                })),
                "exact 240-byte payload should be accepted"
            );
            let too_long = format!("\x1b]7501;{prefix}{exact_id}x{terminator}");
            assert_eq!(
                last(too_long.as_bytes()),
                None,
                "241-byte payload should be rejected"
            );
        }
        let overlong = format!("\x1b]7501;{prefix}{exact_id}x\x07");
        for invalid in [
            &b"\x1b]7501;"[..],
            b"\x1b]7501;state=idle",
            b"\x1b]7501;state=idle\x1b",
            b"\x1b]7501;state=idle\x1b[?2026h",
            b"\x1b]7501;\x07",
            b"\x1b]7501;state=\x07",
            b"\x1b]7501;state=idle:bogus\x07",
            b"\x1b]7501;state=mystery:app=codex\x07",
            b"\x1b]7501;state=working:app=other\x07",
            b"\x1b]7501;state=idle\n:app=codex\x07",
            overlong.as_bytes(),
        ] {
            let mut bytes = b"\x1b]7501;state=working:app=codex\x1b\\".to_vec();
            bytes.extend_from_slice(invalid);
            assert_eq!(
                last(&bytes),
                Some(Report::Status(Status::Working)),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn redraw_fragments_do_not_displace_an_approval() {
        let noise = "m\n2\n◦\n•\n3\n◦\n".repeat(6);
        assert_eq!(excerpt(noise.as_bytes(), None), "");
        let prompt = format!("Run cargo build?\n{noise}");
        assert_eq!(excerpt(prompt.as_bytes(), None), "Run cargo build?");
    }

    #[test]
    fn excerpt_formats_codex_cursor_positioned_prompt_and_falls_back_to_id() {
        let prompt = b"\x1b[7;1H\x1b[1m  1. Review hooks\x1b[8;3H\x1b[22m2.\x1b[8;6HTrust\x1b[8;12Hall\x1b[8;16Hand\x1b[8;20Hcontinue\x1b[9;3H3.\x1b[9;6HContinue\x1b[9;15Hwithout\x1b[9;23Htrusting\x1b]7501;state=blocked:app=codex:kind=permission:id=startup/hooks\x1b\\";
        assert_eq!(
            excerpt(prompt, Some("startup/hooks")),
            "  1. Review hooks\n2. Trust all and continue\n3. Continue without trusting"
        );
        assert_eq!(
            excerpt(
                b"\x1b]7501;state=blocked:app=codex:kind=permission:id=startup/hooks\x1b\\",
                Some("startup/hooks")
            ),
            "startup/hooks"
        );
        assert_eq!(excerpt(b"", None), "");
        // Keeps at most the last 12 non-empty lines and 1024 multibyte characters.
        let many_lines = (1..=15)
            .map(|n| format!("line-{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let clipped_lines = excerpt(many_lines.as_bytes(), None);
        assert_eq!(clipped_lines.lines().count(), 12);
        assert!(clipped_lines.starts_with("…line-4\n"));
        assert!(clipped_lines.ends_with("\nline-15"));
        let multibyte = "é".repeat(1200);
        let clipped_chars = excerpt(multibyte.as_bytes(), None);
        assert_eq!(clipped_chars.chars().count(), 1024);
    }
}
