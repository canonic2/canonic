//! Offline restart and recovery against a real, signed-out app-server.
//! The only thread operations allowed here target the temporary profile.
use super::{
    Reply, Value, account_reply, accounts::Process, codex_command, json, limits, runtime,
    signed_out_with,
};
use canonic_agent_kit::{
    codex::{
        history::Injection,
        threads::{Action, Call, Plan, Success},
    },
    dispatch::history::{
        Format, Limits,
        scan::{Discovery, discover},
    },
};
use std::path::Path;

async fn connect(root: &Path) -> Process {
    signed_out_with(codex_command(root), Some(json!({"experimentalApi":true}))).await
}

async fn request(process: &mut Process, action: Action, fields: Value) -> Value {
    let call = Call::new(action, fields.clone()).expect("thread call");
    let report = process
        .run_thread(
            Plan::single(call),
            |next| next.action() == action && next.params() == &fields,
            |_| {},
        )
        .await
        .expect("thread transport");
    let Success::Native {
        action: delivered,
        body,
    } = report.result.expect("native response")
    else {
        panic!("expected a native response to {action:?}");
    };
    assert_eq!(delivered, action);
    body
}

async fn start(process: &mut Process, root: &Path) -> String {
    let body = request(
        process,
        Action::Start,
        json!({
            "cwd":root, "historyMode":"paginated", "ephemeral":false,
            "approvalPolicy":"never", "sandbox":"read-only"
        }),
    )
    .await;
    assert_eq!(body["thread"]["turns"], json!([]));
    let id = body["thread"]["id"].as_str().expect("thread ID").to_owned();
    let loaded = request(process, Action::Loaded, json!({})).await;
    assert_eq!(loaded["data"], json!([id]));
    id
}

async fn archive(process: &mut Process, id: &str) {
    archive_with(process, id, Plan::archive_once(id).expect("archive plan")).await;
}

async fn archive_with(process: &mut Process, id: &str, plan: Plan) {
    let report = process
        .run_thread(
            plan,
            |call| match call.action() {
                Action::List => {
                    call.params()["archived"] == true
                        && call.params()["includedThreadIds"] == json!([id])
                }
                Action::Archive => call.thread() == Some(id),
                _ => false,
            },
            |_| {},
        )
        .await
        .expect("archive");
    assert!(matches!(
        report.result.expect("archive acknowledgement"),
        Success::Native {
            action: Action::Archive,
            ..
        }
    ));
    let cached = process
        .run_thread(
            Plan::archive_once(id).expect("same plan"),
            |_| panic!("repeated write after acknowledgement"),
            |_| {},
        )
        .await
        .expect("cached");
    assert!(matches!(cached.result, Ok(Success::AlreadyArchived)));
}

#[test]
#[ignore = "Requires a selected standalone Codex app-server and host sandbox access"]
fn offline_codex_release_archives_only_on_the_receiving_instance() {
    use canonic_agent_kit::dispatch::{
        Binding,
        runs::roster::{
            Roster,
            release::{Loaded, Mode, Owner, Use},
        },
    };
    let profiles = tempfile::tempdir().expect("profiles");
    let base = profiles.path().canonicalize().expect("profile path");
    let origin = base.join("sender");
    let destination = base.join("receiver");
    std::fs::create_dir(&origin).unwrap();
    std::fs::create_dir(&destination).unwrap();
    runtime().block_on(async {
        let mut sender = connect(&origin).await;
        let source = start(&mut sender, &origin).await;
        let mut receiver = connect(&destination).await;
        let child = start(&mut receiver, &destination).await;
        assert_ne!(source, child);
        let binding = Binding {
            agent: "codex".into(),
            environment: "receiver".into(),
            workspace: "temporary".into(),
            account: "offline".into(),
        };
        let other = Binding {
            environment: "sender".into(),
            ..binding.clone()
        };
        let roster = Roster::new(binding.clone(), 1).unwrap();
        let live = Loaded {
            binding: &binding,
            session: 1,
            native: &child,
            generation: 1,
        };
        let wrong = Loaded {
            binding: &other,
            native: &source,
            ..live
        };
        let owner = Owner::Linked {
            sender: &other.environment,
        };
        assert!(
            roster
                .release(live, wrong, &[], owner, Use::Idle, Mode::Idle)
                .is_err()
        );
        let release = roster
            .release(live, live, &[], owner, Use::Idle, Mode::Idle)
            .unwrap();
        archive_with(&mut receiver, &child, release.codex().unwrap().unwrap()).await;
        assert!(receiver.shutdown(limits()).await.unwrap().success());
        let loaded = request(&mut sender, Action::Loaded, json!({})).await;
        assert_eq!(loaded["data"], json!([source]));
        assert!(sender.shutdown(limits()).await.unwrap().success());

        let mut reopened = connect(&destination).await;
        let report = reopened
            .run_thread(
                Plan::archive_once(&child).unwrap(),
                |call| {
                    call.action() == Action::List
                        && call.params()["includedThreadIds"] == json!([child])
                },
                |_| {},
            )
            .await
            .unwrap();
        assert!(matches!(report.result, Ok(Success::AlreadyArchived)));
        assert!(reopened.shutdown(limits()).await.unwrap().success());
        println!("Receiver archive persisted across restart. The sender remained loaded.");
    });
}

#[test]
#[ignore = "Requires a selected standalone Codex app-server and host sandbox access"]
fn installed_codex_restart_resumes_only_the_authorized_archive() {
    let temp = tempfile::tempdir().expect("profile");
    let root = temp.path().canonicalize().expect("profile path");
    runtime().block_on(async {
        let mut process = connect(&root).await;
        let id = start(&mut process, &root).await;
        archive(&mut process, &id).await;
        assert!(process.shutdown(limits()).await.expect("stop").success());

        let mut process = connect(&root).await;
        let archived = request(
            &mut process,
            Action::Read,
            json!({"threadId":id, "includeTurns":true}),
        )
        .await;
        assert_eq!(archived["thread"]["turns"], json!([]));
        assert_eq!(archived["thread"]["status"]["type"], "notLoaded");
        let mut looked_up = false;
        let report = process
            .run_thread(
                Plan::archive_once(&id).expect("archive query"),
                |call| {
                    looked_up = call.action() == Action::List
                        && call.params()["includedThreadIds"] == json!([id]);
                    looked_up
                },
                |_| {},
            )
            .await
            .expect("index lookup");
        assert!(looked_up && matches!(report.result, Ok(Success::AlreadyArchived)));
        let options = json!({"cwd":root,"approvalPolicy":"never","sandbox":"read-only"});
        let mut approved = Vec::new();
        let report = process
            .run_thread(
                Plan::resume(&id, options.clone()).expect("resume"),
                |call| {
                    if call.thread() != Some(id.as_str()) {
                        return false;
                    }
                    approved.push(call.action());
                    match call.action() {
                        Action::Resume => {
                            call.params()["cwd"] == options["cwd"]
                                && call.params()["sandbox"] == options["sandbox"]
                                && call.params()["approvalPolicy"] == options["approvalPolicy"]
                        }
                        Action::Unarchive => true,
                        _ => false,
                    }
                },
                |_| {},
            )
            .await
            .expect("reopen");
        assert!(matches!(
            report.result.expect("resumed"),
            Success::Native {
                action: Action::Resume,
                ..
            }
        ));
        assert_eq!(report.unarchived.as_deref(), Some(id.as_str()));
        assert_eq!(
            approved,
            [Action::Resume, Action::Unarchive, Action::Resume]
        );
        let loaded = request(&mut process, Action::Loaded, json!({})).await;
        assert_eq!(loaded["data"], json!([id]));
        assert!(process.shutdown(limits()).await.expect("stop").success());
    });
}

#[test]
#[ignore = "Requires a selected standalone Codex app-server and host sandbox access"]
fn installed_codex_restart_preserves_context_and_injected_history() {
    use canonic_agent_kit::dispatch::{Role, history::codex_request_text};
    let temp = tempfile::tempdir().expect("profile");
    let root = temp.path().canonicalize().expect("profile path");
    runtime().block_on(async {
        let mut process = connect(&root).await;
        let id = start(&mut process, &root).await;
        let history = Injection::native(vec![
            json!({"type":"message","role":"user","content":[{"type":"input_text","text":"Acme request"}]}),
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"Acme response"}]}),
        ], 1024).expect("history");
        process.send(|client| client.inject_history(&id, history)).await.expect("inject");
        assert!(matches!(account_reply(&mut process).await, Reply::Injected));
        archive(&mut process, &id).await;
        assert!(process.shutdown(limits()).await.expect("stop").success());

        let files = discover(&root.join("archived_sessions"), Format::Codex, "offline", Discovery::default()).expect("archived rollouts");
        assert_eq!(files.candidates.len(), 1);
        let imported = files.candidates[0].read(Limits::default()).expect("read actual rollout");
        assert_eq!(imported.session, id);
        assert_eq!(imported.cwd.as_deref(), Some(root.as_path()));
        assert_eq!(imported.omitted, 0);
        let [context, request, response] = imported.messages.as_slice() else {
            panic!("expected setup followed by two supplied messages");
        };
        assert!(context.role == Role::User);
        assert!(context.text.starts_with("<environment_context>"));
        assert!(context.text.ends_with("</environment_context>"));
        assert!(codex_request_text(&context.text).is_none());
        assert!(request.role == Role::User && request.text == "Acme request");
        assert!(response.role == Role::Assistant && response.text == "Acme response");
        assert!(imported.title.as_deref() == Some("Acme request"));
    });
}
