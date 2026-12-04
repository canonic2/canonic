//! Claude Code's `--output-format stream-json` in a prompted, one-turn
//! terminal: milestones from its events, and the readable text that
//! text-mode `--print` would have shown, for the transcript and anyone
//! attached.
//!
//! Only the final `result` is rendered, as text mode prints only that. Lines
//! that are not JSON events, such as warnings on the shared terminal, pass
//! through unchanged.

use crate::features::agents::milestones::{Event, Source};
use serde_json::{Value, json};

/// The longest event line kept. Claude Code writes tool results into events,
/// so a line can be large; a longer one is dropped and reported as unknown.
const LINE_LIMIT: usize = 4 * 1024 * 1024;
/// Characters of a tool input or error kept in a milestone.
const EXCERPT_CHARS: usize = 512;

#[derive(Debug, Default, PartialEq, Eq)]
enum Line {
    /// At the start of a line.
    #[default]
    Start,
    /// Inside a line that may be an event.
    Event,
    /// Inside a line that is not an event, passed through as it arrives.
    Text,
    /// Inside an event line past the limit, discarded.
    Overflow,
}

#[derive(Debug, Default)]
pub(crate) struct Reader {
    state: Line,
    line: Vec<u8>,
}

impl Reader {
    /// Reads `bytes` from the terminal, appending what a person should see to
    /// `rendered` and milestones to `events`.
    pub(crate) fn feed(&mut self, bytes: &[u8], rendered: &mut Vec<u8>, events: &mut Vec<Event>) {
        for segment in bytes.split_inclusive(|byte| *byte == b'\n') {
            let ended = segment.ends_with(b"\n");
            if self.state == Line::Start {
                self.state = if segment.first() == Some(&b'{') {
                    Line::Event
                } else {
                    Line::Text
                };
            }
            match self.state {
                Line::Text => rendered.extend_from_slice(segment),
                Line::Event if self.line.len() + segment.len() > LINE_LIMIT => {
                    self.line = Vec::new();
                    self.state = Line::Overflow;
                    events.push(unknown("structured_line_too_long"));
                }
                Line::Event => self.line.extend_from_slice(segment),
                Line::Overflow | Line::Start => {}
            }
            if ended {
                if self.state == Line::Event {
                    let line = std::mem::take(&mut self.line);
                    Self::event(&line, rendered, events);
                }
                self.state = Line::Start;
            }
        }
    }

    /// Ends the stream. A last line without its newline is still read as an
    /// event when it is a complete one, otherwise shown as it is.
    pub(crate) fn finish(&mut self, rendered: &mut Vec<u8>, events: &mut Vec<Event>) {
        let line = std::mem::take(&mut self.line);
        if self.state == Line::Event {
            Self::event(&line, rendered, events);
        }
        self.state = Line::Start;
    }

    fn event(line: &[u8], rendered: &mut Vec<u8>, events: &mut Vec<Event>) {
        let event = serde_json::from_slice::<Value>(line.trim_ascii_end())
            .ok()
            .filter(|event| event["type"].is_string());
        let Some(event) = event else {
            rendered.extend_from_slice(line);
            return;
        };
        if event["type"] == "result" {
            result(&event, rendered, events);
        }
    }
}

/// The turn's end: its text for the terminal, then one milestone per denied
/// tool, a question when the denied tool was one, and the settled turn.
fn result(event: &Value, rendered: &mut Vec<u8>, events: &mut Vec<Event>) {
    let errors: Vec<&str> = event["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let has_errors = !errors.is_empty();
    let errors = errors.join("\n");
    let text = event["result"]
        .as_str()
        .filter(|text| !text.is_empty())
        .unwrap_or(&errors);
    if !text.is_empty() {
        write_lines(rendered, text);
    }
    for denial in event["permission_denials"].as_array().into_iter().flatten() {
        let tool = denial["tool_name"].as_str().unwrap_or("unknown");
        let input = &denial["tool_input"];
        let input_excerpt = excerpt(&input.to_string());
        write_lines(
            rendered,
            &format!("Claude Code denied {tool}: a prompted turn has no permission prompt"),
        );
        events.push(Event::new(
            "agent.tool_denied",
            Source::Structured,
            json!({"tool": tool, "excerpt": input_excerpt}),
        ));
        if tool == "AskUserQuestion" {
            let questions: Vec<&str> = input["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|question| question["question"].as_str())
                .collect();
            let asked = if questions.is_empty() {
                input_excerpt
            } else {
                excerpt(&questions.join("\n"))
            };
            events.push(Event::new(
                "agent.needs_input",
                Source::Structured,
                json!({"kind": "question", "excerpt": asked}),
            ));
        }
    }
    let completed = event["is_error"] == false && event["subtype"] == "success";
    let mut settled = json!({
        "outcome": if completed { "completed" } else { "failed" },
        "subtype": event["subtype"],
    });
    if let Some(reason) = event["terminal_reason"].as_str() {
        settled["terminal_reason"] = json!(reason);
    }
    if !completed && has_errors {
        settled["error"] = json!(excerpt(&errors));
    }
    events.push(Event::new(
        "agent.turn_settled",
        Source::Structured,
        settled,
    ));
}

/// Text as terminal lines.
fn write_lines(rendered: &mut Vec<u8>, text: &str) {
    for line in text.lines() {
        rendered.extend_from_slice(line.as_bytes());
        rendered.extend_from_slice(b"\r\n");
    }
}

fn excerpt(text: &str) -> String {
    let mut excerpt: String = text.chars().take(EXCERPT_CHARS).collect();
    if excerpt.len() < text.len() {
        excerpt.push('…');
    }
    excerpt
}

fn unknown(reason: &str) -> Event {
    Event::new(
        "agent.unknown",
        Source::Structured,
        json!({"reason": reason}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(chunks: &[&[u8]]) -> (String, Vec<(&'static str, Value)>) {
        let mut reader = Reader::default();
        let (mut rendered, mut events) = (Vec::new(), Vec::new());
        for chunk in chunks {
            reader.feed(chunk, &mut rendered, &mut events);
        }
        reader.finish(&mut rendered, &mut events);
        (
            String::from_utf8(rendered).unwrap(),
            events
                .into_iter()
                .map(|event| (event.kind, event.fields))
                .collect(),
        )
    }

    #[test]
    fn a_result_split_across_reads_renders_its_text_and_settles_the_turn() {
        let line = br#"{"type":"result","subtype":"success","is_error":false,"result":"Done.\nAll tests pass","terminal_reason":"completed","num_turns":3}"#;
        let (head, tail) = line.split_at(40);
        let (text, events) = read(&[
            b"{\"type\":\"system\",\"subtype\":\"init\"}\r\n",
            b"{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"Bash\",\"input\":{}}]}}\r\n",
            head,
            tail,
            b"\r\n",
        ]);
        assert_eq!(text, "Done.\r\nAll tests pass\r\n");
        assert_eq!(
            events,
            [(
                "agent.turn_settled",
                json!({"outcome":"completed","subtype":"success","terminal_reason":"completed"})
            )]
        );
    }

    #[test]
    fn denials_errors_and_questions_become_milestones() {
        let (text, events) = read(&[
            br#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["No conversation found"],"permission_denials":[{"tool_name":"Bash","tool_use_id":"a","tool_input":{"command":"rm -rf build"}},{"tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"Which API?"}]}},{"tool_input":{}}]}"#,
            b"\r\n",
        ]);
        assert!(
            text.starts_with("No conversation found\r\nClaude Code denied Bash"),
            "{text}"
        );
        let kinds: Vec<_> = events.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(
            kinds,
            [
                "agent.tool_denied",
                "agent.tool_denied",
                "agent.needs_input",
                "agent.tool_denied",
                "agent.turn_settled"
            ]
        );
        assert_eq!(events[0].1["excerpt"], r#"{"command":"rm -rf build"}"#);
        assert_eq!(
            events[2].1,
            json!({"kind":"question","excerpt":"Which API?"})
        );
        assert_eq!(events[3].1["tool"], "unknown");
        assert_eq!(events[4].1["outcome"], "failed");
        assert_eq!(events[4].1["error"], "No conversation found");
    }

    #[test]
    fn text_that_is_not_an_event_passes_through_and_long_lines_are_unknown() {
        let (text, events) =
            read(&[b"Warning: slow network\r\n{not json}\r\n{\"no\":\"type\"}\r\npartial"]);
        assert_eq!(
            text,
            "Warning: slow network\r\n{not json}\r\n{\"no\":\"type\"}\r\npartial"
        );
        assert_eq!(events, Vec::new());
        let long = [b"{".as_slice(), &vec![b'x'; LINE_LIMIT]].concat();
        let (text, events) = read(&[&long, b"x\r\nafter\r\n"]);
        assert_eq!(text, "after\r\n");
        assert_eq!(
            events,
            [(
                "agent.unknown",
                json!({"reason":"structured_line_too_long"})
            )]
        );
    }

    #[test]
    fn a_last_event_without_its_newline_still_settles_the_turn() {
        let (text, events) =
            read(&[br#"{"type":"result","subtype":"success","is_error":false,"result":"Done"}"#]);
        assert_eq!(text, "Done\r\n");
        assert_eq!(events[0].0, "agent.turn_settled");
        let (text, events) = read(&[br#"{"type":"result","#]);
        assert_eq!(text, r#"{"type":"result","#);
        assert_eq!(events, Vec::new());
    }
}
