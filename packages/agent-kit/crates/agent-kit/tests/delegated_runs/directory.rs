//! Use real independent SQLite connections, including stale readers.
use super::{BTreeSet, Decision, Phase, Runs, Source, Tasks, binding, roster::item, run};
use canonic_agent_kit::{
    Error,
    dispatch::{
        runs::roster::{
            Kind, OnClose, Roster,
            directory::{Directory, Selection},
        },
        workflow::{
            Store,
            shared::{Entries, Shared},
        },
    },
};
use serde_json::{Value, json};

fn open(root: &tempfile::TempDir) -> Shared {
    Store::new(root.path().canonicalize().expect("private root"))
        .expect("workflow store")
        .shared()
        .expect("connection")
}

fn group() -> Directory {
    Directory::new("supervisor").expect("group")
}

fn live() -> Roster {
    let mut roster = Roster::new(binding(), 42).expect("scope");
    roster
        .track(
            run(1, Source::Task(7), Phase::Terminal),
            item("build", Kind::Command, true),
        )
        .expect("job");
    roster
}

fn only_row(db: &Entries<'_>) -> Result<(String, Value), Error> {
    db.entries("agent-kit/rosters/", 1, 8192)?
        .pop()
        .ok_or_else(|| Error::invalid("missing row"))
}

#[test]
fn confirmed_close_accepts_omitted_loss_and_only_one_of_two_writers() {
    for omit in [true, false] {
        let root = tempfile::tempdir().expect("root");
        let mut writer = open(&root);
        let mut other = open(&root);
        let observed = writer
            .transaction(|db| {
                group().insert(db, &live())?;
                group().observe(db, &binding(), 42, |_| true)
            })
            .expect("observed");
        let stale = other
            .transaction(|db| {
                if omit {
                    let (key, mut row) = only_row(db)?;
                    row["roster"]["jobs"][0]
                        .as_object_mut()
                        .expect("job")
                        .remove("loss");
                    db.set(&key, &row)?;
                }
                group().observe(db, &binding(), 42, |_| true)
            })
            .expect("second observer");
        writer
            .transaction(|db| {
                observed.update(db, |roster| {
                    roster.provider_closed(|_| Ok(OnClose::Finished))
                })?;
                db.set("history", &json!("complete"))
            })
            .expect("close");
        assert!(
            other
                .transaction(|db| {
                    db.set("history", &json!("stale"))?;
                    stale.update(db, |roster| roster.provider_closed(|_| Ok(OnClose::Retain)))
                })
                .is_err()
        );
        drop((writer, other));
        open(&root)
            .transaction(|db| {
                assert_eq!(db.get::<String>("history")?.as_deref(), Some("complete"));
                assert!(group().sessions(db, Selection::Pending)?.is_empty());
                assert_eq!(group().sessions(db, Selection::All)?, BTreeSet::from([42]));
                let record = group().observe(db, &binding(), 42, |_| panic!("no live job"))?;
                let runs = [run(1, Source::Task(7), Phase::Terminal)];
                let view = Runs::observe(&runs, &record.roster().work(&runs).expect("work"))
                    .expect("runs");
                assert_eq!(view.decision(7), Some(Decision::Report(1)));
                assert!(!view.in_use(42));
                record.remove(db)?;
                assert!(group().sessions(db, Selection::All)?.is_empty());
                Ok(())
            })
            .expect("confirmed close survives restart");
    }
}

#[test]
fn a_recovered_dynamic_monitor_keeps_the_wait_across_restart_and_an_aborted_write() {
    use canonic_agent_kit::dispatch::runs::roster::{Cause, TurnItem};
    let root = tempfile::tempdir().unwrap();
    let origin = run(1, Source::Task(7), Phase::Terminal);
    let report = run(2, Source::Task(8), Phase::Terminal);
    let mut roster = Roster::new(binding(), 42).unwrap();
    roster
        .track(origin, item("native", Kind::Monitor, true))
        .unwrap();
    open(&root)
        .transaction(|db| {
            group().insert(db, &roster)?;
            db.set(
                "turn",
                &json!({"id":"tool","nativeId":"native","persistent":true}),
            )
        })
        .unwrap();
    let mut store = open(&root);
    for rollback in [true, false] {
        let result = store.transaction(|db| {
            let record = group().observe(db, &binding(), 42, |job| job.item.id == "native")?;
            let data = db.get::<Value>("turn")?.expect("saved item");
            assert_eq!(data["persistent"], true);
            let entry = item(data["id"].as_str().expect("id"), Kind::Monitor, false);
            let overlap = TurnItem {
                origin,
                item: &entry,
                native_id: data["nativeId"].as_str(),
            };
            assert!(record.roster().jobs().all(|job| job.loss.is_none()));
            record.update(db, |live| {
                live.reconcile(Cause::Restart, &[overlap], |_| Ok(OnClose::Lost(report)))
            })?;
            db.set("state", &json!("interrupted"))?;
            if rollback {
                return Err(Error::invalid("abort write"));
            }
            Ok(())
        });
        assert_eq!(result.is_err(), rollback);
    }
    drop(store);
    open(&root)
        .transaction(|db| {
            assert_eq!(db.get::<String>("state")?.as_deref(), Some("interrupted"));
            assert_eq!(
                group().sessions(db, Selection::Pending)?,
                BTreeSet::from([42])
            );
            let record = group().observe(db, &binding(), 42, |_| true)?;
            let history = [origin, report];
            let work = record.roster().work(&history).expect("jobs");
            assert_eq!(work, [super::Work::Lost(1)]);
            let runs = Runs::observe(&history, &work).expect("view");
            assert_eq!(runs.decision(7), Some(Decision::Reconcile(1)));
            assert_eq!(runs.decision(8), Some(Decision::Report(2)));
            Ok(())
        })
        .unwrap();
}

#[test]
fn raw_edits_revocation_and_reuse_cannot_be_mistaken_for_defaults() {
    let root = tempfile::tempdir().expect("root");
    let mut shared = open(&root);
    let observed = shared
        .transaction(|db| {
            group().insert(db, &live())?;
            assert!(group().insert(db, &live()).is_err());
            assert!(group().observe(db, &binding(), 42, |_| false).is_err());
            let mut foreign = binding();
            foreign.account = "other".into();
            assert!(group().observe(db, &foreign, 42, |_| panic!()).is_err());
            group().observe(db, &binding(), 42, |_| true)
        })
        .expect("scope");
    let (key, original) = shared.transaction(only_row).expect("row");
    for (path, replacement) in [
        ("/roster/jobs/0/item/label", json!("updated title")),
        ("/roster/jobs/0/item/kind", json!("future")),
        ("/roster/jobs/0/item/awaited", json!(false)),
        (
            "/roster/jobs/0",
            json!({"owner":1,"item":original["roster"]["jobs"][0]["item"],"future":true}),
        ),
        ("/roster/version", json!(2)),
    ] {
        let mut changed = original.clone();
        *changed.pointer_mut(path).expect("existing field") = replacement;
        shared
            .transaction(|db| db.set(&key, &changed))
            .expect("independent edit");
        assert!(
            shared
                .transaction(|db| observed.update(db, |roster| {
                    roster.provider_closed(|_| Ok(OnClose::Finished))
                }))
                .is_err()
        );
        let after = shared
            .transaction(|db| db.get::<Value>(&key))
            .expect("inspect");
        assert_eq!(after.as_ref(), Some(&changed));
    }
    shared
        .transaction(|db| {
            db.set(&key, &original)?;
            assert!(observed.remove(db).is_err());
            observed.update(db, |roster| {
                roster.provider_closed(|_| Ok(OnClose::Finished))
            })?;
            group().observe(db, &binding(), 42, |_| true)?.remove(db)?;
            group().insert(db, &live())
        })
        .expect("replace by identical work");
    assert!(
        shared
            .transaction(|db| observed.update(db, |_| Ok(())))
            .is_err()
    );
}

#[test]
fn a_storage_failure_while_moving_the_index_rolls_back_the_run_and_close() {
    let root = tempfile::tempdir().expect("root");
    let mut shared = open(&root);
    let observed = shared
        .transaction(|db| {
            group().insert(db, &live())?;
            group().observe(db, &binding(), 42, |_| true)
        })
        .expect("observe");
    let other = rusqlite::Connection::open(root.path().join("state/shared.db")).expect("database");
    other
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE DELETE ON entries
         BEGIN SELECT RAISE(ABORT, 'private'); END;",
        )
        .expect("refuse removal of the old key");
    assert!(
        shared
            .transaction(|db| {
                db.set("run", &json!("done"))?;
                observed.update(db, |roster| {
                    roster.provider_closed(|_| Ok(OnClose::Finished))
                })
            })
            .is_err()
    );
    open(&root)
        .transaction(|db| {
            assert!(db.get::<String>("run")?.is_none());
            assert_eq!(group().sessions(db, Selection::All)?, BTreeSet::from([42]));
            assert_eq!(
                group().sessions(db, Selection::Pending)?,
                BTreeSet::from([42])
            );
            let jobs = group().observe(db, &binding(), 42, |_| true)?;
            assert_eq!(jobs.roster().jobs().count(), 1);
            Ok(())
        })
        .expect("nothing published");
}

#[test]
fn waits_skip_settled_children_and_idle_providers_but_keep_unread_results_and_awaited_losses() {
    let root = tempfile::tempdir().expect("root");
    let mut shared = open(&root);
    let mut tasks = Tasks::new(binding(), BTreeSet::new());
    for _ in 0..300 {
        let id = tasks
            .delegate(0, binding(), BTreeSet::new())
            .expect("child");
        tasks.finish(id).expect("settled");
    }
    let id = tasks
        .delegate(0, binding(), BTreeSet::new())
        .expect("last child");
    tasks
        .finish_with_result(id, "deliver".into())
        .expect("reviewed");
    let building = tasks
        .delegate(0, binding(), BTreeSet::new())
        .expect("awaited child");
    let owner = run(1, Source::Task(building), Phase::Terminal);
    let closing = run(2, Source::Task(0), Phase::Terminal);
    let runs = [owner, closing];
    let mut work = Roster::new(binding(), 42).expect("session");
    work.track(owner, item("build", Kind::Command, true))
        .expect("track");
    let receipt = tasks
        .claim_results(0, 0)
        .expect("claim")
        .expect("batch")
        .receipt;
    shared
        .transaction(|db| {
            for session in 100..400 {
                group().insert(db, &Roster::new(binding(), session).expect("scope"))?;
            }
            group().insert(db, &work)?;
            Directory::new("unrelated")?.insert(db, &live())?;
            Ok(())
        })
        .expect("seed");
    let mut reads = 0;
    shared
        .transaction(|db| {
            let parent = tasks.get(0).expect("parent");
            assert_eq!(parent.children(), &BTreeSet::from([building]));
            assert_eq!(parent.pending_results(), 1);
            assert!(parent.queued_results().is_empty());
            let pending = group().sessions(db, Selection::Pending)?;
            assert_eq!(pending, BTreeSet::from([42]));
            for session in pending {
                let record = group().observe(db, &binding(), session, |_| {
                    reads += 1;
                    true
                })?;
                let active = record.roster().work(&runs).expect("background");
                let view = Runs::observe(&runs, &active).expect("group");
                assert_eq!(view.decision(building), Some(Decision::Wait(1)));
                record.update(db, |roster| {
                    roster.provider_closed(|_| Ok(OnClose::Lost(closing)))
                })?;
            }
            assert_eq!(group().sessions(db, Selection::All)?.len(), 301);
            Ok(())
        })
        .expect("wait");
    assert_eq!(reads, 1);
    tasks
        .acknowledge(
            0,
            receipt,
            canonic_agent_kit::dispatch::Acknowledgement::Accepted,
        )
        .expect("read");
    assert_eq!(tasks.get(0).expect("parent").pending_results(), 0);
    open(&root)
        .transaction(|db| {
            assert_eq!(
                group().sessions(db, Selection::Pending)?,
                BTreeSet::from([42])
            );
            let current = group().observe(db, &binding(), 42, |_| true)?;
            let job = current.roster().jobs().next().expect("unreconciled");
            assert!(job.loss.is_some());
            let lost = current.roster().work(&runs).expect("work");
            let view = Runs::observe(&runs, &lost).expect("group");
            assert_eq!(view.decision(building), Some(Decision::Reconcile(1)));
            assert!(!view.in_use(42));
            current.update(db, |roster| roster.retire(job))?;
            assert!(group().sessions(db, Selection::Pending)?.is_empty());
            assert_eq!(group().sessions(db, Selection::All)?.len(), 301);
            Ok(())
        })
        .expect("reconciliation");
}
