use super::super::{Arc, Journal, PathBuf, QUIET, State, UnixStream};
use super::*;
use crate::features::agents::milestones::Source;
use std::{cell::RefCell, sync::Mutex};

const EXECUTION: &str = "0123456789abcdef0123456789abcdef";
const IDLE: &str = "\x1b[2J\x1b[H❯ \r\n  ? for shortcuts";
const WORKING: &str = "\x1b[2J\x1b[H✶ Thinking… (esc to interrupt)";
const PROMPT: &str = "\x1b[2J\x1b[H Do you want to proceed?\r\n ❯ 1. Yes\r\n Esc to cancel";

fn terminal(kind: &str, observable: bool) -> (Terminal, UnixStream) {
    let (stream, agent) = UnixStream::pair().unwrap();
    let terminal = Terminal {
        state: Mutex::new(State {
            journal: Journal::new("e".repeat(32), EXECUTION, "workspace", kind),
            lifetime: Lifetime::new(true, observable),
            ..State::default()
        }),
        stream,
        output_scope: crate::features::pagination::scope("agent_terminal_read", &"lifetime")
            .unwrap(),
        workspace: "workspace".into(),
        kind: kind.into(),
        checkout: PathBuf::new(),
        config: None,
        permission_mode: None,
    };
    (terminal, agent)
}

fn show(terminal: &Terminal, screen: &str) {
    let mut state = terminal.state();
    state.append(&terminal.kind, screen.as_bytes());
    state.changed = Instant::now().checked_sub(QUIET);
}

/// A report made after anything the test did before it.
fn report(terminal: &Terminal, kind: &str) {
    report_at(terminal, kind, now() + 1);
}

fn report_at(terminal: &Terminal, kind: &str, occurred_at: u64) {
    let mut event = Event::new("agent.report", Source::Report, json!({"kind": kind}));
    event.occurred_at = occurred_at;
    let mut state = terminal.state();
    let unavailable = state.capture_unavailable();
    state.lifetime.report(&event, unavailable.as_ref());
}

/// The executions one poll stops.
fn poll(terminal: &Terminal, succeeds: bool) -> Vec<String> {
    let stopped = RefCell::new(Vec::new());
    terminal.end_if_done(|execution| {
        stopped.borrow_mut().push(execution.to_owned());
        succeeds
    });
    stopped.into_inner()
}

fn described(terminal: &Terminal) -> (String, String) {
    let mut report = json!({});
    terminal.state().lifetime.describe(&mut report);
    let field = |name: &str| report[name].as_str().unwrap_or_default().to_owned();
    (field("lifetime_state"), field("lifetime_reason"))
}

#[test]
fn a_done_report_ends_the_terminal_once_its_turn_settles() {
    let (terminal, _agent) = terminal("claude", true);
    // An idle terminal alone, or another report, ends nothing.
    show(&terminal, IDLE);
    for kind in ["progress", "question", "blocked"] {
        report(&terminal, kind);
        assert!(poll(&terminal, true).is_empty(), "{kind}");
    }
    show(&terminal, WORKING);
    report(&terminal, "done");
    // The reporting turn is still running, then waits for an answer.
    assert_eq!(poll(&terminal, true), Vec::<String>::new());
    show(&terminal, PROMPT);
    assert_eq!(poll(&terminal, true), Vec::<String>::new());
    assert_eq!(described(&terminal).0, "settling");
    show(&terminal, IDLE);
    assert_eq!(poll(&terminal, true), [EXECUTION]);
    assert_eq!(described(&terminal), ("ending".into(), String::new()));
    // Nothing can start a turn or attach while it ends, and it ends once.
    assert!(terminal.state().delivering);
    assert_eq!(poll(&terminal, true), Vec::<String>::new());
}

#[test]
fn new_input_or_an_operator_keeps_the_terminal_until_a_later_done_report() {
    let (terminal, _agent) = terminal("claude", true);
    for why in ["newer_turn", "interrupted", "operator_attached"] {
        show(&terminal, WORKING);
        report(&terminal, "done");
        terminal.state().lifetime.take_over(why);
        show(&terminal, IDLE);
        assert!(poll(&terminal, true).is_empty(), "{why}");
        assert_eq!(described(&terminal), ("waiting".into(), why.into()));
    }
    // A report saved before the takeover can be read after it.
    report_at(&terminal, "done", now() - 1);
    assert_eq!(poll(&terminal, true), Vec::<String>::new());
    assert_eq!(described(&terminal).1, "newer_turn");
    // A question after done means the agent is not finished.
    report(&terminal, "done");
    report(&terminal, "question");
    assert_eq!(poll(&terminal, true), Vec::<String>::new());
    assert_eq!(described(&terminal).1, "newer_report");
    report(&terminal, "done");
    assert_eq!(poll(&terminal, true), [EXECUTION]);
}

#[test]
fn an_unobserved_terminal_stays_open_and_says_why() {
    let (attached, _agent) = terminal("claude", true);
    show(&attached, IDLE);
    let (operator, _peer) = UnixStream::pair().unwrap();
    attached.state().operator = Some(Arc::new(operator));
    report(&attached, "done");
    assert_eq!(poll(&attached, true), Vec::<String>::new());
    assert_eq!(described(&attached).1, "operator_attached");
    let (gemini, _agent) = terminal("gemini", false);
    report(&gemini, "done");
    assert_eq!(poll(&gemini, true), Vec::<String>::new());
    assert_eq!(described(&gemini).1, "turn_not_observable");
    assert!(gemini.state().lifetime.detail().contains("stays open"));
}

#[test]
fn a_failed_stop_leaves_the_terminal_usable() {
    let (terminal, _agent) = terminal("claude", true);
    show(&terminal, IDLE);
    report(&terminal, "done");
    assert_eq!(poll(&terminal, false), [EXECUTION]);
    assert!(!terminal.state().delivering);
    assert_eq!(
        described(&terminal),
        ("waiting".into(), "stop_failed".into())
    );
    assert_eq!(poll(&terminal, true), Vec::<String>::new());
}

#[test]
fn a_terminal_is_reusable_unless_the_launch_said_otherwise() {
    let (terminal, _agent) = terminal("claude", true);
    terminal.state().lifetime = Lifetime::new(false, true);
    show(&terminal, IDLE);
    report(&terminal, "done");
    assert_eq!(poll(&terminal, true), Vec::<String>::new());
    let mut report = json!({});
    terminal.state().lifetime.describe(&mut report);
    assert_eq!(report, json!({"lifetime": "reusable"}));
}
