use super::*;
use canonic_agent_kit::opencode::approval::Durable;

#[path = "broker.rs"]
mod broker;

fn rules() -> Settings {
    Settings::with_builtin_roles([layer(
        Source::Global,
        &json!({"permissions":[{"action":"shell","resource":"*","effect":"ask"}]}),
    )])
    .expect("valid shell review policy")
}

fn read(session: &str) -> Request<'_> {
    Request {
        session,
        agent: "build",
        checks: vec![Check {
            action: "shell",
            resource: Resource::Literal("git status --short"),
            remember: Some("git status *"),
        }],
    }
}

fn ticket(review: Review) -> Ticket {
    let Review::Ask(value) = review else {
        panic!("missing review")
    };
    value
}

#[test]
fn rejection_feedback_follows_only_the_selected_request() {
    let settings = rules();
    let ctx = context(&settings);
    let mut queue = Queue::open("project", Grants::new("project").unwrap()).unwrap();
    let one = ask(&mut queue, &ctx, "one");
    let sibling = ask(&mut queue, &ctx, "one");
    let two = ask(&mut queue, &ctx, "two");
    let rejection = queue.reject(&one, Some("Use the summary")).unwrap();
    assert_eq!(rejection.settlement.effect, Effect::Deny);
    assert_eq!(rejection.settlement.settled.len(), 2);
    assert_eq!(rejection.feedback(&one), Some("Use the summary"));
    assert!(rejection.feedback(&sibling).is_none());
    assert!(rejection.feedback(&two).is_none());
    assert!(queue.reject(&one, None).is_err());
    assert!(queue.withdraw(&two));
}

#[test]
fn saved_decision_is_visible_to_an_independent_process() {
    const RECORD: &str = "AGENT_KIT_TEST_GRANTS_DIR";
    let settings = rules();
    let ctx = context(&settings);
    if let Some(dir) = std::env::var_os(RECORD) {
        let mut reopened = Durable::open(std::path::Path::new(&dir), "one").unwrap();
        assert!(matches!(
            reopened.review(&ctx, read("child")).unwrap(),
            Review::Allow
        ));
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("approvals");
    let mut store = Durable::open(&root, "one").unwrap();
    let review = ticket(store.review(&ctx, read("parent")).unwrap());
    store.reply(&ctx, &review, Choice::Always).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env(RECORD, &root)
        .args([
            "--exact",
            "approval::saved_decision_is_visible_to_an_independent_process",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

#[test]
fn concurrent_grants_merge_without_regranting_a_reviewed_pattern() {
    let settings = rules();
    let ctx = context(&settings);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("approvals");
    let mut a = Durable::open(&root, "one").unwrap();
    let mut b = Durable::open(&root, "one").unwrap();
    let mut c = Durable::open(&root, "two").unwrap();
    let mut group = read("beta");
    group.checks[0].remember = None;
    group.checks.push(Check {
        action: "shell",
        resource: Resource::Literal("git log"),
        remember: Some("git log *"),
    });
    let batch = ticket(b.review(&ctx, group).unwrap());
    let first = ticket(a.review(&ctx, read("alpha")).unwrap());
    a.reply(&ctx, &first, Choice::Always).unwrap();
    b.reply(&ctx, &batch, Choice::Always).unwrap();
    assert_eq!(a.grants().unwrap().iter().count(), 2);
    assert!(matches!(
        c.review(&ctx, read("third")).unwrap(),
        Review::Ask(_)
    ));
    assert!(a.revoke("shell", "git status *").unwrap());
    assert!(!a.revoke("shell", "git status *").unwrap());
    assert_eq!(b.grants().unwrap().iter().count(), 1);
    assert!(matches!(
        b.review(&ctx, read("beta")).unwrap(),
        Review::Ask(_)
    ));
}

#[test]
fn damaged_state_blocks_dispatch_but_cannot_prevent_rejection() {
    let settings = rules();
    let ctx = context(&settings);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("approvals");
    let mut a = Durable::open(&root, "one").unwrap();
    let pending = ticket(a.review(&ctx, read("alpha")).unwrap());
    let first = ticket(a.review(&ctx, read("beta")).unwrap());
    a.reply(&ctx, &first, Choice::Always).unwrap();
    let path = std::fs::read_dir(&root)
        .unwrap()
        .map(|item| item.unwrap().path())
        .find(|path| path.is_file())
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    std::fs::write(&path, "broken").unwrap();
    assert!(a.review(&ctx, read("later")).is_err());
    assert!(a.reply(&ctx, &pending, Choice::Once).is_err());
    assert!(a.pending(&pending).is_some());
    assert_eq!(
        a.reject(&pending, None).unwrap().settlement.effect,
        Effect::Deny
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "broken");
}
