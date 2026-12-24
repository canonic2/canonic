//! Exercise the public runtime through real private streams, a PTY and child processes.
#![cfg(all(unix, feature = "runtime"))]

use canonic_agent_kit::{
    claude::workspace::{Servers, launch_settings},
    events::{Activity, Event},
    relay::{CodexInputs, Launch, LaunchOptions, Resume},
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

#[test]
fn a_dropped_command_reaps_the_group_leader_while_it_is_still_running() {
    let (root, _) = agent(Provider::Claude, "echo ready\nexec /bin/sleep 30");
    let mut command = std::process::Command::new(root.path().join("acme"));
    command.env_clear().current_dir(root.path());
    let mut task = canonic_agent_kit::runtime::CommandTask::spawn(command).unwrap();
    let start = Instant::now();
    let mut output = Vec::new();
    while output.is_empty() {
        assert!(start.elapsed() < LIMIT);
        assert!(
            task.poll(|chunk| output.extend_from_slice(chunk))
                .unwrap()
                .is_none()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(task);
    assert_reaped(root.path());
}

fn finish(mut run: Run) -> RunResult {
    wait_result(&mut run)
}

fn wait_result(run: &mut Run) -> RunResult {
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
    let key = wait_for_input(&mut run);
    (dir, run, key)
}

fn wait_for_input(run: &mut Run) -> String {
    let start = Instant::now();
    while start.elapsed() < LIMIT {
        assert!(
            run.poll(Duration::from_millis(100))
                .expect("wait for input")
                .is_none()
        );
        if let Some((key, _)) = run.turn().first_question() {
            return key.to_owned();
        }
    }
    panic!("expected input")
}

#[test]
fn claude_background_notifications_reach_the_monitor_without_ending_the_parent_turn() {
    use canonic_agent_kit::claude::tasks::{Change, Location, Outcome as TaskOutcome, Tracker};
    let (dir, client) = agent(
        Provider::Claude,
        r#"
read -r init
echo '{"type":"control_response","response":{"request_id":"initialize","subtype":"success"}}'
read -r prompt
echo '{"type":"system","subtype":"init","session_id":"acme"}'
echo '{"type":"system","subtype":"task_started","session_id":"acme","task_id":"worker","run_id":"a","description":"search","is_backgrounded":false,"task_type":"local_agent"}'
echo '{"type":"system","subtype":"task_updated","session_id":"acme","task_id":"worker","run_id":"a","patch":{"is_backgrounded":true}}'
echo '{"type":"system","subtype":"task_progress","session_id":"acme","task_id":"worker","run_id":"a","description":"reading"}'
echo '{"type":"system","subtype":"background_tasks_changed","session_id":"acme","tasks":[]}'
echo '{"type":"system","subtype":"task_notification","session_id":"acme","task_id":"worker","run_id":"a","summary":"child","status":"completed"}'
echo '{"type":"result","session_id":"acme","is_error":false,"subtype":"success","result":"parent"}'
"#,
    );
    let (monitor, events) = canonic_agent_kit::relay::Monitor::channel(12);
    let result = finish(client.monitor(monitor.clone()).run("go").unwrap());
    assert_eq!(result.text, "parent");
    assert_reaped(dir.path());
    assert_eq!(monitor.dropped(), 0);
    let mut tasks = Tracker::new("acme").unwrap();
    let mut reports = Vec::new();
    for event in events.try_iter() {
        if let Change::Finished(report) = tasks.observe(&event.frame).unwrap() {
            assert_eq!(report.task.location, Location::Missing);
            assert_eq!(report.task.description, "reading");
            assert_eq!(report.outcome, TaskOutcome::Completed);
            reports.push(report.summary.unwrap().to_owned());
        }
    }
    assert_eq!(reports, ["child"]);
}

#[test]
fn claude_command_notice_on_the_closing_turn_preserves_a_reply_wait() {
    use canonic_agent_kit::{
        claude::tasks::{Change, Delivery, Tracker},
        dispatch::{
            Binding,
            runs::{
                Decision, Phase, Run as Attempt, Runs, Source,
                roster::{Kind, Roster},
            },
        },
        relay::Monitor,
    };
    let (dir, client) = agent(
        Provider::Claude,
        r#"
read -r init
echo '{"type":"control_response","response":{"request_id":"initialize","subtype":"success"}}'
read -r prompt
echo '{"type":"system","subtype":"init","session_id":"acme"}'
echo '{"type":"system","subtype":"task_started","session_id":"acme","task_id":"build","task_type":"local_bash","description":"compile","is_backgrounded":true}'
echo '{"type":"system","subtype":"task_notification","session_id":"acme","task_id":"build","status":"completed","summary":"ok"}'
echo '{"type":"result","session_id":"acme","is_error":false,"subtype":"success","result":"closing"}'
"#,
    );
    let (monitor, events) = Monitor::channel(12);
    let result = finish(client.monitor(monitor.clone()).run("go").unwrap());
    assert_eq!(result.text, "closing");
    assert_reaped(dir.path());
    assert_eq!(monitor.dropped(), 0);
    let mut tracker = Tracker::new("acme").unwrap();
    let binding = Binding {
        agent: "claude".into(),
        account: "acme".into(),
        workspace: "project".into(),
        environment: "host".into(),
    };
    let mut roster = Roster::new(binding, 1).unwrap();
    let owner = Attempt {
        ordinal: 5,
        session: 1,
        source: Source::Task(2),
        phase: Phase::Terminal,
    };
    for event in events.try_iter() {
        match tracker.observe(&event.frame).unwrap() {
            Change::Task(id) => {
                let command = tracker
                    .get(id)
                    .unwrap()
                    .item(Kind::Command, "build".into(), false);
                roster.track(owner, command).unwrap();
            }
            Change::Finished(report) => {
                let job = roster.jobs().next().unwrap().clone();
                report
                    .hold_command(&mut roster, &job, Delivery::Session)
                    .unwrap()
                    .unwrap();
            }
            _ => {}
        }
    }
    let view = Runs::observe(&[owner], &roster.work(&[owner]).unwrap()).unwrap();
    assert_eq!(view.decision(2), Some(Decision::Wait(5)));
}

#[test]
fn claude_answers_a_native_question_and_returns_plan_feedback_on_private_pipes() {
    use canonic_agent_kit::relay::{ClaudeInputs, ClaudePlans, ClaudeQuestions};
    let (dir, client) = agent(
        Provider::Claude,
        r#"
read -r init
echo '{"type":"control_response","response":{"request_id":"initialize","subtype":"success"}}'
read -r prompt
echo '{"type":"system","subtype":"init","session_id":"acme"}'
echo '{"type":"control_request","request_id":"q","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"header":"Target","question":"Where?","options":[{"label":"A","description":"One"},{"label":"B","description":"Two"}],"multiSelect":false}]}}}'
read -r answer
case "$answer" in *'"answers":{"Where?":"B"}'*) ;; *) exit 5 ;; esac
echo '{"type":"control_request","request_id":"p","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","input":{"plan":"Edit B"}}}'
read -r review
case "$review" in *'"behavior":"deny"'*) ;; *) exit 6 ;; esac
case "$review" in *'"message":"Wait"'*) ;; *) exit 7 ;; esac
echo '{"type":"result","session_id":"acme","is_error":false,"subtype":"success","result":"received"}'
"#,
    );
    let client = client
        .claude_inputs(ClaudeInputs {
            questions: ClaudeQuestions::Choices,
            plans: ClaudePlans::Capture,
        })
        .unwrap();
    assert!(client.start().is_err());
    let mut run = client.run("Review").unwrap();
    let key = wait_for_input(&mut run);
    let answer = |choice: &str| json!({"action":"accept","content":{"q1":choice}});
    assert!(run.answer(&key, &answer("C")).is_err());
    assert!(run.answer(&key, &answer("B")).unwrap());
    let plan = wait_for_input(&mut run);
    assert_ne!(plan, key);
    assert!(
        run.answer(
            &plan,
            &json!({"action":"accept","content":{"feedback":"Wait"}})
        )
        .unwrap()
    );
    assert_eq!(finish(run).text, "received");
    assert_reaped(dir.path());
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
fn acp_capture_retains_a_host_sized_prefix_without_stitching_later_chunks() {
    let prefix = "x".repeat(64 * 1024 - 1);
    let body = r#"
read -r init
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
read -r session
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"a"}}'
read -r prompt
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"a","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"PREFIX🌱"}}}}'
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"a","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"!"}}}}'
echo '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}'
"#.replace("PREFIX", &prefix);
    let (_dir, agent) = agent(Provider::Opencode, &body);
    let result = finish(agent.clone().run("go").unwrap());
    assert_eq!(result.text, prefix);
    assert!(result.text_truncated);
    let complete = format!("{prefix}🌱!");
    let result = finish(agent.clone().text_limit(complete.len()).run("go").unwrap());
    assert_eq!(result.text, complete);
    assert!(!result.text_truncated);
    let result = finish(agent.text_limit(0).run("go").unwrap());
    assert_eq!(result.text, "");
    assert!(result.text_truncated);
    assert_eq!(result.outcome, Outcome::Completed);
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
fn codex_scoped_permissions_are_reviewed_before_each_delivery() {
    use canonic_agent_kit::codex::approvals::Scope;
    let (dir, agent) = agent(
        Provider::Codex,
        r#"
read -r init
echo '{"id":1,"result":{}}'
read -r ready
read -r thread
echo '{"id":2,"result":{"thread":{"id":"abc"}}}'
read -r prompt
echo '{"id":3,"result":{"turn":{"id":"turn"}}}'
echo '{"id":9,"method":"item/permissions/requestApproval","params":{"threadId":"abc","turnId":"turn","itemId":"net","permissions":{"network":{"enabled":true}}}}'
read -r answer
case "$answer" in *'"scope":"session"'*) ;; *) exit 1 ;; esac
case "$answer" in *'"network":{"enabled":true}'*) ;; *) exit 2 ;; esac
echo '{"id":10,"method":"mcpServer/elicitation/request","params":{"threadId":"abc","turnId":"turn","serverName":"desk","message":"Use editor?","mode":"form","requestedSchema":{"type":"object","properties":{}},"_meta":{"app_name":"Editor","persist":["session","always"]}}}'
read -r answer
case "$answer" in *'"action":"cancel"'*) ;; *) exit 3 ;; esac
echo '{"method":"turn/completed","params":{"threadId":"abc","turn":{"id":"turn","status":"completed"}}}'
"#,
    );
    let agent = agent
        .codex_approvals(&[Scope::Turn, Scope::Session])
        .unwrap();
    assert!(agent.start().is_err());
    assert!(!dir.path().join("child.pid").exists());
    let mut run = agent.run("Review").unwrap();
    let key = wait_for_input(&mut run);
    assert!(
        run.answer(
            &key,
            &json!({"action":"accept","content":{"scope":"session"}})
        )
        .unwrap()
    );
    let next = wait_for_input(&mut run);
    assert_ne!(key, next);
    assert!(
        run.answer(
            &next,
            &json!({"action":"accept","content":{"scope":"always"}})
        )
        .is_err()
    );
    assert!(run.answer(&next, &json!({"action":"cancel"})).unwrap());
    assert_eq!(finish(run).outcome, Outcome::Completed);
    assert_reaped(dir.path());
}

#[test]
fn codex_project_approval_delivers_only_one_time_replies_on_the_pipe() {
    use canonic_agent_kit::{
        codex::approvals::Scope,
        dispatch::t3::approvals::{
            Context, Decision, Origin, Outcome as Approval, Server, Settings, Update,
        },
    };
    struct Store(Value);
    impl Settings for Store {
        fn read(&mut self, owner: &str) -> Option<Value> {
            assert_eq!(owner, "acme");
            Some(self.0.clone())
        }
        fn update(&mut self, owner: &str, change: &Update) -> bool {
            assert_eq!(owner, "acme");
            change.apply(&mut self.0).expect("valid settings")
        }
    }
    let (dir, agent) = agent(
        Provider::Codex,
        r#"
read -r init
echo '{"id":1,"result":{}}'
read -r ready
read -r thread
echo '{"id":2,"result":{"thread":{"id":"abc"}}}'
read -r prompt
echo '{"id":3,"result":{"turn":{"id":"turn"}}}'
for id in 9 10
do
  echo '{"id":'"$id"',"method":"mcpServer/elicitation/request","params":{"threadId":"abc","turnId":"turn","serverName":"t3-code","mode":"form","message":"Delegate?","_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"delegate_task","persist":["session","always"]},"requestedSchema":{"type":"object","properties":{}}}}'
  read -r answer
  echo "$answer" >> answers
done
echo '{"method":"turn/completed","params":{"threadId":"abc","turn":{"id":"turn","status":"completed"}}}'
"#,
    );
    let mut run = agent
        .codex_approvals(&[Scope::Once])
        .unwrap()
        .run("Review")
        .unwrap();
    let mut store = Store(json!({}));
    let host = Context {
        owner: "acme",
        project_id: "project",
        instance_id: "coding",
        origin: Origin::Builtin {
            server: Server::Gateway,
            tool: "delegate_task",
        },
    };
    for (decision, expected) in [
        (Decision::Remember, Approval::Saved),
        (Decision::IfRemembered, Approval::Matched),
    ] {
        wait_for_input(&mut run);
        let review = host.review(run.turn()).unwrap();
        assert_eq!(
            review
                .deliver(&mut run, host, decision, &mut store)
                .unwrap(),
            Some(expected)
        );
    }
    assert_eq!(finish(run).outcome, Outcome::Completed);
    assert_reaped(dir.path());
    let answers = fs::read_to_string(dir.path().join("answers")).unwrap();
    let replies = answers
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("native response"))
        .collect::<Vec<_>>();
    assert_eq!(
        replies,
        [9, 10].map(|id| json!({"id":id,"result":{"action":"accept","content":{}}}))
    );
}

#[test]
fn codex_foreground_questions_use_the_operator_answer_and_cannot_launch_in_a_pty() {
    let (dir, agent) = agent(
        Provider::Codex,
        r#"
read -r init
case "$init" in *'"experimentalApi":true'*) ;; *) exit 1 ;; esac
echo '{"id":1,"result":{}}'
read -r ready
read -r thread
echo '{"id":2,"result":{"thread":{"id":"abc"}}}'
read -r prompt
echo '{"id":3,"result":{"turn":{"id":"turn"}}}'
echo '{"id":12,"method":"item/tool/requestUserInput","params":{"threadId":"abc","turnId":"turn","itemId":"item","questions":[{"id":"name","header":"Name","question":"Which name?"}]}}'
read -r answer
case "$answer" in *'"name":{"answers":["Acme"]}'*) ;; *) exit 2 ;; esac
echo '{"method":"turn/completed","params":{"threadId":"abc","turn":{"id":"turn","status":"completed"}}}'
"#,
    );
    let agent = agent
        .codex_inputs(CodexInputs {
            tool_questions: true,
            file_changes: false,
        })
        .unwrap();
    assert!(agent.start().is_err());
    assert!(!dir.path().join("child.pid").exists());
    let mut run = agent.run("Review").unwrap();
    let key = wait_for_input(&mut run);
    assert!(
        run.answer(&key, &json!({"action":"accept","content":{}}))
            .is_err()
    );
    assert!(
        run.answer(&key, &json!({"action":"accept","content":{"name":"Acme"}}))
            .unwrap()
    );
    assert_eq!(finish(run).outcome, Outcome::Completed);
    assert_reaped(dir.path());
}

#[test]
fn codex_model_controls_follow_the_native_thread_and_one_turn_speed_expires() {
    use canonic_agent_kit::codex::models::{Options, Selection, ThreadTier};
    let (dir, agent) = agent(
        Provider::Codex,
        r#"
read -r init
echo '{"id":1,"result":{}}'
read -r ready
read -r thread
if [ -f thread-2 ]; then n=3; elif [ -f thread-1 ]; then n=2; else n=1; fi
printf '%s' "$thread" > "thread-$n"
echo '{"id":2,"result":{"thread":{"id":"shared"},"model":"choice"}}'
read -r turn
printf '%s' "$turn" > "turn-$n"
echo '{"id":3,"result":{"turn":{"id":"turn"}}}'
echo '{"method":"turn/completed","params":{"threadId":"shared","turn":{"id":"turn","status":"completed"}}}'
"#,
    );
    let selection = Selection::new(
        "choice".into(),
        Some("work".into()),
        Options {
            effort: Some("high".into()),
            service_tier: ThreadTier::Named("priority".into()),
            service_tier_for_turn: Some("default".into()),
        },
    )
    .unwrap();
    let agent = agent
        .codex_model(selection)
        .unwrap()
        .codex_base_instructions("rules")
        .unwrap();
    assert!(agent.start().is_err());
    assert!(agent.clone().model("other").run("prompt").is_err());
    assert!(!dir.path().join("child.pid").exists());
    let first = finish(agent.run("one").unwrap());
    assert_eq!(first.outcome, Outcome::Completed);
    let second = finish(first.continuation.unwrap().run("two").unwrap());
    assert_eq!(second.outcome, Outcome::Completed);
    let read = |name: &str| {
        serde_json::from_slice::<Value>(&fs::read(dir.path().join(name)).expect("file"))
            .expect("frame")
    };
    let mut expected = json!({"model":"choice","modelProvider":"work","serviceTier":"priority","baseInstructions":"rules"});
    assert_eq!(read("thread-1")["params"], expected);
    expected["threadId"] = json!("shared");
    expected["excludeTurns"] = json!(true);
    assert_eq!(read("thread-2")["method"], "thread/resume");
    assert_eq!(read("thread-2")["params"], expected);
    let replacement =
        Selection::new("next".into(), Some("work".into()), Options::default()).unwrap();
    let third = finish(
        second
            .continuation
            .unwrap()
            .codex_model(replacement)
            .unwrap()
            .run("three")
            .unwrap(),
    );
    assert_eq!(third.outcome, Outcome::Completed);
    assert_eq!(read("thread-3")["params"]["model"], "next");
    assert_eq!(read("thread-3")["params"]["threadId"], "shared");
    assert!(read("turn-3")["params"].get("effort").is_none());
    let first_turn = read("turn-1");
    assert_eq!(first_turn["params"]["serviceTierForTurn"], "default");
    let second_turn = read("turn-2");
    assert!(second_turn["params"].get("serviceTierForTurn").is_none());
    for (turn, prompt) in [(first_turn, "one"), (second_turn, "two")] {
        assert_eq!(turn["params"]["effort"], "high");
        assert_eq!(
            turn["params"]["input"],
            json!([{"type":"text","text":prompt,"text_elements":[]}])
        );
    }
    assert_reaped(dir.path());
}

#[test]
fn codex_async_question_answers_use_the_active_turn_then_a_fresh_resumed_turn() {
    use canonic_agent_kit::relay::Delivery;
    let (dir, agent) = agent(
        Provider::Codex,
        r#"
read -r init
echo '{"id":1,"result":{}}'
read -r ready
read -r thread
echo '{"id":2,"result":{"thread":{"id":"shared"}}}'
read -r turn
echo '{"id":3,"result":{"turn":{"id":"active"}}}'
if [ -f steer ]; then
    printf '%s' "$thread" > resume
    printf '%s' "$turn" > follow
else
    for name in live late decline; do
        printf '{"method":"item/completed","params":{"threadId":"shared","turnId":"active","item":{"type":"agentMessage","id":"%s","text":"Question","delivery":"async","questions":[{"title":"Which?"}]}}}\n' "$name"
    done
    read -r reply
    printf '%s' "$reply" > steer
fi
echo '{"method":"turn/completed","params":{"threadId":"shared","turn":{"id":"active","status":"completed"}}}'
"#,
    );
    let mut run = agent.run("work").unwrap();
    let start = Instant::now();
    while run.turn().async_questions().len() < 3 {
        assert!(start.elapsed() < LIMIT);
        assert!(run.poll(Duration::from_millis(100)).unwrap().is_none());
    }
    assert!(run.questions().is_none());
    let keys = run
        .turn()
        .async_questions()
        .iter()
        .map(|m| m.key().to_owned())
        .collect::<Vec<_>>();
    assert!(run.dismiss_question(&keys[2]));
    assert!(run.steer_question(&keys[0], "active answer").unwrap());
    assert!(!run.steer_question(&keys[0], "duplicate").unwrap());
    let done = finish(run);
    assert_eq!(done.outcome, Outcome::Completed);
    assert_eq!(done.text, "");
    let mut next = done.continuation.unwrap();
    assert_eq!(next.async_questions()[0].delivery(), Delivery::Unconfirmed);
    assert!(!next.dismiss_question(&keys[0]));
    assert_eq!(next.async_questions()[2].delivery(), Delivery::Dismissed);
    let result = finish(next.answer_question(&keys[1], "late answer").unwrap());
    assert_eq!(result.outcome, Outcome::Completed);
    assert!(matches!(result.continuation.unwrap().async_questions(), []));
    let read = |name: &str| {
        serde_json::from_slice::<Value>(&fs::read(dir.path().join(name)).unwrap()).unwrap()
    };
    let steer = read("steer");
    assert_eq!(steer["method"], "turn/steer");
    assert_eq!(steer["params"]["expectedTurnId"], "active");
    assert_eq!(steer["params"]["input"][0]["text"], "active answer");
    assert_eq!(read("resume")["method"], "thread/resume");
    assert_eq!(read("resume")["params"]["threadId"], "shared");
    assert_eq!(read("follow")["method"], "turn/start");
    assert_eq!(
        read("follow")["params"]["input"],
        json!([{"type":"text","text":"late answer","text_elements":[]}])
    );
    assert_reaped(dir.path());
}

#[test]
fn codex_workspace_binds_permissions_to_thread_and_skills_to_one_turn() {
    use canonic_agent_kit::codex::{
        accounts::{Client, Event as Native, Reply},
        history::Injection,
        workspace::{Access, Approval, Controls, Reviewer, Sandbox},
    };
    let (dir, agent) = agent(
        Provider::Codex,
        r#"
read -r init
echo '{"id":1,"result":{}}'
read -r ready
read -r thread
if [ -f thread-1 ]; then n=2; else n=1; fi
printf '%s' "$thread" > "thread-$n"
echo '{"id":2,"result":{"thread":{"id":"shared"}}}'
if [ "$n" = 1 ]; then
    read -r batch
    printf '%s' "$batch" > "history"
    echo '{"id":6,"result":{}}'
fi
read -r turn
printf '%s' "$turn" > "turn-$n"
echo '{"id":3,"result":{"turn":{"id":"turn"}}}'
echo '{"method":"turn/completed","params":{"threadId":"shared","turn":{"id":"turn","status":"completed"}}}'
"#,
    );
    let select = |cwd: &str| {
        let mut client = Client::attached().unwrap();
        let frame = client.skills(cwd, false).unwrap();
        let skill =
            json!({"name":"acme","path":"plugin","enabled":true,"description":"do not insert"});
        let result = json!({"data":[{"cwd":cwd,"skills":[skill]}]});
        let Native::Reply {
            result: Reply::Skills(skills),
            ..
        } = client
            .receive(json!({"id":frame["id"],"result":result}))
            .unwrap()
        else {
            panic!("no skills")
        };
        Controls::new(Access {
            sandbox: Some(Sandbox::WorkspaceWrite),
            approval_policy: Some(Approval::OnRequest),
            approvals_reviewer: Some(Reviewer::User),
        })
        .with_skill(&skills, 0)
        .unwrap()
        .with_history(
            Injection::native(
                vec![json!({"type":"message","role":"user",
            "content":[{"type":"input_text","text":"approved history"}]})],
                512,
            )
            .unwrap(),
        )
        .unwrap()
    };
    assert!(agent.clone().codex_workspace(select("/other")).is_err());
    let root = dir.path().canonicalize().unwrap();
    let agent = agent
        .codex_workspace(select(root.to_str().unwrap()))
        .unwrap();
    assert!(agent.start().is_err());
    assert!(!root.join("child.pid").exists());
    let mut initial = agent.run("first").unwrap();
    let first = wait_result(&mut initial);
    assert_eq!(
        initial.turn().history_import(),
        Some(canonic_agent_kit::relay::HistoryImport::Confirmed { items: 1 })
    );
    let mut resumed = first.continuation.unwrap().run("next").unwrap();
    let follow = wait_result(&mut resumed);
    assert_eq!(resumed.turn().history_import(), None);
    assert_eq!(follow.outcome, Outcome::Completed);
    let params = |name: &str| {
        serde_json::from_slice::<Value>(&fs::read(root.join(name)).unwrap()).unwrap()["params"]
            .take()
    };
    let mut access = json!({"sandbox":"workspace-write","approvalPolicy":"on-request","approvalsReviewer":"user"});
    let batch = params("history");
    assert_eq!(batch["threadId"], "shared");
    assert_eq!(batch["items"][0]["content"][0]["text"], "approved history");
    assert_eq!(params("thread-1"), access);
    access["threadId"] = json!("shared");
    access["excludeTurns"] = json!(true);
    assert_eq!(params("thread-2"), access);
    assert_eq!(
        params("turn-1")["input"],
        json!([
            {"type":"text","text":"first","text_elements":[]},
            {"type":"skill","name":"acme","path":"plugin"}
        ])
    );
    assert_eq!(
        params("turn-2")["input"],
        json!([{"type":"text","text":"next","text_elements":[]}])
    );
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
fn acp_setup_is_native_preserved_on_load_and_replaceable_per_continuation() {
    use canonic_agent_kit::acp::{Instructions, Setup};
    let (dir, agent) = agent(
        Provider::Gemini,
        r#"
read -r init
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"sessionCapabilities":{"systemPrompt":{}}}}}'
read -r open
echo "$open" >> opened
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"acme"}}'
read -r user
echo "$user" >> prompts
echo '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}'
"#,
    );
    let mut setup = Setup::default();
    setup
        .servers
        .push(json!({"name":"acme","command":"acme","args":["with space"],"env":[]}));
    setup.instructions(Some(Instructions::Append("host text")));
    let agent = agent.acp_setup(setup.clone()).unwrap();
    assert!(agent.start().is_err());
    assert!(!dir.path().join("child.pid").exists());
    let first = finish(agent.run("first").unwrap());
    let second = finish(first.continuation.unwrap().run("second").unwrap());
    let third = finish(
        second
            .continuation
            .unwrap()
            .acp_setup(Setup::default())
            .unwrap()
            .run("third")
            .unwrap(),
    );
    assert_eq!(third.outcome, Outcome::Completed);
    let records = |name: &str| {
        fs::read_to_string(dir.path().join(name))
            .expect("records")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("native frame"))
            .collect::<Vec<_>>()
    };
    let opened = records("opened");
    assert_eq!(opened.len(), 3);
    assert_eq!(opened[0]["method"], "session/new");
    for open in &opened[1..] {
        assert_eq!(open["method"], "session/load");
        assert_eq!(open["params"]["sessionId"], "acme");
    }
    for open in &opened[..2] {
        assert_eq!(open["params"]["mcpServers"], json!(setup.servers));
        assert_eq!(
            open["params"]["systemPrompt"],
            json!({"mode":"append","content":[{"type":"text","text":"host text"}]})
        );
    }
    assert_eq!(opened[2]["params"]["mcpServers"], json!([]));
    assert!(opened[2]["params"].get("systemPrompt").is_none());
    let prompts = records("prompts");
    assert_eq!(prompts.len(), 3);
    for (frame, text) in prompts.iter().zip(["first", "second", "third"]) {
        assert_eq!(
            frame["params"]["prompt"],
            json!([{"type":"text","text":text}])
        );
    }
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
    let idle = terminal.window().page(None, 1024).unwrap();
    assert!(idle.text.contains("Acme controlling tty"));
    let cursor = idle.next.unwrap();
    assert!(!terminal.interrupt().unwrap());
    terminal.message("Review").unwrap();
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Attention { .. })
    ));
    assert_eq!(terminal.message("Continue").unwrap_err().code, "agent_busy");
    let update = terminal.window().page(Some(cursor), 1024).unwrap();
    assert!(update.text.contains("state=blocked"));
    assert!(!update.text.contains("state=idle"));
    assert!(terminal.interrupt().is_err());
    terminal.stop();
    assert_reaped(dir.path());
}

#[test]
fn terminal_window_keeps_the_final_page_after_a_natural_exit() {
    let (dir, agent) = agent(Provider::Codex, "printf 'finished' > /dev/tty");
    let mut terminal = agent.start().unwrap();
    assert_eq!(terminal.wait(LIMIT).unwrap_err().code, "agent_closed");
    let last = terminal.window().page(None, 1024).unwrap();
    assert_eq!(last.text, "finished");
    assert!(last.next.is_none());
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
fn a_terminal_that_redraws_only_changed_cells_shows_its_turn_and_prompt() {
    use canonic_agent_kit::terminal::{ScreenWatch, Transition};

    // As Claude Code 2.1.358 draws a turn in auto mode: the mode line and the
    // rules appear once, and each update draws only what differs.
    let (dir, agent) = agent(
        Provider::Claude,
        r"
stty raw -echo
printf '\033[?1049h\033[2J\033[H\r\n──────────\r\n❯ \r\n──────────\r\n  ⏵⏵ auto mode on (shift+tab to cycle)\033[3;3H'
dd bs=1 count=19 >/dev/null 2>&1
printf '\033[H\r✽ Elucidating…\r\033[2B❯ \033[3;3H'
while [ ! -e finish ]; do sleep 0.05; done
printf '\033[H\r✻ Baked for 7s · done 2:28 PM\r\033[2B❯ \033[24;1H\033[3;3H'
printf '\033[H\r\033[2B❯ \033[7mr\033[0;2mun the tests\033[0m\033[3;3H'
while [ ! -e ask ]; do sleep 0.05; done
printf '\033[H\r\033[2B  Bash command\033[K\r\n  Do you want to proceed?\033[K\r\n  ❯ 1. Yes\033[K\r\n  Esc to cancel\033[K'
while :; do
  printf '\033[H\r⏺ Bash\033[K'; sleep 0.2
  printf '\033[H\r  Bash\033[K'; sleep 0.2
done
",
    );
    let mut terminal = agent.start().unwrap();
    let mut watch = ScreenWatch::default();
    assert!(matches!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Idle { .. })
    ));
    terminal.message("Review").unwrap();
    let start = Instant::now();
    while terminal.poll().unwrap() != Some(Screen::Working) {
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(terminal.observe(&mut watch).unwrap(), [] as [Transition; 0]);
    fs::write(dir.path().join("finish"), "").unwrap();
    // A suggested next message in the input box is not a draft.
    assert_eq!(
        terminal.wait(LIMIT).unwrap(),
        Some(Screen::Idle { interrupted: false })
    );
    assert_eq!(
        terminal.observe(&mut watch).unwrap(),
        [Transition::TurnSettled { interrupted: false }]
    );
    fs::write(dir.path().join("ask"), "").unwrap();
    let start = Instant::now();
    while !matches!(terminal.poll().unwrap(), Some(Screen::Attention { .. })) {
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(10));
    }
    // The tool call blinks above the dialog for as long as it is open.
    assert!(matches!(
        terminal.observe(&mut watch).unwrap().as_slice(),
        [Transition::NeedsInput { kind: "approval", id: None, excerpt }]
            if excerpt.contains("Do you want to proceed?")
    ));
    assert_eq!(terminal.message("Continue").unwrap_err().code, "agent_busy");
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
