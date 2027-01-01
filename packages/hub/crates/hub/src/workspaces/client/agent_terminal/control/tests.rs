use super::{
    super::{Lifetime, Position, collect_screens},
    *,
};
use crate::{
    execution::process::terminal::read_frame,
    features::agents::milestones::{Journal, ScreenWatch},
};
use std::{net::Shutdown, os::unix::net::UnixStream, path::PathBuf, sync::Mutex};

use canonic_agent_kit::terminal::Choice;

const DOWN: &[u8] = b"\x1b[B";
const ENTER: &[u8] = b"\r";
const EXECUTION: &str = "0123456789abcdef0123456789abcdef";
const IDLE: &str = "\x1b[2J\x1b[H❯ \r\n  ? for shortcuts";
const WORKING: &str = "\x1b[2J\x1b[H✶ Thinking… (esc to interrupt)";
const OPTIONS: [&str; 4] = ["CSV", "JSON Lines", "Type something.", "Chat about this"];

fn terminal(kind: &str, checkout: PathBuf) -> (Terminal, UnixStream) {
    let (stream, agent) = UnixStream::pair().unwrap();
    let terminal = Terminal {
        state: Mutex::new(State {
            journal: Journal::new("e".repeat(32), EXECUTION, "workspace", kind),
            ..State::default()
        }),
        stream,
        output_scope: crate::features::pagination::scope("agent_terminal_read", &"control")
            .unwrap(),
        workspace: "workspace".into(),
        kind: kind.into(),
        checkout,
        config: None,
        permission_mode: None,
    };
    (terminal, agent)
}

fn draw(terminal: &Terminal, screen: &str) {
    terminal.state().append(&terminal.kind, screen.as_bytes());
}

fn settle(terminal: &Terminal) {
    terminal.state().settle();
}

fn dialog(highlighted: usize) -> String {
    use std::fmt::Write as _;
    let mut screen = String::from("\x1b[2J\x1b[H ☐ Format\r\n\r\nWhich format?\r\n\r\n");
    for (index, option) in OPTIONS.iter().enumerate() {
        let pointer = if index == highlighted { '❯' } else { ' ' };
        let _ = write!(screen, "{pointer} {}. {option}\r\n", index + 1);
    }
    screen.push_str("\r\nEnter to select · ↑/↓ to navigate · Esc to cancel");
    screen
}

/// The ID a follower would have seen with this screen.
fn id_of(screen: &str) -> String {
    let (terminal, _stream) = terminal("claude", PathBuf::new());
    draw(&terminal, screen);
    let question = terminal.question(&terminal.state()).unwrap();
    question.id()
}

/// Runs `act` while `agent` handles each key press, and returns the result
/// with the keys it saw.
fn with_agent(
    terminal: &Terminal,
    stream: &UnixStream,
    mut agent: impl FnMut(&[u8]) + Send,
    act: impl FnOnce() -> Result<Value>,
) -> (Result<Value>, Vec<Vec<u8>>) {
    thread::scope(|scope| {
        let keys = scope.spawn(move || {
            let mut keys = Vec::new();
            while let Ok(Some((DATA, key))) = read_frame(stream) {
                agent(&key);
                keys.push(key);
            }
            keys
        });
        let result = act();
        terminal.stream.shutdown(Shutdown::Write).unwrap();
        (result, keys.join().unwrap())
    })
}

#[test]
fn an_interrupt_ends_the_turn_and_leaves_the_session_ready() {
    let temp = tempfile::tempdir().unwrap();
    let (terminal, stream) = terminal("claude", temp.path().into());
    draw(&terminal, WORKING);
    let (result, keys) = with_agent(
        &terminal,
        &stream,
        |_| draw(&terminal, IDLE),
        || terminal.interrupt(temp.path(), EXECUTION),
    );
    let result = result.unwrap();
    assert_eq!(result["outcome"], "interrupt_sent", "{result}");
    assert_eq!(result["state"], "idle", "{result}");
    assert!(result["terminal_cursor"].is_string(), "{result}");
    assert_eq!(keys, [b"\x1b".to_vec()]);
    let state = terminal.state();
    assert_eq!(
        state.journal.page(0, false)["milestones"][0]["type"],
        "agent.interrupted"
    );
    assert!(!state.delivering && terminal.input_ready(&state, Instant::now()) == Some(Ok(())));
}

#[test]
fn an_interrupt_leaves_an_idle_an_attached_and_an_unobservable_terminal_alone() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (claude, stream) = terminal("claude", root.into());
    draw(&claude, IDLE);
    settle(&claude);
    let ((), keys) = {
        let (result, keys) = with_agent(
            &claude,
            &stream,
            |_| {},
            || {
                let idle = claude.interrupt(root, EXECUTION)?;
                assert_eq!(
                    (&idle["outcome"], &idle["state"]),
                    (&json!("already_idle"), &json!("idle"))
                );
                draw(&claude, WORKING);
                let (operator, _peer) = UnixStream::pair().unwrap();
                claude.state().operator = Some(std::sync::Arc::new(operator));
                claude.interrupt(root, EXECUTION)
            },
        );
        let error = result.unwrap_err();
        assert_eq!(error.code, "agent_busy", "{error:?}");
        assert_eq!(error.context["state"], "operator_attached");
        assert!(error.context.contains_key("attach_command"));
        ((), keys)
    };
    assert!(keys.is_empty(), "{keys:?}");
    let (gemini, _stream) = terminal("gemini", root.into());
    assert_eq!(
        gemini.interrupt(root, EXECUTION).unwrap_err().code,
        "agent_capability"
    );
}

#[test]
fn a_codex_turn_is_interrupted_by_its_own_reports() {
    let temp = tempfile::tempdir().unwrap();
    let (codex, stream) = terminal("codex", temp.path().into());
    draw(&codex, "\x1b]7501;state=working:app=codex\x1b\\");
    let (result, keys) = with_agent(
        &codex,
        &stream,
        |_| draw(&codex, "\x1b]7501;state=idle:app=codex\x1b\\"),
        || codex.interrupt(temp.path(), EXECUTION),
    );
    assert_eq!(result.unwrap()["state"], "idle");
    assert_eq!(keys, [b"\x1b".to_vec()]);
}

#[test]
fn a_dismissed_codex_prompt_is_not_reported_from_its_old_status() {
    let temp = tempfile::tempdir().unwrap();
    let (codex, stream) = terminal("codex", temp.path().into());
    draw(
        &codex,
        "Continue?\x1b]7501;state=blocked:kind=question:id=q1:app=codex\x1b\\",
    );
    let (result, _) = with_agent(
        &codex,
        &stream,
        |_| {
            draw(&codex, "\x1b[2J");
            thread::sleep(TICK * 8);
            draw(&codex, "\x1b]7501;state=idle:app=codex\x1b\\");
        },
        || codex.interrupt(temp.path(), EXECUTION),
    );
    let result = result.unwrap();
    assert_eq!(result["state"], "idle", "{result}");
}

#[test]
fn a_blocked_prompt_gets_no_interrupt_even_while_it_redraws() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::write(
        root.join("hub.yml"),
        "version: 2\nagent_input:\n  block_on_prompt: true\n",
    )
    .unwrap();
    let (terminal, stream) = terminal("claude", root.into());
    draw(&terminal, &dialog(0));
    // The screen never settles while Hub looks at it.
    terminal.state().changed = Some(Instant::now() + LOOK * 10);
    let (result, keys) = with_agent(
        &terminal,
        &stream,
        |_| {},
        || terminal.interrupt(root, EXECUTION),
    );
    let error = result.unwrap_err();
    assert_eq!(error.context["state"], "waiting_prompt", "{error:?}");
    assert!(keys.is_empty(), "{keys:?}");
}

#[test]
fn a_blocked_prompt_lost_halfway_through_a_redraw_gets_no_interrupt() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::write(
        root.join("hub.yml"),
        "version: 2\nagent_input:\n  block_on_prompt: true\n",
    )
    .unwrap();
    let (terminal, stream) = terminal("claude", root.into());
    draw(&terminal, &dialog(0));
    // Only the first lines of the redrawn dialog have arrived.
    draw(&terminal, "\x1b[2J\x1b[H ☐ Format\r\n\r\nWhich format?");
    terminal.state().changed = Some(Instant::now() + LOOK * 10);
    let (result, keys) = with_agent(
        &terminal,
        &stream,
        |_| draw(&terminal, IDLE),
        || {
            let refused = terminal.interrupt(root, EXECUTION).unwrap_err();
            assert_eq!(refused.context["state"], "output_active", "{refused:?}");
            // A running turn redraws all the time and stays interruptible.
            draw(&terminal, WORKING);
            terminal.interrupt(root, EXECUTION)
        },
    );
    assert_eq!(result.unwrap()["outcome"], "interrupt_sent");
    assert_eq!(keys, [b"\x1b".to_vec()]);
}

#[test]
fn an_answer_moves_to_the_named_option_before_it_submits() {
    let temp = tempfile::tempdir().unwrap();
    let (terminal, stream) = terminal("claude", temp.path().into());
    draw(&terminal, &dialog(0));
    settle(&terminal);
    let observed = terminal.observation(&json!({}), Instant::now()).unwrap();
    assert_eq!(observed["screen"], "attention", "{observed}");
    assert_eq!(observed["question"]["text"], "Which format?");
    let labels: Vec<_> = observed["question"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["label"].as_str().unwrap())
        .collect();
    // The free-text field is not something to choose.
    assert_eq!(labels, ["CSV", "JSON Lines", "Chat about this"]);
    // An answer is new input, so the done report before it ends nothing.
    let mut done = Event::new("agent.report", Source::Report, json!({"kind": "done"}));
    done.occurred_at += 1;
    {
        let mut state = terminal.state();
        state.lifetime = Lifetime::new(true, true);
        state.lifetime.report(&done, None);
    }
    let mut highlighted = 0;
    let (result, keys) = with_agent(
        &terminal,
        &stream,
        |key| {
            if key == DOWN {
                highlighted += 1;
                draw(&terminal, &dialog(highlighted));
            } else {
                draw(&terminal, WORKING);
            }
        },
        || {
            let asked = observed["question"]["id"].as_str().unwrap();
            terminal.answer(temp.path(), EXECUTION, asked, "Chat about this")
        },
    );
    let result = result.unwrap();
    assert_eq!(
        (&result["outcome"], &result["state"]),
        (&json!("answered"), &json!("working")),
        "{result}"
    );
    assert_eq!(keys, [DOWN, DOWN, DOWN, ENTER].map(<[u8]>::to_vec));
    let mut lifetime = json!({});
    terminal.state().lifetime.describe(&mut lifetime);
    assert_eq!(lifetime["lifetime_reason"], "newer_turn", "{lifetime}");
}

#[test]
fn an_answer_that_cannot_be_confirmed_submits_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (terminal, stream) = terminal("claude", root.into());
    let asked = id_of(&dialog(0));
    let (result, keys) = with_agent(
        &terminal,
        &stream,
        |_| {},
        || {
            let refused = |option: &str, expected: &str| {
                settle(&terminal);
                let error = terminal
                    .answer(root, EXECUTION, &asked, option)
                    .unwrap_err();
                assert_eq!(error.code, expected, "{error:?}");
                error
            };
            draw(&terminal, IDLE);
            refused("CSV", "agent_question_missing");
            draw(
                &terminal,
                "\x1b[2J\x1b[HDo you want to proceed?\r\n❯ 1. Yes\r\n  2. No\r\n\r\nEsc to cancel",
            );
            refused("Yes", "agent_question_missing");
            // The agent's own text quotes the dialog above a real prompt.
            draw(
                &terminal,
                &format!(
                    "{}\r\n Do you want to proceed?\r\n ❯ 1. Yes\r\n   2. No\r\n Esc to cancel",
                    dialog(0)
                ),
            );
            refused("CSV", "agent_question_missing");
            // A later question offers the same label.
            let later = dialog(0).replace("Which format?", "Which fallback?");
            draw(&terminal, &later);
            let changed = refused("CSV", "agent_question_changed");
            assert_eq!(changed.context["question"]["id"], id_of(&later));
            draw(&terminal, &dialog(0));
            let unknown = refused("XML", "invalid_arguments");
            assert_eq!(unknown.context["question"]["options"][0]["label"], "CSV");
            refused("Type something.", "invalid_arguments");
            std::fs::write(
                root.join("hub.yml"),
                "version: 2\nagent_input:\n  block_on_prompt: true\n",
            )
            .unwrap();
            let blocked = refused("CSV", "agent_busy");
            assert_eq!(blocked.context["state"], "waiting_prompt");
            std::fs::write(root.join("hub.yml"), "version: 2\n").unwrap();
            // The highlight never moves, so Enter would choose another option.
            settle(&terminal);
            terminal.answer(root, EXECUTION, &asked, "JSON Lines")
        },
    );
    assert_eq!(result.unwrap_err().code, "agent_answer_unconfirmed");
    assert_eq!(keys, [DOWN.to_vec()]);
}

#[test]
fn options_that_read_alike_are_not_chosen_by_position() {
    let option = |label: &str| Choice {
        label: label.into(),
        description: String::new(),
        free_text: false,
    };
    let question = Question {
        text: "Which one?".into(),
        options: vec![option("Same"), option("Same"), option("Other")],
        highlighted: 0,
        multi_select: false,
    };
    let asked = question.id();
    assert!(choice(&question, &asked, "Other").is_ok());
    assert_eq!(
        choice(&question, &asked, "Same").unwrap_err().code,
        "agent_question_unsupported"
    );
}

#[test]
fn a_prompt_that_was_answered_or_dismissed_is_not_pending_afterwards() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for answers in [true, false] {
        let (terminal, stream) = terminal("claude", root.into());
        draw(&terminal, &dialog(0));
        settle(&terminal);
        thread::scope(|scope| {
            scope.spawn(|| super::super::track(root, &terminal, None, None, None));
            assert!(terminal.poll(SETTLE, |state| state.journal.pending().is_some()));
            let (result, _) = with_agent(
                &terminal,
                &stream,
                |_| draw(&terminal, IDLE),
                || {
                    let result = if answers {
                        terminal.answer(root, EXECUTION, &id_of(&dialog(0)), "CSV")
                    } else {
                        terminal.interrupt(root, EXECUTION)
                    };
                    let pending = terminal.state().journal.pending().cloned();
                    terminal.state().closed = true;
                    assert_eq!(pending, None);
                    result
                },
            );
            assert_eq!(result.unwrap()["state"], "idle");
        });
    }
}

#[test]
fn a_question_that_only_flickers_after_enter_is_not_answered() {
    let temp = tempfile::tempdir().unwrap();
    let (terminal, stream) = terminal("claude", temp.path().into());
    draw(&terminal, &dialog(0));
    settle(&terminal);
    let (result, keys) = with_agent(
        &terminal,
        &stream,
        |_| {
            draw(&terminal, "\x1b[2J");
            thread::sleep(TICK * 8);
            draw(&terminal, &dialog(0));
        },
        || terminal.answer(temp.path(), EXECUTION, &id_of(&dialog(0)), "CSV"),
    );
    let result = result.unwrap();
    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert_eq!(keys, [ENTER.to_vec()]);
}

#[test]
fn a_reply_lost_after_the_request_leaves_the_outcome_unknown() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("owner");
    let owner = std::os::unix::net::UnixListener::bind(&path).unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            use std::io::Write;
            let (mut stream, _) = owner.accept().unwrap();
            assert_eq!(read_frame(&stream).unwrap().unwrap().0, INTERRUPT);
            // The owner ends in the middle of its reply.
            stream.write_all(&[INTERRUPT]).unwrap();
        });
        let error = deliver(&path, INTERRUPT, b"{}", "outdated").unwrap_err();
        assert_eq!(error.code, "agent_outcome_unknown", "{error:?}");
    });
}

#[test]
fn a_question_stays_recognized_after_a_redraw_of_its_highlight_alone() {
    let temp = tempfile::tempdir().unwrap();
    let (terminal, _stream) = terminal("claude", temp.path().into());
    draw(&terminal, &dialog(0));
    draw(&terminal, "\x1b[?2026h\x1b[5;1H \x1b[6;1H❯\x1b[?2026l");
    settle(&terminal);
    let state = terminal.state();
    assert_eq!(terminal.question(&state).unwrap().highlighted, 1);
    assert_eq!(
        terminal.input_ready(&state, Instant::now()),
        Some(Err(NotReady::Screen(TerminalBusy::Prompt)))
    );
}

#[test]
fn a_turn_end_that_redraws_only_changed_cells_reads_as_idle() {
    let temp = tempfile::tempdir().unwrap();
    let (terminal, _stream) = terminal("claude", temp.path().into());
    let shows = |update: &str| {
        draw(&terminal, update);
        settle(&terminal);
        let now = terminal.observation(&json!({}), Instant::now()).unwrap();
        (now["screen"].clone(), now["reason"].clone())
    };
    // Claude Code 2.1.358 draws the mode line once and leaves it in place.
    let rule = "─".repeat(80);
    let input = format!(
        "\x1b[2J\x1b[H\r\n{rule}❯ \r\n{rule}  ⏵⏵ auto mode on (shift+tab to cycle)\x1b[3;3H"
    );
    assert_eq!(shows(&input), (json!("idle"), Value::Null));
    assert_eq!(
        shows("\x1b[H\r✽ Elucidating…\r\x1b[2B❯ \x1b[3;3H"),
        (json!("working"), Value::Null)
    );
    // The spinner leaves while an answer arrives, before the turn has ended.
    let unrecognized = (json!("unknown"), json!("unrecognized_screen"));
    assert_eq!(shows("\x1b[H\r⏺ Acme\x1b[K"), unrecognized);
    let finished = "\x1b[H\r✻ Baked for 7s · done 2:28 PM\r\x1b[2B❯ \x1b[24;1H\x1b[3;3H";
    assert_eq!(shows(finished), (json!("idle"), Value::Null));
    // A suggested next message is faint. A message would continue a draft,
    // wherever its cursor is.
    assert_eq!(
        shows("\x1b[H\r\x1b[2B❯ \x1b[7mr\x1b[0;2mun the tests\x1b[0m\x1b[3;3H"),
        (json!("idle"), Value::Null)
    );
    assert_eq!(
        shows("\x1b[H\r\x1b[2B❯ run the tests\x1b[3;3H"),
        unrecognized
    );
}

#[test]
fn work_between_two_observations_is_kept_and_quoted_controls_are_not_work() {
    let temp = tempfile::tempdir().unwrap();
    let (terminal, _stream) = terminal("claude", temp.path().into());
    let mut watch = ScreenWatch::default();
    let mut kinds = |updates: &[&str]| {
        for update in updates {
            draw(&terminal, update);
        }
        settle(&terminal);
        let screens = collect_screens(&terminal, &mut terminal.state(), Instant::now());
        screens
            .into_iter()
            .flat_map(|screen| watch.update(screen))
            .map(|event| event.kind)
            .collect::<Vec<_>>()
    };
    let rule = "─".repeat(80);
    let ask = format!("\x1b[2J\x1b[H⏺ Bash\r\n{rule} Do you want to proceed?\r\n Esc to cancel");
    let input = format!("{rule}❯ \r\n{rule}  ⏵⏵ auto mode on (shift+tab to cycle)");
    let working = format!("\x1b[2J\x1b[H✽ Elucidating…\r\n{input}");
    let finished = format!("\x1b[2J\x1b[H✻ Baked for 7s\r\n{input}");
    assert_eq!(kinds(&[&ask]), ["agent.needs_input"]);
    // A redraw above the open prompt neither answers nor repeats it.
    assert_eq!(kinds(&["\x1b[H⏺ esc to interrupt"]), [] as [&str; 0]);
    assert_eq!(
        kinds(&[&working, &ask]),
        ["agent.input_resolved", "agent.needs_input"]
    );
    assert_eq!(
        kinds(&[&working, &finished]),
        ["agent.input_resolved", "agent.turn_settled"]
    );
    let quoted = format!("\x1b[2J\x1b[H⏺ Press esc to interrupt.\r\n✻ Baked for 7s\r\n{input}");
    assert_eq!(kinds(&[&quoted]), [] as [&str; 0]);
}

#[test]
fn an_open_prompt_settles_while_output_above_it_continues() {
    let temp = tempfile::tempdir().unwrap();
    let (terminal, _stream) = terminal("claude", temp.path().into());
    let rule = "─".repeat(80);
    draw(
        &terminal,
        &format!("\x1b[2J\x1b[H⏺ Bash\r\n{rule} Do you want to proceed?\r\n Esc to cancel"),
    );
    let later = Instant::now() + QUIET;
    draw(&terminal, "\x1b[H \x1b[24;1H");
    let ready = || {
        let mut state = terminal.state();
        state.changed = Some(later);
        terminal.input_ready(&state, later)
    };
    assert_eq!(ready(), Some(Err(NotReady::Screen(TerminalBusy::Prompt))));
    // A reader who starts at the cursor sees the whole prompt.
    let observed = terminal.observation(&json!({}), later).unwrap();
    let cursor = observed["terminal_cursor"].as_str().unwrap();
    let Position::Keyset(bytes) = terminal.output_scope.decode(cursor).unwrap() else {
        panic!("terminal cursors are keysets");
    };
    let offset = u64::from_be_bytes(bytes.try_into().unwrap());
    let (page, _) = terminal.state().page(Some(offset), 8192).unwrap();
    let output = page["output"].as_str().unwrap();
    assert!(output.contains("Do you want to proceed?"), "{output}");
    // Input can answer the prompt, so what it shows has to settle again.
    terminal.state().tracker.input_sent(later);
    assert!(matches!(ready(), Some(Err(NotReady::Changing(_)))));
}

#[test]
fn silence_during_a_turn_is_stale_output_but_an_idle_agent_may_be_quiet() {
    let temp = tempfile::tempdir().unwrap();
    let (terminal, _stream) = terminal("claude", temp.path().into());
    let later = Instant::now() + super::super::STALLED * 2;
    // The frozen frame of the reported failure ends inside an escape sequence.
    draw(&terminal, &format!("\x1b]9;4;3;\x07{WORKING}\x1b[2"));
    let now = terminal.observation(&json!({}), Instant::now()).unwrap();
    assert_eq!(
        (&now["screen"], &now["reason"]),
        (&json!("working"), &Value::Null)
    );
    let stalled = terminal.observation(&json!({}), later).unwrap();
    assert_eq!(stalled["screen"], "unknown", "{stalled}");
    assert_eq!(stalled["reason"], "output_stalled", "{stalled}");
    // Its own key press is not output, so an ignored one leaves it stalled.
    let input = terminal.reserve(&mut terminal.state()).unwrap();
    drop(input);
    assert!(terminal.silence(&terminal.state(), later).is_some());
    // Claude Code can end a turn on a screen that Hub does not recognize.
    let finished = "\x1b[?2026h\x1b[2K\x1b[G✻ Baked for 2s\x1b[?2026l\x1b]9;4;0;\x07";
    for quiet in [IDLE.to_owned(), dialog(0), finished.to_owned()] {
        draw(&terminal, &quiet);
        assert_eq!(terminal.silence(&terminal.state(), later), None);
    }
}
