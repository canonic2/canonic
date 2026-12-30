//! Portable context never transfers native session authority.
#![cfg(feature = "relay")]
use canonic_agent_kit::dispatch::{Binding, Draft, Entry, Role, Thread};
use serde_json::json;

#[path = "dispatch/archive.rs"]
mod archive;
#[path = "dispatch/claude.rs"]
mod claude;
#[path = "dispatch/guest.rs"]
mod guest;
#[path = "dispatch/interrupt.rs"]
mod interrupt;
#[path = "dispatch/queue.rs"]
mod queue;
#[path = "dispatch/routing.rs"]
mod routing;

fn target(agent: &str) -> Binding {
    Binding {
        agent: agent.into(),
        workspace: "one".into(),
        environment: "host".into(),
        account: "account".into(),
    }
}

#[test]
fn t3_keeps_prompts_off_the_command_line_and_exposes_waiting_for_input() {
    use canonic_agent_kit::dispatch::t3::{Action, Selection, Wait};
    let project = std::env::current_dir().unwrap();
    let start = Action::Start {
        project: &project,
        worktree: Some("main"),
        prompt: "--fresh private text",
        wait: true,
        selection: Selection {
            provider: Some("acme"),
            model: Some("model"),
            options: &[("effort", "one two")],
        },
    }
    .prepare()
    .unwrap();
    assert_eq!(start.stdin, Some("--fresh private text"));
    assert!(
        !start
            .argv
            .iter()
            .any(|arg| arg.to_string_lossy().contains("private"))
    );
    assert!(start.argv.iter().any(|arg| arg == "effort=one two"));
    assert_eq!(Wait::from_exit(Some(2)), Wait::NeedsInput);
    assert!(Action::Show("--wait").prepare().is_err());
    let follow = Action::Send {
        thread: "id",
        prompt: "again",
        wait: false,
        fresh: true,
    }
    .prepare()
    .unwrap();
    assert_eq!(
        follow.argv,
        ["thread", "send", "id", "-", "--fresh", "--json"]
    );
}

#[test]
fn t3_start_keeps_local_placement_and_title_generation_explicit() {
    use canonic_agent_kit::dispatch::t3::{Action, Selection, Title};
    let project = std::env::current_dir().unwrap();
    let start = |worktree| Action::Start {
        project: &project,
        worktree,
        prompt: "private",
        wait: false,
        selection: Selection::default(),
    };
    let local = start(None)
        .prepare_start(true, Title::Set("A title"))
        .unwrap();
    assert_eq!(local.stdin, Some("private"));
    assert_eq!(local.argv[4..], ["--json", "--local", "--title", "A title"]);
    let branch = start(Some("main"));
    assert!(branch.prepare_start(true, Title::Default).is_err());
    assert!(branch.prepare_start(false, Title::Set("--wait")).is_err());
    assert_eq!(
        branch.prepare_start(false, Title::Generate).unwrap().argv[4..],
        ["--worktree", "main", "--json", "--generate-title"]
    );
    assert!(Action::List.prepare_start(false, Title::Default).is_err());
}

fn draft(text: &str) -> Draft {
    Draft {
        text: text.into(),
        attachments: vec![json!({"private":"attachment"})],
    }
}

#[test]
fn queued_turns_bind_reuse_and_reject_late_events() {
    let mut thread = Thread::default();
    thread.queue().extend([
        draft("first"),
        draft("second"),
        draft("third"),
        draft("fourth"),
    ]);
    let first = thread.begin(target("acme"), false).unwrap();
    assert_eq!(first.draft.text, "first");
    assert!(thread.begin(target("acme"), false).is_err());
    assert!(thread.rewind(0).is_err());
    thread.queue().push_front(draft("steered"));
    thread
        .steer(first.id, |draft| {
            assert_eq!(draft.text, "steered");
            Ok(())
        })
        .unwrap();
    thread
        .record(
            first.id,
            Entry {
                role: Role::Assistant,
                text: "partial".into(),
            },
        )
        .unwrap();
    thread.finish(first.id, Some("session"), None).unwrap();
    assert_eq!(thread.history()[0].messages[1].text, "steered");
    let second = thread.begin(target("acme"), false).unwrap();
    assert_eq!(second.resume, Some("session"));
    assert_eq!(second.draft.text, "second");
    assert!(thread.finish(first.id, None, None).is_err());
    thread.finish(second.id, Some("second"), None).unwrap();
    assert!(
        thread
            .begin(
                Binding {
                    account: "other".into(),
                    ..target("acme")
                },
                false
            )
            .unwrap()
            .resume
            .is_none()
    );
    thread.finish(3, Some("other-account"), None).unwrap();
    assert!(
        thread
            .begin(target("other"), false)
            .unwrap()
            .resume
            .is_none()
    );
}

#[test]
fn delegation_cannot_expand_authority_or_outlive_the_supervised_tree() {
    use canonic_agent_kit::dispatch::Tasks;
    use std::collections::BTreeSet;
    let read = BTreeSet::from(["read".to_owned()]);
    let mut tasks = Tasks::new(target("parent"), read.clone());
    let child = tasks.delegate(0, target("child"), read.clone()).unwrap();
    let other = tasks
        .delegate(0, target("sibling"), BTreeSet::new())
        .unwrap();
    assert!(tasks.delegate(other, target("grandchild"), read).is_err());
    let sub = tasks
        .delegate(child, target("grandchild"), BTreeSet::new())
        .unwrap();
    assert!(tasks.finish(child).is_err());
    assert_eq!(tasks.stop(child).unwrap(), [sub, child]);
    assert_eq!(tasks.stop(child).unwrap(), Vec::<u64>::new());
    assert!(!tasks.get(other).unwrap().stopping());
    assert!(
        tasks
            .delegate(child, target("late"), BTreeSet::new())
            .is_err()
    );
    assert_eq!(tasks.finish(sub).unwrap(), Some(child));
    assert_eq!(tasks.finish(child).unwrap(), Some(0));
    assert_eq!(tasks.stop(0).unwrap(), [other, 0]);
    assert!(tasks.finish(child).is_err());
}

#[test]
fn forks_rewinds_and_budgeted_handoffs_keep_new_input_and_drop_native_state() {
    let mut thread = Thread::default();
    for text in ["goal", "long activity", "private", "latest"] {
        thread.queue().push_back(draft(text));
        let delivery = thread.begin(target("one"), false).unwrap();
        thread
            .finish(delivery.id, Some("session"), Some("snapshot".to_owned()))
            .unwrap();
    }
    assert!(thread.handoff(9, 10, |_| Some(0)).is_err());
    let context = thread
        .handoff(20, 10, |record| {
            let text = &record.messages[0].text;
            (text != "private").then_some(text.len())
        })
        .unwrap();
    assert_eq!(
        context.records.iter().map(|r| r.id).collect::<Vec<_>>(),
        [1, 4]
    );
    assert_eq!((context.omitted, context.remaining), (2, 0));
    let portable = serde_json::to_string(&context.records).unwrap();
    assert!(!portable.contains("private"));
    assert!(!portable.contains("snapshot"));
    assert!(!portable.contains("attachment"));
    let mut branch = thread.fork(2).unwrap();
    assert!(branch.history().iter().all(|r| r.checkpoint.is_none()));
    assert_eq!(thread.rewind(2).unwrap().len(), 2);
    branch.compact(2, Some("approved summary".into())).unwrap();
    assert_eq!(branch.history()[0].messages[0].role, Role::Summary);
    assert_eq!(thread.history()[0].checkpoint.as_deref(), Some("snapshot"));
    for item in [&mut branch, &mut thread] {
        item.queue().push_back(draft("new"));
        let delivery = item.begin(target("one"), false).unwrap();
        assert!(delivery.resume.is_none());
        assert_eq!(delivery.draft.text, "new");
    }
}
