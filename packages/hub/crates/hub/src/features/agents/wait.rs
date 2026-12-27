//! Following a workspace agent's milestones: `hub agent watch`, `hub agent
//! wait` and MCP `agent_wait`.
//!
//! Following only observes. It never answers a prompt, writes to a terminal
//! or changes the task.

use crate::workspaces::{Error, Result};
#[cfg(any(test, target_os = "macos"))]
use serde_json::{Map, Value, json};
#[cfg(any(test, target_os = "macos"))]
use std::path::Path;
use std::time::Duration;
#[cfg(any(test, target_os = "macos"))]
use std::{collections::BTreeMap, time::Instant};

/// Every milestone type, in the order the documentation lists them.
pub(crate) const TYPES: &[&str] = &[
    "agent.turn_settled",
    "agent.needs_input",
    "agent.input_resolved",
    "agent.interrupted",
    "agent.report",
    "agent.message",
    "agent.stalled",
    "agent.unknown",
    "task.step_changed",
    "task.check_changed",
    "task.note_added",
    "agent.exited",
];
/// The states a wait can end at, each standing for milestones.
pub(crate) const STATES: &[&str] = &["attention", "idle", "done", "exited"];
pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 300_000;
pub(crate) const MAX_TIMEOUT_MS: u64 = 3_600_000;
pub(crate) const WATCH_DEFAULT_TIMEOUT_MS: u64 = 3_600_000;
pub(crate) const WATCH_MAX_TIMEOUT_MS: u64 = 86_400_000;
/// How often a follower asks the terminal owner for new milestones.
#[cfg(target_os = "macos")]
pub(crate) const POLL: Duration = Duration::from_millis(250);
/// Exit statuses: ended normally, a failure, ended on needs-input, and a
/// timeout as `timeout(1)` and Hub's command deadline report it.
pub(crate) const FAILURE_EXIT: u8 = 1;
#[cfg(any(test, target_os = "macos"))]
pub(crate) const NEEDS_INPUT_EXIT: u8 = 2;
#[cfg(target_os = "macos")]
pub(crate) const TIMEOUT_EXIT: u8 = 124;
const SINCE_BYTES: usize = 256;

/// Where following starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Since {
    /// After the latest milestone, replaying a still-pending
    /// `agent.needs_input` first.
    Now,
    /// After the milestone at this cursor.
    Cursor(String),
    /// After the milestone with this ID.
    Id(String),
}

#[cfg(any(test, target_os = "macos"))]
impl Since {
    /// The `--since` value that asks for this start, or `None` for now.
    pub(crate) fn text(&self) -> Option<&str> {
        match self {
            Self::Now => None,
            Self::Cursor(text) | Self::Id(text) => Some(text),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// One result at the first selected milestone.
    Wait,
    /// Every selected milestone until the agent finishes.
    Watch,
}

impl Mode {
    /// The default and longest timeout, in milliseconds.
    fn timeouts(self) -> (u64, u64) {
        match self {
            Self::Wait => (DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS),
            Self::Watch => (WATCH_DEFAULT_TIMEOUT_MS, WATCH_MAX_TIMEOUT_MS),
        }
    }
}

/// One validated wait or watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) execution: String,
    pub(crate) mode: Mode,
    events: Vec<&'static str>,
    states: Vec<&'static str>,
    pub(crate) since: Since,
    pub(crate) timeout: Duration,
}

impl Request {
    /// Validates a request. A wait with neither states nor events waits for
    /// every state; a watch without events shows every milestone except
    /// messages.
    pub(crate) fn new(
        mode: Mode,
        execution: &str,
        states: &[String],
        events: &[String],
        since: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> Result<Self> {
        if !crate::workspaces::model::valid_id(execution) {
            return Err(invalid(
                "expected the 32-digit lowercase hexadecimal execution ID agent_start returned",
            ));
        }
        let states = select(
            states,
            STATES,
            "wait state",
            "attention, idle, done or exited",
        )?;
        let events = select(events, TYPES, "milestone type", &TYPES.join(", "))?;
        if mode == Mode::Watch && !states.is_empty() {
            return Err(invalid(
                "a watch selects milestones with events, not states",
            ));
        }
        let since = match since {
            None => Since::Now,
            Some(text) if text.len() > SINCE_BYTES => {
                return Err(invalid("since is a cursor or milestone ID from this feed"));
            }
            Some(text) if text.contains(':') => Since::Id(text.to_owned()),
            Some(text) if text.contains('.') => Since::Cursor(text.to_owned()),
            Some(_) => return Err(invalid("since is a cursor or milestone ID from this feed")),
        };
        let (default, maximum) = mode.timeouts();
        let timeout_ms = timeout_ms.unwrap_or(default);
        if !(1..=maximum).contains(&timeout_ms) {
            return Err(invalid(format!(
                "timeout must be from 1 to {maximum} milliseconds"
            )));
        }
        let states = if mode == Mode::Wait && states.is_empty() && events.is_empty() {
            STATES.to_vec()
        } else {
            states
        };
        Ok(Self {
            execution: execution.to_owned(),
            mode,
            events,
            states,
            since,
            timeout: Duration::from_millis(timeout_ms),
        })
    }

    /// The arguments that run this same follow again in `project` after
    /// `cursor`, or from its own start when the owner never gave one.
    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn resume(&self, project: &Path, json: bool, cursor: Option<&str>) -> Vec<String> {
        let mut words: Vec<String> = vec![
            "hub".into(),
            "--project".into(),
            project.to_string_lossy().into_owned(),
            "agent".into(),
            match self.mode {
                Mode::Wait => "wait",
                Mode::Watch => "watch",
            }
            .into(),
            self.execution.clone(),
        ];
        let mut option = |name: &str, value: &str| words.extend([name.into(), value.into()]);
        for state in &self.states {
            option("--state", state);
        }
        if !self.events.is_empty() {
            option("--events", &self.events.join(","));
        }
        let timeout = self.timeout.as_millis();
        if timeout != u128::from(self.mode.timeouts().0) {
            option("--timeout-ms", &timeout.to_string());
        }
        if let Some(since) = cursor.or(self.since.text()) {
            option("--since", since);
        }
        if json {
            words.push("--json".into());
        }
        words
    }

    /// Whether to ask the terminal's owner for the agent's messages, which it
    /// otherwise leaves out.
    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn messages(&self) -> bool {
        self.events.contains(&super::milestones::MESSAGE)
    }

    /// Whether `milestone`, one the owner sent, is shown by a watch or ends a
    /// wait.
    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn selects(&self, milestone: &Value) -> bool {
        let typed = milestone["type"].as_str().unwrap_or_default();
        if self.mode == Mode::Watch && self.events.is_empty() {
            return true;
        }
        self.events.contains(&typed) || state(milestone).is_some_and(|s| self.states.contains(&s))
    }

    /// Whether following ends at `milestone`: a wait at a selected milestone,
    /// a watch when the agent reports done; both when the terminal exits.
    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn ends(&self, milestone: &Value) -> bool {
        match state(milestone) {
            Some("exited") => true,
            Some("done") if self.mode == Mode::Watch => true,
            _ => self.mode == Mode::Wait && self.selects(milestone),
        }
    }
}

fn select(
    values: &[String],
    known: &[&'static str],
    what: &str,
    expected: &str,
) -> Result<Vec<&'static str>> {
    let mut selected = Vec::new();
    for value in values {
        let found = known
            .iter()
            .copied()
            .find(|known| known == value)
            .ok_or_else(|| invalid(format!("unknown {what} {value}; use {expected}")))?;
        if !selected.contains(&found) {
            selected.push(found);
        }
    }
    Ok(selected)
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new("invalid_arguments", message)
}

/// The wait state a milestone stands for: `attention` for needs-input, a
/// stalled terminal and question or blocker reports, `idle` for a settled
/// turn, `done` for a done report and `exited` for the end of the terminal.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn state(milestone: &Value) -> Option<&'static str> {
    match (milestone["type"].as_str()?, milestone["kind"].as_str()) {
        ("agent.needs_input", _) if milestone["resolved"] == true => None,
        ("agent.needs_input" | "agent.stalled", _)
        | ("agent.report", Some("question" | "blocked")) => Some("attention"),
        ("agent.turn_settled", _) => Some("idle"),
        ("agent.report", Some("done")) => Some("done"),
        ("agent.exited", _) => Some("exited"),
        _ => None,
    }
}

/// The exit status for ending at `milestone`: 2 when the agent needs
/// attention, 1 when its turn failed or it exited with a failure, otherwise 0.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn exit_code(milestone: &Value) -> u8 {
    let failed = match milestone["type"].as_str() {
        Some("agent.turn_settled") => milestone["outcome"] == "failed",
        Some("agent.exited") => milestone["exit_status"]
            .as_u64()
            .is_some_and(|code| code != 0),
        _ => false,
    };
    if failed {
        FAILURE_EXIT
    } else if state(milestone) == Some("attention") {
        NEEDS_INPUT_EXIT
    } else {
        0
    }
}

/// The terminal's current state from its owner's snapshot.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn current(snapshot: &Value) -> &'static str {
    if snapshot["closed"] == true {
        return "exited";
    }
    match snapshot["screen"].as_str() {
        Some("attention") => "attention",
        Some("idle") => "idle",
        Some("working") => "working",
        _ => "unknown",
    }
}

/// A wait's result: the milestone that ended it, or on timeout the current
/// state, with the cursor to resume from.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn result(
    milestone: Option<&Value>,
    snapshot: &Value,
    cursor: Option<&str>,
    waited: Duration,
) -> Value {
    let mut result = json!({
        "outcome": if milestone.is_some() { "reached" } else { "timeout" },
        "state": milestone.and_then(state).unwrap_or_else(|| current(snapshot)),
        "execution": snapshot["execution"],
        "workspace_id": snapshot["workspace_id"],
        "agent_kind": snapshot["kind"],
        "milestone": milestone,
        "cursor": cursor,
        "waited_ms": u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
    });
    if milestone.is_none()
        && let Some(reason) = snapshot["reason"].as_str()
    {
        result["reason"] = json!(reason);
    }
    // Whether the caller still has to stop the terminal.
    if snapshot["lifetime"] == "until_done" {
        for field in ["lifetime", "lifetime_state", "lifetime_reason"] {
            if !snapshot[field].is_null() {
                result[field] = snapshot[field].clone();
            }
        }
    }
    if current(snapshot) == "attention"
        && milestone
            .is_none_or(|event| event["type"] == "agent.needs_input" && event["resolved"] != true)
    {
        if milestone.is_none() {
            for field in ["excerpt", "question"] {
                if !snapshot[field].is_null() {
                    result[field] = snapshot[field].clone();
                }
            }
        }
        if snapshot["terminal_cursor"].is_string() {
            result["terminal_cursor"] = snapshot["terminal_cursor"].clone();
        }
    }
    result
}

/// The line that opens a watch. Its cursor continues a watch that is killed
/// before it prints a milestone.
#[cfg(target_os = "macos")]
pub(crate) fn started(cursor: Option<&str>) -> Value {
    json!({"type": "watch.started", "cursor": cursor})
}

/// The line that ends a watch.
#[cfg(target_os = "macos")]
pub(crate) fn ended(reason: &str, exit_code: u8, cursor: Option<&str>) -> Value {
    json!({"type": "watch.ended", "reason": reason, "exit_code": exit_code, "cursor": cursor})
}

/// Bounds what one watch prints. Milestones that end a wait are always
/// shown; others spend from a 20-line burst refilled at 5 lines a second,
/// and once it runs out they are counted and reported in one
/// `watch.dropped` line.
#[cfg(any(test, target_os = "macos"))]
#[derive(Debug)]
pub(crate) struct Budget {
    tokens: f64,
    at: Instant,
    dropped: BTreeMap<String, u64>,
}

#[cfg(any(test, target_os = "macos"))]
const BURST: f64 = 20.0;
#[cfg(any(test, target_os = "macos"))]
const RATE: f64 = 5.0;

#[cfg(any(test, target_os = "macos"))]
impl Budget {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            tokens: BURST,
            at: now,
            dropped: BTreeMap::new(),
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + elapsed * RATE).min(BURST);
        self.at = now;
    }

    /// Whether to print `milestone` now; otherwise it is counted.
    pub(crate) fn admit(&mut self, milestone: &Value, now: Instant) -> bool {
        self.refill(now);
        if state(milestone).is_some() {
            return true;
        }
        if self.dropped.is_empty() && self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return true;
        }
        let kind = milestone["type"].as_str().unwrap_or("unknown").to_owned();
        *self.dropped.entry(kind).or_default() += 1;
        false
    }

    /// The `watch.dropped` line once the budget allows another line, or at
    /// once with `force`, as a watch ends.
    pub(crate) fn dropped(&mut self, now: Instant, force: bool) -> Option<Value> {
        self.refill(now);
        if self.dropped.is_empty() || (!force && self.tokens < 1.0) {
            return None;
        }
        self.tokens = (self.tokens - 1.0).max(0.0);
        let counts: Map<String, Value> = std::mem::take(&mut self.dropped)
            .into_iter()
            .map(|(kind, count)| (kind, json!(count)))
            .collect();
        let total: u64 = counts.values().filter_map(Value::as_u64).sum();
        Some(json!({"type": "watch.dropped", "total": total, "counts": counts}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXECUTION: &str = "0123456789abcdef0123456789abcdef";

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn wait(states: &[&str], events: &[&str]) -> Request {
        Request::new(
            Mode::Wait,
            EXECUTION,
            &strings(states),
            &strings(events),
            None,
            None,
        )
        .unwrap()
    }

    fn milestone(kind: &str, fields: Value) -> Value {
        let mut milestone = fields;
        milestone["type"] = json!(kind);
        milestone
    }

    #[test]
    fn requests_validate_selections_since_and_bounds() {
        let all = wait(&[], &[]);
        assert_eq!(
            (all.states.as_slice(), all.since.clone()),
            (STATES, Since::Now)
        );
        assert_eq!(all.timeout, Duration::from_millis(DEFAULT_TIMEOUT_MS));
        let watch = Request::new(Mode::Watch, EXECUTION, &[], &[], Some("abc.4"), None).unwrap();
        assert_eq!(
            watch.timeout,
            Duration::from_millis(WATCH_DEFAULT_TIMEOUT_MS)
        );
        assert_eq!(watch.since, Since::Cursor("abc.4".into()));
        let by_id = Request::new(
            Mode::Wait,
            EXECUTION,
            &[],
            &[],
            Some("agent.report:m1"),
            None,
        );
        assert_eq!(by_id.unwrap().since, Since::Id("agent.report:m1".into()));
        let long = "x".repeat(SINCE_BYTES + 1);
        for (mode, states, events, since, timeout, id) in [
            (Mode::Wait, vec!["working"], vec![], None, None, EXECUTION),
            (
                Mode::Wait,
                vec![],
                vec!["agent.output"],
                None,
                None,
                EXECUTION,
            ),
            (Mode::Watch, vec!["idle"], vec![], None, None, EXECUTION),
            (Mode::Wait, vec![], vec![], Some("4"), None, EXECUTION),
            (
                Mode::Wait,
                vec![],
                vec![],
                Some(long.as_str()),
                None,
                EXECUTION,
            ),
            (Mode::Wait, vec![], vec![], None, Some(0), EXECUTION),
            (
                Mode::Wait,
                vec![],
                vec![],
                None,
                Some(MAX_TIMEOUT_MS + 1),
                EXECUTION,
            ),
            (
                Mode::Watch,
                vec![],
                vec![],
                None,
                Some(WATCH_MAX_TIMEOUT_MS + 1),
                EXECUTION,
            ),
            (Mode::Wait, vec![], vec![], None, None, "agent"),
        ] {
            let error = Request::new(
                mode,
                id,
                &strings(&states),
                &strings(&events),
                since,
                timeout,
            )
            .unwrap_err();
            assert_eq!(
                error.code, "invalid_arguments",
                "{states:?} {events:?} {since:?}"
            );
        }
    }

    #[test]
    fn states_map_onto_milestones_and_exited_ends_every_follow() {
        let asked = milestone("agent.needs_input", json!({"kind":"approval"}));
        let resolved = milestone(
            "agent.needs_input",
            json!({"kind":"approval","resolved":true}),
        );
        assert!(!wait(&[], &[]).ends(&resolved));
        let question = milestone("agent.report", json!({"kind":"question"}));
        let progress = milestone("agent.report", json!({"kind":"progress"}));
        let done = milestone("agent.report", json!({"kind":"done"}));
        let settled = milestone("agent.turn_settled", json!({"outcome":"failed"}));
        let exited = milestone("agent.exited", json!({"exit_status":0}));
        let step = milestone("task.step_changed", json!({}));
        let stalled = milestone("agent.stalled", json!({"silent_seconds":120}));
        let interrupted = milestone("agent.interrupted", json!({}));
        assert_eq!(exit_code(&stalled), NEEDS_INPUT_EXIT);
        let default = wait(&[], &[]);
        for (milestone, ends) in [
            (&asked, true),
            (&stalled, true),
            (&interrupted, false),
            (&question, true),
            (&progress, false),
            (&done, true),
            (&settled, true),
            (&exited, true),
            (&step, false),
        ] {
            assert_eq!(default.ends(milestone), ends, "{milestone}");
        }
        let idle = wait(&["idle"], &["task.step_changed"]);
        assert!(!idle.ends(&asked) && idle.ends(&settled) && idle.ends(&step));
        assert!(idle.ends(&exited), "the terminal exiting ends every wait");
        // A watch shows its selection and ends on done or exit only.
        let watch = Request::new(
            Mode::Watch,
            EXECUTION,
            &[],
            &strings(&["agent.report"]),
            None,
            None,
        )
        .unwrap();
        assert!(!watch.messages() && wait(&["done"], &["agent.message"]).messages());
        assert!(watch.selects(&progress) && !watch.selects(&asked));
        assert!(!watch.ends(&asked) && !watch.ends(&settled));
        assert!(watch.ends(&done) && watch.ends(&exited));
        assert_eq!(
            [&asked, &question, &done, &settled, &exited, &step].map(exit_code),
            [2, 2, 0, 1, 0, 0]
        );
        assert_eq!(
            exit_code(&milestone("agent.exited", json!({"exit_status":3}))),
            1
        );
        assert_eq!(
            exit_code(&milestone("agent.exited", json!({"exit_status":null}))),
            0
        );
    }

    #[test]
    fn a_resumed_follow_keeps_its_selection_and_continues_after_the_cursor() {
        let project = Path::new("/work/acme shop");
        let watch = Request::new(
            Mode::Watch,
            EXECUTION,
            &[],
            &strings(&["agent.report", "agent.needs_input"]),
            Some("e.4"),
            Some(1_800_000),
        )
        .unwrap();
        let start = ["hub", "--project", "/work/acme shop", "agent"];
        let expected = |rest: &[&str]| strings(&[&start[..], rest].concat());
        assert_eq!(
            watch.resume(project, true, Some("e.9")),
            expected(&[
                "watch",
                EXECUTION,
                "--events",
                "agent.report,agent.needs_input",
                "--timeout-ms",
                "1800000",
                "--since",
                "e.9",
                "--json",
            ])
        );
        // An owner that never answered leaves the original start.
        let resumed = watch.resume(project, false, None);
        assert_eq!(resumed[resumed.len() - 2..], ["--since", "e.4"]);
        assert_eq!(
            wait(&["idle"], &[]).resume(project, false, Some("e.9")),
            expected(&["wait", EXECUTION, "--state", "idle", "--since", "e.9"])
        );
    }

    #[test]
    fn timeouts_report_the_current_state_and_reached_waits_the_milestone() {
        let snapshot = json!({"execution":EXECUTION,"kind":"claude","closed":false,"screen":"unknown","reason":"operator_attached"});
        let timeout = result(None, &snapshot, Some("e.4"), Duration::from_millis(7));
        assert_eq!(
            (&timeout["outcome"], &timeout["state"], &timeout["reason"]),
            (
                &json!("timeout"),
                &json!("unknown"),
                &json!("operator_attached")
            )
        );
        assert_eq!(timeout["cursor"], "e.4");
        let settled = milestone("agent.turn_settled", json!({"outcome":"completed"}));
        let reached = result(Some(&settled), &snapshot, Some("e.5"), Duration::ZERO);
        assert_eq!(
            (&reached["outcome"], &reached["state"]),
            (&json!("reached"), &json!("idle"))
        );
        assert!(reached.get("reason").is_none());
        assert_eq!(current(&json!({"closed":true})), "exited");
    }

    #[test]
    fn a_noisy_agent_collapses_into_one_dropped_line_without_losing_ends() {
        let start = Instant::now();
        let mut budget = Budget::new(start);
        let step = milestone("task.step_changed", json!({}));
        let shown = (0..30).filter(|_| budget.admit(&step, start)).count();
        assert_eq!(shown, 20);
        assert!(budget.admit(&milestone("agent.needs_input", json!({})), start));
        assert_eq!(budget.dropped(start, false), None);
        // Once the budget refills, one line reports what was collapsed, and
        // nothing else is shown before it.
        let later = start + Duration::from_secs(1);
        let dropped = budget.dropped(later, false).unwrap();
        assert_eq!(dropped["total"], 10);
        assert_eq!(dropped["counts"]["task.step_changed"], 10);
        assert!(budget.admit(&step, later));
        let mut ending = Budget::new(start);
        for _ in 0..21 {
            ending.admit(&step, start);
        }
        assert_eq!(ending.dropped(start, true).unwrap()["total"], 1);
    }
}
