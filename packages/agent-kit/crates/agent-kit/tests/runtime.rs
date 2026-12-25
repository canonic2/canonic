//! Exercise the public runtime through real private streams, a PTY and child processes.
#![cfg(all(unix, feature = "runtime"))]

use canonic_agent_kit::{
    claude::workspace::{Servers, launch_settings},
    events::{Activity, Event},
    relay::{Launch, LaunchOptions, Resume},
    runtime::{AcpConfig, Agent, Integration, Provider, Run, RunResult},
    terminal::stream::Screen,
    usage::Outcome,
};
use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const LIMIT: Duration = Duration::from_secs(5);

fn agent(provider: impl Into<Integration>, body: &str) -> (TempDir, Agent) {
    let folder = tempfile::tempdir().expect("create agent fixture directory");
    let root = folder
        .path()
        .canonicalize()
        .expect("resolve absolute checkout");
    let program = root.join("acme");
    fs::write(
        &program,
        format!("#!/bin/sh\nset -eu\necho $$ > child.pid\n{body}\n"),
    )
    .expect("write fixture executable");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))
        .expect("mark fixture executable");
    (folder, Agent::new(provider, program, root))
}

fn assert_reaped(dir: &Path) {
    let pid = fs::read_to_string(dir.join("child.pid")).expect("read fixture pid");
    assert_eq!(
        kill(
            Pid::from_raw(pid.trim().parse().expect("parse fixture pid")),
            None
        ),
        Err(Errno::ESRCH)
    );
}

fn finish(mut run: Run) -> RunResult {
    let start = Instant::now();
    while start.elapsed() < LIMIT {
        if let Some(result) = run
            .poll(Duration::from_millis(100))
            .expect("poll foreground turn")
        {
            return result;
        }
    }
    panic!("turn did not finish")
}

const ASK: &str = r#"
[ "$ACME_PROFILE" = "test" ]
[ "$1" = "-p" ]
read -r init
echo '{"type":"control_response","response":{"request_id":"initialize","subtype":"success"}}'
read -r prompt
case "$prompt" in *Review*) ;; *) exit 3 ;; esac
echo '{"type":"system","subtype":"init","session_id":"acme"}'
echo '{"type":"control_request","request_id":"approve","request":{"subtype":"can_use_tool","tool_name":"Read","input":{"file":"example"}}}'
read -r answer
case "$answer" in *'"behavior":"deny"'*) ;; *) exit 4 ;; esac
echo '{"type":"result","session_id":"acme","is_error":false,"subtype":"success","result":"declined","usage":{"input_tokens":8,"output_tokens":2}}'
"#;

fn pending() -> (TempDir, Run, String) {
    let (dir, agent) = agent(Provider::Claude, ASK);
    let mut run = agent
        .env("ACME_PROFILE", "test")
        .run("Review")
        .expect("start approval fixture");
    let start = Instant::now();
    while start.elapsed() < LIMIT {
        assert!(
            run.poll(Duration::from_millis(100))
                .expect("wait for approval")
                .is_none()
        );
        if let Some((key, _)) = run.turn().first_question() {
            let key = key.to_owned();
            return (dir, run, key);
        }
    }
    panic!("expected approval")
}

#[test]
fn approval_is_validated_and_delivered_once_and_usage_survives_exit() {
    let (dir, mut run, key) = pending();
    let input = run.turn().pending_input().unwrap();
    assert_eq!(input.kind, canonic_agent_kit::relay::InputKind::Approval);
    assert_eq!(input.key, key);
    assert!(run.answer(&key, &json!({"action":"unknown"})).is_err());
    assert!(run.questions().is_some());
    let decline = json!({"action":"decline"});
    assert!(run.answer(&key, &decline).unwrap());
    assert!(!run.answer(&key, &decline).unwrap());
    let result = finish(run);
    assert_eq!(result.text, "declined");
    assert_eq!(result.outcome, Outcome::Completed);
    assert_eq!(result.tokens.input, Some(8));
    assert!(result.continuation.is_none());
    assert_reaped(dir.path());
}

#[test]
fn cancelling_or_dropping_a_parked_approval_reaps_the_child() {
    for cancel in [true, false] {
        let (dir, run, _) = pending();
        if cancel {
            run.cancel();
        } else {
            drop(run);
        }
        assert_reaped(dir.path());
    }
}

#[test]
fn supervised_launch_rejects_foreign_continuations_and_instructions() {
    let custom = AcpConfig {
        id: "acme",
        name: "Acme CLI",
        launch_args: &["acp"],
        elicitation_form: false,
    };
    for (provider, kind, session) in [
        (Integration::from(custom), "gemini", "private-session"),
        (Provider::Codex.into(), "acme", "private-session"),
        (Provider::Claude.into(), "claude", "private-session"),
        (Provider::Codex.into(), "codex", " "),
    ] {
        let options = LaunchOptions {
            resume: Some(Resume {
                kind: kind.into(),
                session: session.into(),
                preceding: None,
            }),
            ..LaunchOptions::default()
        };
        let Err(error) = Launch::new(provider, "private prompt", options) else {
            panic!("accepted an unusable continuation")
        };
        assert_eq!(error.code, "agent_relay_resume");
        assert!(!error.message.contains("private"));
    }
    let options = LaunchOptions {
        codex_base_instructions: Some("private instructions".into()),
        ..LaunchOptions::default()
    };
    let Err(error) = Launch::new(custom, "private prompt", options) else {
        panic!("accepted Codex instructions for ACP")
    };
    assert_eq!(error.code, "agent_capability");
    assert!(!error.message.contains("private"));
}

#[test]
fn monitored_acp_configures_advertised_models_and_separates_child_output() {
    let (_dir, agent) = agent(
        Provider::Opencode,
        r#"
read -r init
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
read -r session
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"a","configOptions":[{"id":"acme","category":"model"}]}}'
read -r config
case "$config" in *session/set_config_option*) ;; *) exit 1 ;; esac
case "$config" in *'"configId":"acme"'*'"value":"provider/model"'*) ;; *) exit 2 ;; esac
echo '{"jsonrpc":"2.0","id":3,"result":{}}'
read -r prompt
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"a","update":{"sessionUpdate":"agent_message_chunk","_meta":{"opencode/child-session":{"id":"b"}},"content":{"type":"text","text":"child"}}}}'
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"a","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"parent"}}}}'
echo '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}'
"#,
    );
    let (monitor, events) = canonic_agent_kit::relay::Monitor::channel(4);
    let result = finish(
        agent
            .monitor(monitor.clone())
            .model("provider/model")
            .run("go")
            .unwrap(),
    );
    assert_eq!(result.text, "parent");
    assert_eq!(
        events.try_iter().nth(3).unwrap().frame["params"]["update"]["content"]["text"],
        "child"
    );
    assert_eq!(monitor.dropped(), 2);
}

#[test]
fn custom_acp_arguments_survive_resume_without_terminal_capabilities() {
    let custom = AcpConfig {
        id: "acme",
        name: "Acme CLI",
        launch_args: &["serve", "--acp"],
        elicitation_form: true,
    };
    let (dir, agent) = agent(
        custom,
        r#"
[ "$#" = 4 ] && [ "$1" = serve ] && [ "$2" = --acp ] && [ "$3" = --profile ] && [ "$4" = "one two" ]
read -r init
case "$init" in *elicitation*form*) ;; *) exit 1 ;; esac
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}'
read -r request
case "$request" in *session/new*) ;; *session/load*abc*) ;; *) exit 2 ;; esac
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"abc"}}'
read -r prompt
echo '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}'
"#,
    );
    let agent = agent.args(["--profile", "one two"]);
    assert!(agent.start().is_err());
    assert!(agent.clone().codex_base_instructions("Acme").is_err());
    assert!(!dir.path().join("child.pid").exists());
    let first = finish(agent.run("Review").unwrap());
    let second = finish(first.continuation.unwrap().run("Continue").unwrap());
    assert_eq!(second.outcome, Outcome::Completed);
    assert_reaped(dir.path());
}

#[test]
fn codex_instructions_are_native_thread_parameters_only() {
    let (dir, agent) = agent(
        Provider::Codex,
        r#"
case "$*" in *acme-rules*) exit 1 ;; esac
read -r init
echo '{"id":1,"result":{}}'
read -r ready
read -r thread
case "$thread" in *'"baseInstructions":"acme-rules"'*) ;; *) exit 2 ;; esac
echo '{"id":2,"result":{"thread":{"id":"abc"}}}'
read -r turn
case "$turn" in *acme-rules*) exit 3 ;; *Review*) ;; *) exit 4 ;; esac
echo '{"id":3,"result":{"turn":{"id":"turn"}}}'
echo '{"method":"turn/completed","params":{"threadId":"abc","turn":{"id":"turn","status":"completed"}}}'
"#,
    );
    let agent = agent.codex_base_instructions("acme-rules").unwrap();
    assert!(agent.start().is_err());
    assert_eq!(
        finish(agent.run("Review").unwrap()).outcome,
        Outcome::Completed
    );
    assert_reaped(dir.path());
}

#[test]
fn acp_follow_up_keeps_the_session_and_launch_configuration() {
    let (dir, agent) = agent(
        Provider::Gemini,
        r#"
read -r init
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}'
read -r request
if [ -f started ]; then
    case "$request" in *session/load*acme*) ;; *) exit 2 ;; esac
    echo '{"jsonrpc":"2.0","id":2,"result":null}'
else
    case "$request" in *session/new*) ;; *) exit 3 ;; esac
    echo started > started
    echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"acme"}}'
fi
read -r prompt
case "$prompt" in *Follow*) answer="second" ;; *) answer="first" ;; esac
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acme","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"'"$answer"'"}}}}'
echo '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}'
"#,
    );
    let first = finish(agent.run("Hello").unwrap());
    assert_eq!(first.text, "first");
    let second = finish(first.continuation.unwrap().run("Follow up").unwrap());
    assert_eq!(second.text, "second");
    assert_reaped(dir.path());
}

#[test]
fn closing_only_stdout_ends_the_turn_even_with_an_open_input() {
    let (dir, agent) = agent(Provider::Claude, "read -r init\nexec 1>&-\nread -r next");
    let mut run = agent.run("Hello").unwrap();
    assert_eq!(run.poll(LIMIT).err().unwrap().code, "agent_disconnected");
    assert_reaped(dir.path());
}

#[test]
fn corrupt_output_ends_the_turn_and_cannot_trigger_another_delivery() {
    let (dir, agent) = agent(
        Provider::Claude,
        "read -r init\necho malformed\nread -r next",
    );
    let mut run = agent.run("Hello").unwrap();
    assert_eq!(run.poll(LIMIT).err().unwrap().code, "agent_protocol");
    assert!(run.poll(Duration::ZERO).is_err());
    assert_reaped(dir.path());
}

#[test]
fn terminal_waits_for_idle_and_never_submits_text_to_a_choice() {
    let (dir, agent) = agent(
        Provider::Codex,
        r#"
[ -t 0 ] && [ -t 1 ] || exit 2
printf "Acme controlling tty" > /dev/tty
printf '\033]7501;state=idle:app=codex\007'
read -r message
case "$message" in *Review*) ;; *) exit 3 ;; esac
printf '\033]7501;state=blocked:kind=permission:app=codex\007'
read -r never
"#,
    );
    let mut terminal = agent.start().unwrap();
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Idle { .. })
    ));
    assert!(String::from_utf8_lossy(terminal.output().1).contains("Acme controlling tty"));
    assert!(!terminal.interrupt().unwrap());
    terminal.message("Review").unwrap();
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Attention { .. })
    ));
    assert_eq!(terminal.message("Continue").unwrap_err().code, "agent_busy");
    assert!(terminal.interrupt().is_err());
    terminal.stop();
    assert_reaped(dir.path());
}

#[test]
fn a_codex_interrupt_marks_only_the_following_idle_report() {
    use canonic_agent_kit::terminal::{ScreenWatch, Transition};
    let (_dir, agent) = agent(
        Provider::Codex,
        r#"
stty raw -echo
printf '\033]7501;state=working:app=codex\007\033]7501;state=idle:app=codex\007\033]7501;state=working:app=codex\007ready'
key=$(dd bs=1 count=1 2>/dev/null)
[ "$key" = "$(printf '\033')" ] || exit 2
printf '\033]7501;state=idle:app=codex\007'
read -r never
"#,
    );
    let mut terminal = agent.start().unwrap();
    let start = Instant::now();
    while terminal.poll().unwrap() != Some(Screen::Working)
        || !terminal.output().1.ends_with(b"ready")
    {
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(terminal.interrupt().unwrap());
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Idle { .. })
    ));
    let mut watch = ScreenWatch::default();
    assert_eq!(
        terminal.observe(&mut watch).unwrap(),
        [
            Transition::TurnSettled { interrupted: false },
            Transition::TurnSettled { interrupted: true },
        ]
    );
    assert_eq!(terminal.observe(&mut watch).unwrap(), [] as [Transition; 0]);
}

#[test]
fn resumed_terminal_answers_only_the_observed_choice() {
    use canonic_agent_kit::{
        claude::session::Conversation,
        terminal::{ScreenWatch, Transition},
    };

    let (dir, agent) = agent(
        Provider::Claude,
        r#"
case "$*" in *"--resume 01234567-89ab-cdef-0123-456789abcdef"*) ;; *) exit 2 ;; esac
stty raw -echo
printf '\033[2J\033[HWhich format?\r\n\r\n❯ 1. CSV\r\n  2. JSON\r\nEnter to select'
arrow=$(dd bs=1 count=3 2>/dev/null)
[ "$arrow" = "$(printf '\033[B')" ] || exit 3
printf '\033[3;1H  1. CSV\r\n❯ 2. JSON'
enter=$(dd bs=1 count=1 2>/dev/null)
[ "$enter" = "$(printf '\r')" ] || exit 4
printf '\033[2J\033[H❯ \r\n  ? for shortcuts'
read -r never
"#,
    );
    let id = "01234567-89ab-cdef-0123-456789abcdef";
    assert!(
        agent
            .start_claude_session(Conversation::Resume("bad"))
            .is_err()
    );
    let mut terminal = agent
        .start_claude_session(Conversation::Resume(id))
        .unwrap();
    let mut watch = ScreenWatch::default();
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Attention { .. })
    ));
    let question = terminal.question().unwrap();
    assert!(matches!(terminal.observe(&mut watch).unwrap().as_slice(),
        [Transition::NeedsInput { id: Some(asked), .. }] if *asked == question.id()));
    assert!(terminal.answer("stale", "JSON").is_err());
    terminal.answer(&question.id(), "JSON").unwrap();
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Idle { .. })
    ));
    assert_eq!(
        terminal.observe(&mut watch).unwrap(),
        [Transition::InputResolved]
    );
    terminal.stop();
    assert_reaped(dir.path());
}

#[test]
fn large_terminal_paste_survives_a_slow_reader_without_replay() {
    let (dir, agent) = agent(
        Provider::Codex,
        r#"
stty -echo -icanon min 1
printf '\033]7501;state=idle:app=codex\007'
sleep 1
read -r message
[ "${#message}" -eq 32780 ]
printf '\033]7501;state=idle:app=codex\007'
read -r never
"#,
    );
    let mut terminal = agent.env("PATH", "/usr/bin:/bin").start().unwrap();
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Idle { .. })
    ));
    terminal.message(&"x".repeat(32 * 1024)).unwrap();
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Idle { .. })
    ));
    terminal.stop();
    assert_reaped(dir.path());
}

#[test]
fn choice_during_backpressure_prevents_the_submitting_enter() {
    let (dir, agent) = agent(
        Provider::Codex,
        r"
stty -echo -icanon min 1
printf '\033]7501;state=idle:app=codex\007'
dd bs=1 count=1 >/dev/null 2>/dev/null
printf '\033]7501;state=blocked:kind=permission:app=codex\007'
sleep 1
read -r rest
echo submitted > unexpected
",
    );
    let mut terminal = agent.env("PATH", "/usr/bin:/bin").start().unwrap();
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Idle { .. })
    ));
    let failure = terminal.message(&"x".repeat(32 * 1024)).unwrap_err();
    assert_eq!(failure.code, "agent_delivery_unknown");
    assert!(String::from_utf8_lossy(terminal.output().1).contains("state=blocked"));
    assert!(!dir.path().join("unexpected").exists());
    assert_reaped(dir.path());
}

#[test]
fn stopping_a_busy_pty_does_not_require_the_caller_to_drain_it() {
    let (dir, agent) = agent(
        Provider::Codex,
        r"
exec > /dev/tty
echo ready > ready
while :; do printf '%1024s' x; done
",
    );
    let terminal = agent.start().unwrap();
    let start = Instant::now();
    while !dir.path().join("ready").exists() {
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(50));
    let stop = Instant::now();
    terminal.stop();
    assert!(stop.elapsed() < LIMIT);
    assert_reaped(dir.path());
}

#[test]
fn large_foreground_prompt_tolerates_a_slow_reader() {
    let (dir, agent) = agent(
        Provider::Claude,
        r#"
read -r init
echo '{"type":"control_response","response":{"request_id":"initialize","subtype":"success"}}'
/bin/sleep 1
read -r prompt
case "$prompt" in *END*) ;; *) exit 2 ;; esac
echo '{"type":"system","subtype":"init","session_id":"acme"}'
echo '{"type":"result","session_id":"acme","is_error":false,"subtype":"success","result":"ok"}'
"#,
    );
    let prompt = "x".repeat(128 * 1024 - 3) + "END";
    assert_eq!(finish(agent.run(prompt).unwrap()).text, "ok");
    assert_reaped(dir.path());
}

#[test]
fn interrupt_keeps_the_terminal_alive_for_another_turn() {
    let (dir, agent) = agent(
        Provider::Codex,
        r#"
stty -echo -icanon min 1
printf '\033]7501;state=working:app=codex\007'
key=$(dd bs=1 count=1 2>/dev/null)
[ "$key" = "$(printf '\033')" ]
printf '\033]7501;state=idle:app=codex\007'
read -r message
case "$message" in *Next*) ;; *) exit 2 ;; esac
printf '\033]7501;state=idle:app=codex\007'
read -r never
"#,
    );
    let mut terminal = agent.env("PATH", "/usr/bin:/bin").start().unwrap();
    let start = Instant::now();
    while terminal.wait(Duration::from_millis(20)).unwrap() != Some(Screen::Working) {
        assert!(start.elapsed() < LIMIT);
    }
    assert!(terminal.interrupt().unwrap());
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Idle { .. })
    ));
    terminal.message("Next").unwrap();
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Idle { .. })
    ));
    terminal.stop();
    assert_reaped(dir.path());
}

#[test]
fn invalid_launch_input_and_unobservable_terminals_never_spawn() {
    let (dir, agent) = agent(Provider::Gemini, "exit 0");
    assert!(agent.start().is_err());
    assert!(agent.run("   ").is_err());
    assert!(agent.model("bad\nmodel").run("Review").is_err());
    assert!(!dir.path().join("child.pid").exists());
}

#[test]
fn claude_launch_honors_denials_and_isolates_an_unreviewable_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let review = || {
        Some(Servers {
            approved: ["profile", "local", "allowed"].map(String::from).into(),
            ..Servers::default()
        })
    };
    let overlay = launch_settings(
        dir.path(),
        ["profile".into()].into(),
        |_, _| Ok::<_, ()>(Some(br#"{"disabledMcpjsonServers":["local"]}"#.to_vec())),
        review,
    )
    .unwrap();
    let path = overlay.files.as_ref().unwrap().path().join("settings.json");
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(settings["enabledMcpjsonServers"], json!(["allowed"]));
    assert_eq!(
        settings["disabledMcpjsonServers"],
        json!(["local", "profile"])
    );
    let other = tempfile::tempdir().unwrap();
    assert!(
        Agent::new(Provider::Claude, "/bin/false", other.path())
            .claude_settings(overlay)
            .is_err()
    );
    assert!(!path.exists());
    let isolated = launch_settings(dir.path(), BTreeSet::new(), |_, _| Err(()), review).unwrap();
    assert!(isolated.files.is_none());
    assert!(
        isolated
            .arguments
            .iter()
            .any(|arg| arg == "--strict-mcp-config")
    );
}

#[test]
fn native_child_stop_and_restart_keep_the_same_identity() {
    for (name, stopped) in [("SubagentStop", true), ("SubagentStart", false)] {
        let event: Event = serde_json::from_value(json!({
            "session_id":"acme", "hook_event_name": name, "agent_id":"child", "agent_type":"Explore"
        }))
        .unwrap();
        assert_eq!(
            event.activity(),
            Activity::Subagent {
                id: "child",
                stopped,
                kind: Some("Explore"),
                model: None
            }
        );
    }
}
