//! Records an exploratory session as a goal file.
//!
//! Every action is kept with the condition it relied on: an explicit `wait`
//! the agent ran, or, when the agent acted on what it observed, a wait
//! synthesized from that observation (see `screen_anchor`). The saved goal
//! therefore replays without fixed sleeps.

use super::{Kind, Launch, Session, WaitFor};
use crate::error::{Error, Result};
use crate::goal::syntax::{VIOLATION_OPERATIONS, quote_word};
use crate::isolation::Violation;
use serde_json::{Value, json};
use std::sync::Mutex;

/// Steps a recording keeps.
const MAX_STEPS: usize = 2000;

#[derive(Default)]
struct State {
    steps: Vec<String>,
    /// The wait step, from what the agent last saw, that anchors the next
    /// action.
    anchor: Option<String>,
    /// Whether a wait already precedes the next action.
    waited: bool,
    /// Text typed into a command's stdin, saved as an inline file.
    stdin: String,
    overflow: bool,
}

/// The recording of one session.
pub(crate) struct Recorder {
    kind: Kind,
    launch: Launch,
    state: Mutex<State>,
}

impl Recorder {
    pub(crate) fn new(kind: Kind, launch: &Launch) -> Self {
        Self {
            kind,
            launch: launch.clone(),
            // Stdin given at connect replays as the goal's stdin file.
            state: Mutex::new(State {
                stdin: launch
                    .stdin
                    .as_deref()
                    .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                    .unwrap_or_default(),
                ..State::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn push(state: &mut State, step: String) {
        if state.steps.len() < MAX_STEPS {
            state.steps.push(step);
        } else {
            state.overflow = true;
        }
    }

    /// Records an action that succeeded, preceded by the wait it relied on:
    /// an explicit wait, or what the agent last observed.
    pub(crate) fn act(&self, action: &Value) {
        let mut state = self.lock();
        if !state.waited
            && let Some(anchor) = state.anchor.take()
            && self.kind != Kind::Mcp
        {
            Self::push(&mut state, anchor);
        }
        state.waited = false;
        state.anchor = None;
        let text = || action["text"].as_str().unwrap_or_default().to_owned();
        let step = match (self.kind, action["action"].as_str().unwrap_or_default()) {
            (Kind::Command, "type" | "paste") => {
                state.stdin.push_str(&text());
                None
            }
            (Kind::Command, "close_stdin") => None,
            (_, "type") => Some(format!("type {}", quote_word(&text()))),
            (_, "paste") => Some(format!("paste {}", quote_word(&text()))),
            (_, "press") => Some(format!(
                "press {}",
                super::strings(&action["keys"])
                    .iter()
                    .map(|k| quote_word(k))
                    .collect::<Vec<_>>()
                    .join(" ")
            )),
            (_, "resize") => Some(format!("resize {}x{}", action["cols"], action["rows"])),
            (_, "signal") => Some(format!(
                "signal {}",
                action["signal"].as_str().unwrap_or("TERM")
            )),
            (_, "click") => Some(match action["nth"].as_u64() {
                Some(n) if n > 1 => format!("click {} nth {n}", quote_word(&text())),
                _ => format!("click {}", quote_word(&text())),
            }),
            (_, "mcp_list") => Some(format!(
                "list {}",
                action["what"].as_str().unwrap_or("tools")
            )),
            (_, "mcp_call") => Some(format!(
                "call {} {}",
                quote_word(action["tool"].as_str().unwrap_or_default()),
                quote_word(
                    &action
                        .get("arguments")
                        .cloned()
                        .unwrap_or(json!({}))
                        .to_string()
                )
            )),
            (_, "mcp_request") => Some(format!(
                "request {} {}",
                quote_word(action["method"].as_str().unwrap_or_default()),
                quote_word(
                    &action
                        .get("params")
                        .cloned()
                        .unwrap_or(json!({}))
                        .to_string()
                )
            )),
            (_, "mcp_answer") => Some(match action["decision"].as_str().unwrap_or("accept") {
                "accept" => format!(
                    "answer accept {}",
                    quote_word(
                        &action
                            .get("content")
                            .cloned()
                            .unwrap_or(json!({}))
                            .to_string()
                    )
                ),
                other => format!("answer {other}"),
            }),
            _ => None,
        };
        if let Some(step) = step {
            Self::push(&mut state, step);
        }
    }

    /// Notes what an observation showed, to anchor the next action.
    pub(crate) fn observed(&self, observation: &Value) {
        let anchor = match observation["screen"]["lines"].as_array() {
            Some(lines) => {
                let lines: Vec<&str> = lines.iter().filter_map(Value::as_str).collect();
                let row = observation["screen"]["cursor"]["row"].as_u64().unwrap_or(0) as usize;
                screen_anchor(&lines, row)
            }
            None => anchor_line(observation["output"]["text"].as_str().unwrap_or_default())
                .map(|line| line_anchor(&line)),
        };
        if anchor.is_some() {
            self.lock().anchor = anchor;
        }
    }

    /// Records a wait the agent ran; only satisfied waits replay.
    pub(crate) fn waited(&self, condition: &WaitFor, settled: bool) {
        let mut state = self.lock();
        if !settled {
            return;
        }
        let step = match condition {
            WaitFor::Text(text) => wait_text(text),
            WaitFor::Regex(regex) => format!("wait regex {}", quote_word(regex.as_str())),
            WaitFor::Idle(idle) => format!("wait idle {}ms", idle.as_millis().max(1)),
            WaitFor::Exit(None) => "wait exit".into(),
            WaitFor::Exit(Some(code)) => format!("wait exit {code}"),
            WaitFor::Message(method) => format!("expect notification {}", quote_word(method)),
        };
        Self::push(&mut state, step);
        state.waited = true;
        state.anchor = None;
    }

    pub(crate) fn len(&self) -> usize {
        self.lock().steps.len()
    }

    /// The goal text for `session`.
    pub(crate) fn render(&self, session: &Session) -> String {
        let state = self.lock();
        let mut lines = vec![format!(
            "# Recorded from {}; review before committing.",
            match self.kind {
                Kind::Command => "a command session",
                Kind::Terminal => "a terminal session",
                Kind::Mcp => "an MCP session",
            }
        )];
        if let Some(fixture) = &session.context.fixture {
            lines.push(format!("use {}", quote_word(&fixture.name)));
        }
        let argv: Vec<String> = self.launch.argv.iter().map(|w| quote_word(w)).collect();
        let exit = session.shared.lock().exit.clone();
        let violations = violation_steps(
            &session.live_violations(),
            exit.as_ref(),
            &session.context.redaction(),
        );
        match self.kind {
            Kind::Command => {
                let stdin = (!state.stdin.is_empty()).then_some("stdin.txt");
                let mut run = String::from("run ");
                if let Some(file) = stdin {
                    run.push_str(&format!("--stdin {file} "));
                }
                run.push_str(&argv.join(" "));
                lines.push(run);
                if let Some(code) = exit.as_ref().and_then(|e| e.code) {
                    lines.push(format!("exit {code}"));
                }
                if let Some(line) = anchor_line(&String::from_utf8_lossy(
                    &session.shared.lock().transcript.stdout,
                )) {
                    lines.push(format!("stdout contains {}", quote_word(&line)));
                }
                lines.extend(violations);
                if stdin.is_some() {
                    lines.push(String::new());
                    lines.push("-- stdin.txt --".into());
                    lines.push(state.stdin.trim_end_matches('\n').to_owned());
                }
                return finish(lines, state.overflow);
            }
            Kind::Terminal => {
                let size = self
                    .launch
                    .size
                    .map(|(c, r)| format!("--size {c}x{r} "))
                    .unwrap_or_default();
                lines.push(format!("terminal {size}{}", argv.join(" ")));
            }
            Kind::Mcp => match &self.launch.url {
                Some(url) => lines.push(format!("mcp --url {}", quote_word(url))),
                None => lines.push(format!("mcp {}", argv.join(" "))),
            },
        }
        let mut steps = state.steps.clone();
        if self.kind == Kind::Terminal
            && let Some(code) = exit.as_ref().filter(|e| !e.killed).and_then(|e| e.code)
        {
            pin_exit(&mut steps, code);
        }
        lines.extend(steps);
        if self.kind != Kind::Mcp || self.launch.url.is_none() {
            lines.extend(violations);
        }
        finish(lines, state.overflow)
    }

    /// Writes the goal to `path` and refuses to overwrite an existing file.
    pub(crate) fn save(&self, session: &Session, path: &str) -> Result<Value> {
        let target = std::path::Path::new(path);
        let target = if target.is_absolute() {
            target.to_owned()
        } else {
            session.context.project.root.join(target)
        };
        if target.extension().and_then(|e| e.to_str()) != Some("goal") {
            return Err(Error::invalid("saveGoal must name a .goal file"));
        }
        let text = self.render(session);
        crate::goal::syntax::parse(&text).map_err(|error| {
            Error::new(
                "RECORDING_INVALID",
                format!("The recording does not parse as a goal: {error}"),
            )
        })?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| Error::new("GOAL_WRITE", error.to_string()))?;
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    Error::new(
                        "GOAL_EXISTS",
                        format!("{} already exists; choose another path", target.display()),
                    )
                } else {
                    Error::new(
                        "GOAL_WRITE",
                        format!("Cannot write {}: {error}", target.display()),
                    )
                }
            })?;
        std::io::Write::write_all(&mut file, text.as_bytes())
            .map_err(|error| Error::new("GOAL_WRITE", error.to_string()))?;
        Ok(json!({"path":target,"steps":self.len()}))
    }
}

fn finish(mut lines: Vec<String>, overflow: bool) -> String {
    if overflow {
        lines.insert(
            1,
            format!("# The recording kept the first {MAX_STEPS} steps."),
        );
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// Ends a terminal recording on its exit code: a recorded exit wait takes
/// the code, otherwise a `wait exit` step is added.
fn pin_exit(steps: &mut Vec<String>, code: i32) {
    let step = format!("wait exit {code}");
    match steps
        .iter()
        .rposition(|s| s == "wait exit" || s.starts_with("wait exit "))
    {
        Some(index) => steps[index] = step,
        None => steps.push(step),
    }
}

/// One `violation` step per distinct finding, with its target redacted as
/// the goal runner matches it, or `violations none` when there are none.
fn violation_steps(
    findings: &[Violation],
    exit: Option<&super::Exit>,
    redaction: &crate::snapshot::Redaction,
) -> Vec<String> {
    let ended = exit.map(|e| e.violations.as_slice()).unwrap_or_default();
    let mut steps = Vec::new();
    for violation in findings.iter().chain(ended) {
        let mut step = format!(
            "violation {} {}",
            violation.operation,
            quote_word(&redaction.apply(&violation.target))
        );
        // A goal names only these operations; keep others visible for review.
        if !VIOLATION_OPERATIONS.contains(&violation.operation.as_str()) {
            step = format!("# {step}: goals cannot acknowledge this operation");
        }
        if !steps.contains(&step) {
            steps.push(step);
        }
    }
    if steps.is_empty() {
        steps.push("violations none".into());
    }
    steps
}

/// The quiet period a terminal anchor waits for when the screen shows
/// nothing stable to wait for.
const ANCHOR_IDLE: &str = "wait idle 200ms";

/// The wait step that anchors an action on a terminal screen.
///
/// The cursor line is the prompt the agent answers, so it anchors as shown.
/// When it is blank or only prompt markers (words with no letter or digit,
/// such as `>`, `$` or `❯`), the last nonblank line anchors without its
/// leading markers: whether a prompt precedes a line depends on how the
/// program's output interleaved with its prompt, which differs on replay.
/// A line that is only markers anchors on a quiet period instead, since
/// waiting for a marker already on screen would check nothing. An empty
/// screen has nothing to anchor on.
fn screen_anchor(lines: &[&str], row: usize) -> Option<String> {
    if let Some(line) = lines.get(row).map(|line| line.trim())
        && !without_prompt(line).is_empty()
    {
        return Some(wait_text(&shorten(line)));
    }
    anchor_line(&lines.join("\n")).map(|line| line_anchor(&line))
}

/// The wait step for `line` without its leading prompt markers, or a quiet
/// period when only markers are left.
fn line_anchor(line: &str) -> String {
    let text = without_prompt(line);
    if text.is_empty() {
        ANCHOR_IDLE.to_owned()
    } else {
        wait_text(text)
    }
}

fn wait_text(text: &str) -> String {
    format!("wait text {}", quote_word(text))
}

/// `line` without its leading words that have no letter or digit.
fn without_prompt(line: &str) -> &str {
    let marker = |word: &str| !word.chars().any(char::is_alphanumeric);
    let mut rest = line.trim();
    while let Some(word) = rest.split_whitespace().next()
        && marker(word)
    {
        rest = rest[word.len()..].trim_start();
    }
    rest
}

/// The last nonblank line of `text`, trimmed and short enough to match.
fn anchor_line(text: &str) -> Option<String> {
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(shorten(line))
}

fn shorten(line: &str) -> String {
    line.chars().take(80).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_actions_with_their_waits() {
        let launch = Launch {
            argv: vec!["acme".into(), "ui".into()],
            size: Some((100, 30)),
            ..Launch::default()
        };
        let recorder = Recorder::new(Kind::Terminal, &launch);
        recorder.observed(&json!({"screen":{"lines":["Projects","> Name: "],"cursor":{"row":1}}}));
        recorder.act(&json!({"action":"type","text":"demo"}));
        // A batched action relies on nothing new.
        recorder.act(&json!({"action":"press","keys":["Tab"]}));
        recorder.waited(&WaitFor::Text("Saved".into()), true);
        recorder.act(&json!({"action":"press","keys":["Enter"]}));
        recorder.waited(&WaitFor::Text("never".into()), false);
        let state = recorder.lock();
        assert_eq!(
            state.steps,
            [
                "wait text '> Name:'",
                "type demo",
                "press Tab",
                "wait text Saved",
                "press Enter"
            ]
        );
    }

    /// Stdin given at connect is saved with the goal, and the goal replays.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn connect_stdin_is_saved_and_replays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let owners = super::super::Owners::default();
        let connected = owners
            .call(
                "program_connect",
                json!({"kind":"command","program":"/bin/sh","args":["-c","read n; echo \"Hi $n\""],"stdin":"Ada\n","root":root}),
            )
            .await
            .unwrap();
        let id = connected["targetId"].as_str().unwrap().to_owned();
        let waited = owners
            .call(
                "program_wait",
                json!({"targetId":id,"exit":0,"timeoutMs":20000}),
            )
            .await
            .unwrap();
        assert_eq!(waited["outcome"], "settled", "{waited}");
        let goal = root.join("tests/goals/stdin.goal");
        owners
            .call(
                "program_disconnect",
                json!({"targetId":id,"saveGoal":goal.to_string_lossy()}),
            )
            .await
            .unwrap();
        let text = std::fs::read_to_string(&goal).unwrap();
        assert!(text.contains("run --stdin stdin.txt /bin/sh"), "{text}");
        assert!(text.contains("\n-- stdin.txt --\nAda\n"), "{text}");
        let report = crate::suite::run(crate::suite::Request {
            root: root.clone(),
            goals: vec![goal.to_string_lossy().into_owned()],
            keep_failed: false,
            ..crate::suite::Request::default()
        })
        .await
        .unwrap();
        assert_eq!(
            report["goals"][0]["outcome"], "passed",
            "{report:#}\n{text}"
        );
    }

    /// A prompt-and-echo program that prints its terminal size on SIGWINCH.
    /// The prompt follows a short pause, so whether `size` lands after a
    /// prompt depends on timing: while recording, the agent resizes at the
    /// prompt; on replay the batched steps resize during the pause.
    #[cfg(unix)]
    const PROMPT: &str = r#"# Keep PTY input echo from interleaving with the program's echoed lines.
stty -echo || exit 1
trap 'w=1; s=$(stty size); printf "size %sx%s\n" "${s#* }" "${s% *}"' WINCH
while :; do
  sleep 0.3
  printf '> '
  # dash's `read` fails after a trapped signal as at end of input.
  w=
  IFS= read -r line || { [ -n "$w" ] && continue; exit 0; }
  printf '\r\033[K%s\n' "$line"
done"#;

    /// Observes until `screen` holds, as an agent polls; observations are
    /// not steps, only the anchor they leave.
    #[cfg(unix)]
    async fn observe_until(
        owners: &super::super::Owners,
        id: &str,
        screen: impl Fn(&[&str]) -> bool,
    ) -> Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let observed = owners
                .call("program_observe", json!({"targetId":id}))
                .await
                .unwrap();
            let lines: Vec<&str> = observed["screen"]["lines"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if screen(&lines) {
                return observed;
            }
            assert!(std::time::Instant::now() < deadline, "{observed:#}");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// A terminal session recorded where output interleaved with the
    /// prompt replays, although replay interleaves it differently.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_recorded_terminal_session_replays_when_the_prompt_interleaves_differently() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let owners = super::super::Owners::default();
        let act = |id: &str, actions: Value| {
            owners.call("program_act", json!({"targetId":id,"actions":actions}))
        };
        let connected = owners
            .call(
                "program_connect",
                json!({"kind":"terminal","program":"/bin/sh","args":["-c",PROMPT],"root":root,"size":{"cols":60,"rows":20}}),
            )
            .await
            .unwrap();
        let id = connected["targetId"].as_str().unwrap().to_owned();
        let prompt = |lines: &[&str]| lines.iter().any(|l| l.trim_end() == ">");
        owners
            .call(
                "program_wait",
                json!({"targetId":id,"text":">","timeoutMs":20000}),
            )
            .await
            .unwrap();
        act(&id, json!([{"action":"type","text":"alpha"},{"action":"press","keys":["Enter"]},{"action":"paste","text":"beta"},{"action":"press","keys":["Enter"]}]))
            .await
            .unwrap();
        // The agent resizes once the prompt after `beta` is shown.
        observe_until(&owners, &id, |lines| {
            lines.iter().any(|l| l.trim() == "beta") && prompt(lines)
        })
        .await;
        act(&id, json!([{"action":"resize","cols":80,"rows":24}]))
            .await
            .unwrap();
        let observed = observe_until(&owners, &id, |lines| {
            lines.iter().any(|l| l.contains("size 80x24"))
        })
        .await;
        // While recording, `size` followed the prompt on one line.
        assert!(
            observed["screen"]["lines"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l.as_str().unwrap().trim() == "> size 80x24"),
            "{observed:#}"
        );
        act(
            &id,
            json!([{"action":"type","text":"gamma"},{"action":"press","keys":["Enter"]}]),
        )
        .await
        .unwrap();
        let waited = owners
            .call(
                "program_wait",
                json!({"targetId":id,"regex":"(?m)^gamma$","timeoutMs":20000}),
            )
            .await
            .unwrap();
        assert_eq!(waited["outcome"], "settled", "{waited}");
        act(&id, json!([{"action":"signal","signal":"INT"}]))
            .await
            .unwrap();
        let waited = owners
            .call(
                "program_wait",
                json!({"targetId":id,"exit":true,"timeoutMs":20000}),
            )
            .await
            .unwrap();
        assert_eq!(waited["outcome"], "settled", "{waited}");
        let goal = root.join("tests/goals/terminal-ui.goal");
        owners
            .call(
                "program_disconnect",
                json!({"targetId":id,"saveGoal":goal.to_string_lossy()}),
            )
            .await
            .unwrap();
        let text = std::fs::read_to_string(&goal).unwrap();
        assert!(
            text.contains("wait text 'size 80x24'\ntype gamma"),
            "{text}"
        );
        let report = crate::suite::run(crate::suite::Request {
            root: root.clone(),
            goals: vec![goal.to_string_lossy().into_owned()],
            keep_failed: false,
            ..crate::suite::Request::default()
        })
        .await
        .unwrap();
        assert_eq!(
            report["goals"][0]["outcome"], "passed",
            "{report:#}\n{text}"
        );
    }

    #[test]
    fn violations_are_recorded_redacted_once_each() {
        let mut redaction = crate::snapshot::Redaction::default();
        redaction.path("[ROOT]", std::path::Path::new("/tmp/acme-run"));
        let violation = |operation: &str, target: &str| Violation {
            operation: operation.into(),
            target: target.into(),
            detail: String::new(),
            process: None,
        };
        assert_eq!(violation_steps(&[], None, &redaction), ["violations none"]);
        let live = [
            violation("write", "/tmp/acme-run/home/.acme rc"),
            violation("network", "example.com:443"),
        ];
        let exit = super::super::Exit {
            violations: vec![
                violation("write", "/tmp/acme-run/home/.acme rc"),
                violation("mach-lookup", "com.example.acme"),
            ],
            ..super::super::Exit::default()
        };
        let steps = violation_steps(&live, Some(&exit), &redaction);
        assert_eq!(
            steps,
            [
                "violation write '[ROOT]/home/.acme rc'",
                "violation network example.com:443",
                "# violation mach-lookup com.example.acme: goals cannot acknowledge this operation",
            ]
        );
        let goal = format!("run /bin/true\n{}\n", steps.join("\n"));
        crate::goal::syntax::parse(&goal).unwrap();
    }

    #[test]
    fn a_recorded_exit_wait_takes_the_exit_code() {
        let mut steps = vec!["press C-c".to_owned(), "wait exit".to_owned()];
        pin_exit(&mut steps, 130);
        assert_eq!(steps, ["press C-c", "wait exit 130"]);
        let mut steps = vec!["wait exit 130".to_owned()];
        pin_exit(&mut steps, 130);
        assert_eq!(steps, ["wait exit 130"]);
        let mut steps = vec!["press q".to_owned()];
        pin_exit(&mut steps, 0);
        assert_eq!(steps, ["press q", "wait exit 0"]);
    }

    /// With the cursor on a blank line, the anchor never keeps a prompt
    /// that only preceded the line by how output interleaved.
    #[test]
    fn blank_cursor_lines_anchor_without_the_prompt() {
        let anchor = |lines: &[&str], row| screen_anchor(lines, row);
        let screen = ["> alpha", "alpha", "> beta", "beta", "> size 80x24", ""];
        assert_eq!(
            anchor(&screen, 5).as_deref(),
            Some("wait text 'size 80x24'")
        );
        assert_eq!(
            anchor(&["$ > ls -l", ""], 1).as_deref(),
            Some("wait text 'ls -l'")
        );
        // Only a prompt is left: wait for the program to go quiet.
        assert_eq!(
            anchor(&["hello", "> ", ""], 2).as_deref(),
            Some(ANCHOR_IDLE)
        );
        assert_eq!(anchor(&["", ""], 1), None);
        // A cursor line that is only a prompt marker is already on screen,
        // so waiting for it checks nothing (as after a resize redraw).
        for prompt in [">", "> ", " $ ", "#", "%", "❯", "❯ ❯", ">>"] {
            assert_eq!(
                anchor(&["size 100x30", prompt], 1).as_deref(),
                Some(ANCHOR_IDLE),
                "{prompt:?}"
            );
            // Output below a marker-only cursor line still anchors.
            assert_eq!(
                anchor(&[prompt, "ready"], 0).as_deref(),
                Some("wait text ready"),
                "{prompt:?}"
            );
            let recorder = Recorder::new(Kind::Terminal, &Launch::default());
            recorder.observed(&json!({"output":{"text":format!("hello\n{prompt}\n")}}));
            recorder.act(&json!({"action":"type","text":"x"}));
            assert_eq!(recorder.lock().steps, [ANCHOR_IDLE, "type x"], "{prompt:?}");
        }
        // The cursor line is the prompt being answered and is kept whole.
        assert_eq!(
            anchor(&["> size 80x24", "> Name: "], 1).as_deref(),
            Some("wait text '> Name:'")
        );
        let recorder = Recorder::new(Kind::Terminal, &Launch::default());
        recorder.observed(&json!({"screen":{"lines":screen,"cursor":{"row":5}}}));
        recorder.act(&json!({"action":"type","text":"gamma"}));
        assert_eq!(
            recorder.lock().steps,
            ["wait text 'size 80x24'", "type gamma"]
        );
        let goal = format!("terminal /bin/cat\n{}\n", recorder.lock().steps.join("\n"));
        crate::goal::syntax::parse(&goal).unwrap();
        let idle = format!("terminal /bin/cat\n{ANCHOR_IDLE}\n");
        crate::goal::syntax::parse(&idle).unwrap();
    }

    #[test]
    fn anchors_use_the_last_line() {
        assert_eq!(anchor_line("one\ntwo  \n\n").as_deref(), Some("two"));
        assert_eq!(anchor_line(" \n"), None);
    }
}
