//! Record replayable program sessions as version 1 workflows.
use super::{Kind, Launch, Session, WaitFor};
use crate::error::{Error, Result};
use canonic_workflow_kit::Workflow;
use serde_json::{Value, json};
use std::sync::Mutex;

/// Steps a recording keeps.
const MAX_STEPS: usize = 2000;

#[derive(Default)]
enum Anchor {
    #[default]
    None,
    Screen(String),
    Waited,
}

#[derive(Default)]
struct State {
    steps: Vec<Value>,
    anchor: Anchor,
    services: Vec<String>,
    stdin: String,
    unsupported: Option<&'static str>,
}

impl State {
    fn push(&mut self, step: Value) {
        if self.steps.len() < MAX_STEPS {
            self.steps.push(step);
        } else {
            self.unsupported = Some("too many steps");
        }
    }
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

    pub(super) fn fixtures(&self, services: Vec<String>, has_params: bool) {
        let mut state = self.lock();
        state.services = services;
        if has_params {
            state.unsupported = Some("custom fixture parameters");
        }
    }

    pub(super) fn failed_exchange(&self) {
        self.lock().unsupported = Some("failed MCP request");
    }

    pub(crate) fn act(&self, action: &Value) {
        let mut state = self.lock();
        if let Anchor::Screen(text) = std::mem::take(&mut state.anchor) {
            state.push(json!({"terminal":"expect","with":{"text":text}}));
        }
        let op = action["action"].as_str().unwrap_or_default();
        let mut step = match (self.kind, op) {
            (Kind::Command, "type" | "paste") => {
                state
                    .stdin
                    .push_str(action["text"].as_str().unwrap_or_default());
                return;
            }
            (Kind::Command, "close_stdin") => return,
            (Kind::Terminal, "type" | "paste" | "press" | "resize" | "click") => {
                let mut args = action.clone();
                if let Some(args) = args.as_object_mut() {
                    args.remove("action");
                    args.remove("timeoutMs");
                }
                json!({"terminal":op,"with":args})
            }
            (Kind::Mcp, "mcp_list") => {
                let method = match action["what"].as_str() {
                    Some("templates" | "resources/templates") => "resources/templates/list",
                    Some("resources") => "resources/list",
                    Some("prompts") => "prompts/list",
                    _ => "tools/list",
                };
                json!({"mcp_request":method})
            }
            (Kind::Mcp, "mcp_call") => {
                let tool = action["tool"].as_str().unwrap_or_default();
                json!({"mcp":format!("local.{tool}"),"with":action.get("arguments").cloned().unwrap_or(json!({}))})
            }
            (Kind::Mcp, "mcp_request") => {
                json!({"mcp_request":action["method"],"with":action.get("params").cloned().unwrap_or(json!({}))})
            }
            _ => {
                state.unsupported = Some("unsupported program action");
                return;
            }
        };
        if let Some(timeout) = action["timeoutMs"].as_u64() {
            step["timeout_ms"] = json!(timeout);
        }
        state.push(step);
    }

    pub(crate) fn observed(&self, observation: &Value) {
        if self.kind == Kind::Terminal
            && let Some(lines) = observation["screen"]["lines"].as_array()
        {
            let lines: Vec<&str> = lines.iter().filter_map(Value::as_str).collect();
            let row = observation["screen"]["cursor"]["row"].as_u64().unwrap_or(0) as usize;
            let mut state = self.lock();
            if !matches!(state.anchor, Anchor::Waited) {
                state.anchor = screen_anchor(&lines, row).map_or(Anchor::None, Anchor::Screen);
            }
        }
    }

    pub(crate) fn waited(&self, condition: &WaitFor, settled: bool, timeout: std::time::Duration) {
        if !settled {
            return;
        }
        let mut state = self.lock();
        match (self.kind, condition) {
            (Kind::Terminal, WaitFor::Text(text)) => {
                state.push(json!({"terminal":"expect","with":{"text":text},"timeout_ms":timeout.as_millis().max(1)}))
            }
            // Save pins a natural exit to the observed code.
            (Kind::Terminal | Kind::Command, WaitFor::Exit(_)) => {}
            _ => state.unsupported = Some("unsupported wait condition"),
        }
        state.anchor = Anchor::Waited;
    }

    pub(crate) fn len(&self) -> usize {
        self.lock().steps.len()
    }

    fn render(&self, session: &Session) -> Result<String> {
        let state = self.lock();
        let invalid = |reason: &str| {
            Error::new(
                "RECORDING_INVALID",
                format!("Cannot save workflow: {reason}"),
            )
        };
        if let Some(reason) = state.unsupported {
            return Err(invalid(reason));
        }
        if self.launch.url.is_some()
            || self.launch.protocol.is_some()
            || !self.launch.headers.is_empty()
        {
            return Err(invalid("custom MCP connection settings"));
        }
        if session.context.cwd() != session.context.work()
            || !session
                .context
                .env
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        {
            return Err(invalid("custom working directory or environment"));
        }
        let exit = session.shared.lock().exit.clone();
        if !session.live_violations().is_empty()
            || exit.as_ref().is_some_and(|e| !e.violations.is_empty())
        {
            return Err(invalid("session has isolation violations"));
        }
        let code = exit.as_ref().and_then(|e| e.code);
        if exit.is_some() && code.is_none() {
            return Err(invalid("no exit code"));
        }
        let mut steps = Vec::new();
        match self.kind {
            Kind::Command => {
                let mut command = json!({"id":"command","run":self.launch.argv,"timeout_ms":crate::goal::run::GOAL_TIMEOUT.as_millis()});
                if self.launch.stdin.is_some() || !state.stdin.is_empty() {
                    command["stdin"] = json!(state.stdin);
                }
                if let Some(code) = code {
                    command["expect_exit"] = json!(code);
                }
                steps.push(command);
            }
            Kind::Terminal => {
                let mut args = json!({"argv":self.launch.argv});
                if let Some((cols, rows)) = self.launch.size {
                    args["cols"] = json!(cols);
                    args["rows"] = json!(rows);
                }
                steps.push(json!({"id":"open","terminal":"open","with":args}));
            }
            Kind::Mcp => steps.push(json!({"id":"server","mcp_start":self.launch.argv})),
        }
        for (i, mut step) in state.steps.iter().cloned().enumerate() {
            step["id"] = json!(format!("step_{}", i + 1));
            steps.push(step);
        }
        if self.kind == Kind::Terminal
            && let Some(code) = code
        {
            steps.push(json!({"id":"exit","terminal":"wait_exit","with":{"code":code},"timeout_ms":crate::goal::run::GOAL_TIMEOUT.as_millis()}));
        }
        let mut document = json!({"version":1,"name":"Recorded session","steps":steps});
        let mut fixtures: Vec<&str> = session
            .context
            .fixture
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        fixtures.extend(state.services.iter().map(String::as_str));
        if !fixtures.is_empty() {
            document["use"] = json!(fixtures);
        }
        // Session data must never become an expression on replay.
        if document.to_string().contains("${{") {
            return Err(invalid("recorded text contains a workflow expression"));
        }
        let text = serde_saphyr::to_string(&document).map_err(|err| invalid(&err.to_string()))?;
        let plan = Workflow::parse(&text).map_err(|err| invalid(&err.to_string()))?;
        plan.start(Default::default(), plan.required())
            .map_err(|err| invalid(&err.to_string()))?;
        Ok(text)
    }

    /// Writes the goal to `path` and refuses to overwrite an existing file.
    pub(crate) fn save(&self, session: &Session, path: &str) -> Result<Value> {
        let target = std::path::Path::new(path);
        let target = if target.is_absolute() {
            target.to_owned()
        } else {
            session.context.project.root.join(target)
        };
        crate::goal::require_yaml(&target)?;
        let text = self.render(session)?;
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

/// Prefer the cursor line, stripping prompt markers on earlier lines
/// whose placement can change as the terminal redraws.
fn screen_anchor(lines: &[&str], row: usize) -> Option<String> {
    if let Some(line) = lines.get(row).map(|line| line.trim())
        && !without_prompt(line).is_empty()
    {
        return Some(shorten(line));
    }
    lines
        .iter()
        .rev()
        .map(|line| without_prompt(line))
        .find(|line| !line.is_empty())
        .map(shorten)
        .or_else(|| {
            lines
                .iter()
                .rev()
                .map(|line| line.trim())
                .find(|line| !line.is_empty())
                .map(shorten)
        })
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
        recorder.waited(
            &WaitFor::Text("Saved".into()),
            true,
            std::time::Duration::from_secs(12),
        );
        recorder.observed(&json!({"screen":{"lines":["Confirm?"],"cursor":{"row":0}}}));
        recorder.act(&json!({"action":"press","keys":["Enter"]}));
        recorder.waited(
            &WaitFor::Text("never".into()),
            false,
            std::time::Duration::from_secs(12),
        );
        assert_eq!(screen_anchor(&["> ", ""], 1).as_deref(), Some(">"));
        let state = recorder.lock();
        assert_eq!(state.steps[0]["with"]["text"], "> Name:");
        assert_eq!(state.steps[1]["terminal"], "type");
        assert_eq!(state.steps[2]["with"]["keys"], json!(["Tab"]));
        assert_eq!(state.steps[3]["timeout_ms"], 12000);
        assert_eq!(state.steps[3]["with"]["text"], "Saved");
        assert_eq!(state.steps.len(), 5);
    }

    #[test]
    fn recorded_lists_use_protocol_methods() {
        let recorder = Recorder::new(Kind::Mcp, &Launch::default());
        for (what, expected) in [
            ("tools", "tools/list"),
            ("prompts", "prompts/list"),
            ("resources", "resources/list"),
            ("templates", "resources/templates/list"),
        ] {
            recorder.act(&json!({"action":"mcp_list","what":what,"timeoutMs":80000}));
            let state = recorder.lock();
            let step = state.steps.last().unwrap();
            assert_eq!(step["mcp_request"], expected);
            assert_eq!(step["timeout_ms"], 80000);
        }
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
        let goal = root.join("goals/stdin.yml");
        owners
            .call(
                "program_disconnect",
                json!({"targetId":id,"saveGoal":goal.to_string_lossy()}),
            )
            .await
            .unwrap();
        let text = std::fs::read_to_string(&goal).unwrap();
        let workflow: Value = serde_saphyr::from_str(&text).unwrap();
        assert_eq!(workflow["steps"][0]["stdin"], "Ada\n");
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
                json!({"targetId":id,"text":"gamma","timeoutMs":20000}),
            )
            .await
            .unwrap();
        assert_eq!(waited["outcome"], "settled", "{waited}");
        let goal = root.join("goals/terminal-ui.yml");
        owners
            .call(
                "program_disconnect",
                json!({"targetId":id,"saveGoal":goal.to_string_lossy()}),
            )
            .await
            .unwrap();
        let text = std::fs::read_to_string(&goal).unwrap();
        assert!(text.contains("size 80x24"), "{text}");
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
    fn unsupported_actions_do_not_become_partial_recordings() {
        let recorder = Recorder::new(Kind::Terminal, &Launch::default());
        recorder.act(&json!({"action":"signal","signal":"INT"}));
        assert!(recorder.lock().unsupported.is_some());
    }
}
