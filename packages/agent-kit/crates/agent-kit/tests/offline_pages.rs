#![cfg(feature = "workflow-sqlite")]

use canonic_agent_kit::dispatch::{
    Binding,
    journal::offline::{Action, Cache, Cursor, Load, Page, View},
    workflow::{Store, shared::Shared},
};
use serde_json::json;

fn open(root: &tempfile::TempDir) -> Shared {
    Store::new(root.path().canonicalize().expect("private root"))
        .expect("store")
        .shared()
        .expect("connection")
}

fn account(name: &str) -> Binding {
    Binding {
        environment: "remote".into(),
        workspace: "work".into(),
        agent: "instance".into(),
        account: name.into(),
    }
}

fn cache(db: &mut Shared) -> Cache {
    Cache::open(db, &account("one"), "worker", 1024).expect("resume cache")
}

fn page(sequence: u64, log: Option<&str>, status: &str) -> Page {
    Page {
        thread: "worker".into(),
        cursor: Cursor {
            sequence,
            event_log: log.map(str::to_owned),
        },
        projection: json!({"status":status}),
        history: json!({"hasMoreHistory":true, "historyCursor":"next","historyGapCursor":"omitted"}),
    }
}

fn load(scope: &mut Cache) -> Load {
    let Action::Fetch(permit) = scope.background(true) else {
        panic!("expected a bounded read");
    };
    permit
}

fn save(scope: &mut Cache, db: &mut Shared, latest: Page) {
    scope.set_view(View::Saving);
    scope.save(db, latest).expect("save page");
}

fn status(scope: &Cache) -> &str {
    scope.retained().expect("page").projection["status"]
        .as_str()
        .expect("status")
}

#[test]
fn completion_during_close_waits_then_moves_both_copies_to_the_committed_page() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir);
    let mut tab = cache(&mut db);
    tab.set_view(View::Reading);
    assert!(matches!(tab.background(true), Action::Skip));
    tab.set_view(View::Saving);
    assert!(matches!(tab.background(true), Action::WaitForSave));
    tab.save(&mut db, page(5, Some("log"), "compacting"))
        .unwrap();
    assert!(matches!(tab.background(false), Action::Skip));
    let permit = load(&mut tab);
    assert!(matches!(tab.background(true), Action::Skip));
    tab.finish(&mut db, permit, page(7, Some("log"), "done"))
        .unwrap();
    assert_eq!(status(&tab), "done");
    drop(db);
    let restored = cache(&mut open(&dir));
    assert_eq!(status(&restored), "done");
    let saved = restored.retained().unwrap();
    assert_eq!(saved.cursor.sequence, 7);
    assert_eq!(saved.cursor.event_log.as_deref(), Some("log"));
    assert_eq!(saved.history["historyGapCursor"], "omitted");
}

#[test]
fn a_competing_writer_wins_even_if_the_late_response_arrives_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir);
    let mut tab = cache(&mut db);
    save(&mut tab, &mut db, page(2, None, "old"));
    let permit = load(&mut tab);
    let mut peer = open(&dir);
    save(
        &mut cache(&mut peer),
        &mut peer,
        page(9, Some("log"), "completed elsewhere"),
    );
    tab.finish(&mut db, permit, page(7, Some("log"), "stale"))
        .unwrap();
    assert_eq!(status(&tab), "completed elsewhere");
    save(&mut tab, &mut db, page(9, Some("log"), "same sequence"));
    assert_eq!(status(&tab), "completed elsewhere");
    assert_eq!(status(&cache(&mut peer)), "completed elsewhere");
}

#[test]
fn a_log_reset_can_lower_the_sequence_and_an_old_client_cannot_roll_it_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir);
    let mut tab = cache(&mut db);
    save(&mut tab, &mut db, page(90, Some("before"), "old"));
    let mut late = cache(&mut db);
    let pending = load(&mut late);
    save(&mut tab, &mut db, page(1, Some("after"), "restored"));
    late.finish(&mut db, pending, page(92, Some("before"), "late"))
        .unwrap();
    assert_eq!(status(&late), "restored");
    save(&mut late, &mut db, page(99, None, "legacy"));
    assert_eq!(status(&cache(&mut db)), "restored");
    let mut legacy = Cache::open(&mut db, &account("two"), "worker", 1024).unwrap();
    assert!(legacy.retained().is_none());
    save(&mut legacy, &mut db, page(80, None, "legacy"));
    save(&mut legacy, &mut db, page(70, Some("older"), "regression"));
    assert_eq!(status(&legacy), "legacy");
}

#[test]
fn a_returning_reader_and_cancellation_retire_fetches_without_losing_older_turns() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir);
    let mut tab = cache(&mut db);
    save(&mut tab, &mut db, page(1, None, "queued"));
    drop(load(&mut tab));
    let old = load(&mut tab);
    tab.set_view(View::Reading);
    tab.set_view(View::Expanded);
    let current = load(&mut tab);
    assert!(tab.finish(&mut db, old, page(3, None, "late")).is_err());
    tab.finish(&mut db, current, page(2, None, "done")).unwrap();
    assert!(tab.retained().is_none());
    assert_eq!(status(&cache(&mut db)), "done");
    tab.set_view(View::Closed);
    assert_eq!(status(&tab), "done");
}

#[test]
fn deletion_and_recreation_prevent_late_saves_and_old_deletions() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir);
    let mut tab = cache(&mut db);
    save(&mut tab, &mut db, page(1, None, "queued"));
    let old = cache(&mut db);
    let pending = load(&mut tab);
    cache(&mut db).delete(&mut db).unwrap();
    let mut reopened = cache(&mut db);
    assert!(reopened.retained().is_none());
    save(&mut reopened, &mut db, page(1, None, "replacement"));
    assert!(
        tab.finish(&mut db, pending, page(2, None, "deleted"))
            .is_err()
    );
    assert!(tab.retained().is_none());
    assert!(matches!(tab.background(true), Action::Skip));
    assert!(old.delete(&mut db).is_err());
    assert_eq!(status(&cache(&mut db)), "replacement");
}

#[test]
fn oversized_foreign_and_failed_writes_cannot_advance_the_resume_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(&dir);
    let mut peer = open(&dir);
    let mut tab = cache(&mut db);
    save(&mut tab, &mut db, page(1, None, "saved"));
    let mut other = page(2, None, "foreign");
    other.thread = "other".into();
    for rejected in [other, page(3, None, &"x".repeat(1100))] {
        let permit = load(&mut tab);
        assert!(tab.finish(&mut db, permit, rejected).is_err());
        assert_eq!(status(&tab), "saved");
    }
    let permit = load(&mut tab);
    peer.transaction(|_| {
        assert!(
            tab.finish(&mut db, permit, page(4, None, "blocked"))
                .is_err()
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(status(&tab), "saved");
    assert_eq!(status(&cache(&mut db)), "saved");
    let retry = load(&mut tab);
    tab.finish(&mut db, retry, page(4, None, "recovered"))
        .unwrap();
    assert_eq!(status(&tab), "recovered");
}
