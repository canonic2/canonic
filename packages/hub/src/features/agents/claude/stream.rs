//! Claude Code's `--output-format stream-json` in a prompted, one-turn
//! terminal: milestones from its events, and the readable text that
//! text-mode `--print` would have shown, for the transcript and anyone
//! attached.
//!
//! Progress is rendered as events arrive, so a person can tell a working
//! agent from a stuck one: a start line, the assistant's text, one line per
//! tool call and one per failed tool. Tool output and thinking are not shown.
//! The final `result` text follows unless it repeats the text just shown.
//! Lines that are not JSON events, such as warnings on the shared terminal,
//! pass through unchanged.

use crate::features::agents::milestones::{Event, Source};
use serde_json::{Value, json};

/// The longest event line kept. Claude Code writes tool results into events,
/// so a line can be large; a longer one is dropped and reported as unknown.
const LINE_LIMIT: usize = 4 * 1024 * 1024;
/// Characters of a tool input or error kept in a milestone or progress line.
const EXCERPT_CHARS: usize = 512;
/// Characters of one assistant text block shown while the turn runs.
const TEXT_CHARS: usize = 4096;
/// Tool input fields that say what a call does, most telling first.
const KEY_INPUTS: [&str; 9] = [
    "command",
    "file_path",
    "notebook_path",
    "path",
    "pattern",
    "url",
    "query",
    "description",
    "prompt",
];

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
    /// The assistant text rendered in full as the latest progress, which a
    /// `result` repeating it does not render again.
    last_text: Option<String>,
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
                    // A line after the text means a result is no repeat.
                    self.last_text = None;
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
                    self.event(&line, rendered, events);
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
            self.event(&line, rendered, events);
        }
        self.state = Line::Start;
    }

    fn event(&mut self, line: &[u8], rendered: &mut Vec<u8>, events: &mut Vec<Event>) {
        let event = serde_json::from_slice::<Value>(line.trim_ascii_end())
            .ok()
            .filter(|event| event["type"].is_string());
        let Some(event) = event else {
            self.last_text = None;
            rendered.extend_from_slice(line);
            return;
        };
        let main = event["parent_tool_use_id"].is_null();
        match event["type"].as_str() {
            Some("system") if event["subtype"] == "init" => {
                self.last_text = None;
                let line = match event["model"].as_str() {
                    Some(model) => format!("Claude Code started ({})", one_line(model)),
                    None => "Claude Code started".to_owned(),
                };
                write_lines(rendered, &line);
            }
            Some("assistant") => {
                let blocks = event["message"]["content"].as_array().into_iter().flatten();
                for block in blocks {
                    match block["type"].as_str() {
                        // A subagent's text is its own working; its tool
                        // calls are enough to show it is busy.
                        Some("text") if main => self.text(block["text"].as_str(), rendered),
                        Some("tool_use") => {
                            self.last_text = None;
                            write_lines(rendered, &tool_line(block, main));
                        }
                        _ => {}
                    }
                }
            }
            Some("user") => {
                let blocks = event["message"]["content"].as_array().into_iter().flatten();
                for block in blocks {
                    if block["type"] != "tool_result" || block["is_error"] != true {
                        continue;
                    }
                    self.last_text = None;
                    let indent = if main { "" } else { "  " };
                    let line = match one_line(&content(block)) {
                        failure if failure.is_empty() => format!("{indent}  tool failed"),
                        failure => format!("{indent}  tool failed: {failure}"),
                    };
                    write_lines(rendered, &line);
                }
            }
            Some("result") => {
                let repeated = self.last_text.take().is_some_and(|last| {
                    event["result"].as_str().map(str::trim) == Some(last.trim())
                });
                result(&event, !repeated, rendered, events);
            }
            _ => {}
        }
    }

    /// One assistant text block, bounded; remembered when shown in full.
    fn text(&mut self, text: Option<&str>, rendered: &mut Vec<u8>) {
        let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
            return;
        };
        let shown: String = text.chars().take(TEXT_CHARS).collect();
        if shown.len() < text.len() {
            write_lines(rendered, &format!("{}…", printable(&shown)));
            self.last_text = None;
        } else {
            write_lines(rendered, &printable(text));
            self.last_text = Some(text.to_owned());
        }
    }
}

/// One line for a tool call: its name and what it acts on.
fn tool_line(block: &Value, main: bool) -> String {
    let name = one_line(block["name"].as_str().unwrap_or("unknown"));
    let input = &block["input"];
    let target = KEY_INPUTS
        .iter()
        .find_map(|key| input[key].as_str().filter(|value| !value.is_empty()))
        .map(str::to_owned)
        .or_else(|| {
            input
                .as_object()
                .filter(|input| !input.is_empty())
                .map(|_| input.to_string())
        });
    let indent = if main { "" } else { "  " };
    match target {
        Some(target) => format!("{indent}> {name}: {}", one_line(&target)),
        None => format!("{indent}> {name}"),
    }
}

/// A tool result's text, whether a string or text blocks.
fn content(block: &Value) -> String {
    match &block["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Text on one bounded line, without control characters.
fn one_line(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    excerpt(&printable(&words.join(" ")))
}

/// Text without control characters other than line breaks, so tool input
/// and output cannot send escape sequences to the attached terminal.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|character| *character == '\n' || !character.is_control())
        .collect()
}

/// The turn's end: its text for the terminal unless `show_text` is false,
/// then one milestone per denied tool, a question when the denied tool was
/// one, and the settled turn.
fn result(event: &Value, show_text: bool, rendered: &mut Vec<u8>, events: &mut Vec<Event>) {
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
    if show_text && !text.is_empty() {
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
        assert_eq!(
            text,
            "Claude Code started\r\n> Bash\r\nDone.\r\nAll tests pass\r\n"
        );
        assert_eq!(
            events,
            [(
                "agent.turn_settled",
                json!({"outcome":"completed","subtype":"success","terminal_reason":"completed"})
            )]
        );
    }

    /// Each event's progress is rendered by the read that completes it, not
    /// held until the turn ends.
    #[test]
    fn progress_is_rendered_as_each_event_arrives() {
        let mut reader = Reader::default();
        let (mut rendered, mut events) = (Vec::new(), Vec::new());
        let mut step = |bytes: &[u8]| {
            reader.feed(bytes, &mut rendered, &mut events);
            String::from_utf8(std::mem::take(&mut rendered)).unwrap()
        };
        assert_eq!(
            step(br#"{"type":"system","subtype":"init","model":"claude-opus-5-5","cwd":"/w"}"#),
            ""
        );
        assert_eq!(step(b"\n"), "Claude Code started (claude-opus-5-5)\r\n");
        let assistant = br#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"thinking","thinking":"secret plan"},{"type":"text","text":"I'll run the tests.\nThen fix them."},{"type":"tool_use","id":"a","name":"Bash","input":{"command":"cargo test\n  --locked","description":"Run tests"}}]}}"#;
        let (head, tail) = assistant.split_at(60);
        assert_eq!(step(head), "");
        assert_eq!(
            step(&[tail, b"\r\n".as_slice()].concat()),
            "I'll run the tests.\r\nThen fix them.\r\n> Bash: cargo test --locked\r\n"
        );
        // A successful tool's output is not shown; a failure gets one line.
        assert_eq!(
            step(
                br#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"ok\nall passed"}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","is_error":true,"content":[{"type":"text","text":"File not\nfound"}]}]}}
"#
            ),
            "  tool failed: File not found\r\n"
        );
        // Another tool's key input, a subagent's call indented and its text
        // left out, and a call with no input.
        assert_eq!(
            step(
                br#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"limit":5,"file_path":"src/lib.rs"}},{"type":"tool_use","name":"TodoWrite","input":{"todos":[]}},{"type":"tool_use","name":"ExitPlanMode","input":{}}]}}
{"type":"assistant","parent_tool_use_id":"t","message":{"content":[{"type":"text","text":"subagent musing"},{"type":"tool_use","name":"Grep","input":{"pattern":"fn main"}}]}}
{"type":"rate_limit_event"}
"#
            ),
            "> Read: src/lib.rs\r\n> TodoWrite: {\"todos\":[]}\r\n> ExitPlanMode\r\n  > Grep: fn main\r\n"
        );
        assert_eq!(events, Vec::new());
    }

    #[test]
    fn a_result_repeating_the_last_text_is_not_rendered_twice() {
        let text_then_result = |text: &str, result: &str| {
            read(&[
                json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}})
                    .to_string()
                    .as_bytes(),
                b"\n",
                json!({"type":"result","subtype":"success","is_error":false,"result":result})
                    .to_string()
                    .as_bytes(),
                b"\n",
            ])
        };
        let (text, events) = text_then_result("All done.\nTests pass.", "All done.\nTests pass.\n");
        assert_eq!(text, "All done.\r\nTests pass.\r\n");
        assert_eq!(events[0].1["outcome"], "completed");
        // A different result is still shown.
        let (text, _) = text_then_result("Working on it.", "Done.");
        assert_eq!(text, "Working on it.\r\nDone.\r\n");
        // A tool call after the text means the result is not a repeat.
        let (text, _) = read(&[br#"{"type":"assistant","message":{"content":[{"type":"text","text":"Done."},{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}
{"type":"result","subtype":"success","is_error":false,"result":"Done."}
"#]);
        assert_eq!(text, "Done.\r\n> Bash: ls\r\nDone.\r\n");
        // Text cut short is shown in full by the result.
        let long = "y".repeat(TEXT_CHARS + 1);
        let (text, _) = text_then_result(long.as_str(), long.as_str());
        assert_eq!(text, format!("{}…\r\n{long}\r\n", "y".repeat(TEXT_CHARS)));
        // A denial still renders after a repeated result.
        let (text, events) = read(&[br#"{"type":"assistant","message":{"content":[{"type":"text","text":"Blocked."}]}}
{"type":"result","subtype":"success","is_error":false,"result":"Blocked.","permission_denials":[{"tool_name":"Bash","tool_input":{}}]}
"#]);
        assert_eq!(
            text,
            "Blocked.\r\nClaude Code denied Bash: a prompted turn has no permission prompt\r\n"
        );
        assert_eq!(events[0].0, "agent.tool_denied");
    }

    #[test]
    fn a_tool_line_is_one_bounded_line() {
        let command = format!("echo {}\nexit 1", "z".repeat(2 * EXCERPT_CHARS));
        let call = json!({"type":"tool_use","name":"Bash","input":{"command":command}});
        let event = json!({"type":"assistant","message":{"content":[call]}}).to_string();
        let (text, _) = read(&[event.as_bytes(), b"\n"]);
        assert_eq!(text.matches("\r\n").count(), 1, "{text}");
        assert!(text.ends_with("…\r\n"), "{text}");
        assert_eq!(text.chars().count(), "> Bash: ".len() + EXCERPT_CHARS + 3);
    }

    #[test]
    fn progress_carries_no_control_characters() {
        let (text, _) = read(&[
            br#"{"type":"assistant","message":{"content":[{"type":"text","text":"Red \u001b[31mtext\u0007\nnext"},{"type":"tool_use","name":"Bash","input":{"command":"printf '\u001b]0;title\u0007'"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","is_error":true,"content":"\u001b[2Jcleared"},{"type":"tool_result","is_error":true,"content":[]}]}}
"#,
        ]);
        assert_eq!(
            text,
            "Red [31mtext\r\nnext\r\n> Bash: printf ']0;title'\r\n  tool failed: [2Jcleared\r\n  tool failed\r\n"
        );
    }

    #[test]
    fn a_line_between_the_text_and_the_result_keeps_the_result() {
        let (text, _) = read(&[
            br#"{"type":"assistant","message":{"content":[{"type":"text","text":"Done."}]}}"#,
            b"\r\n",
            b"Warning: slow network\r\n",
            br#"{"type":"result","subtype":"success","is_error":false,"result":"Done."}"#,
            b"\r\n",
        ]);
        assert_eq!(text, "Done.\r\nWarning: slow network\r\nDone.\r\n");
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
