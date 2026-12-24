//! A provider session may receive follow-ups from several senders.
use super::{BTreeSet, Path, Recovery, TaskStore, Value, binding, child, fs, json, reopen, setup};
use canonic_agent_kit::dispatch::{
    ParentUpdates,
    runs::{Phase, Run, Runs, Settlement, Source},
    t3::Followup,
};

fn snapshot(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("task snapshot")).expect("task JSON")
}

fn terminal(id: u64) -> Runs {
    Runs::observe(
        &[Run {
            ordinal: 9,
            session: 42,
            source: Source::Task(id),
            phase: Phase::Terminal,
        }],
        &[],
    )
    .expect("finished")
}

#[test]
fn peer_questions_and_completion_stay_visible_without_a_parent_wake_after_restart() {
    for source in [Followup::LocalThread("sibling"), Followup::LinkedThread] {
        let (_root, path, mut store) = setup();
        let mode = source.parent_updates("parent").expect("authenticated");
        assert_eq!(mode, ParentUpdates::ObserveOnly);
        let (id, question) = store
            .update(|tasks| {
                let previous = child(tasks);
                tasks.finish(previous)?;
                let id = tasks.delegate_with(0, binding("worker"), BTreeSet::new(), mode)?;
                assert_ne!(previous, id);
                let turn = tasks.begin_turn(id)?;
                Ok((id, tasks.recover_turn(id, turn, Recovery::Wait)?))
            })
            .expect("tracked follow-up");
        let file = snapshot(&path);
        assert_eq!(file["schema"], 4);
        let mut store = reopen(&path);
        let task = store.tasks().get(id).expect("visible child");
        assert_eq!(task.parent(), Some(0));
        assert_eq!(task.recipient(), None);
        assert_eq!(task.parent_updates(), mode);
        assert!(
            store
                .tasks()
                .get(0)
                .expect("parent")
                .children()
                .contains(&id)
        );
        let runs = terminal(id);
        store
            .update(|tasks| {
                assert!(
                    runs.settle(tasks, id, 9, || panic!("still waiting"))
                        .is_err()
                );
                let resumed = tasks.recover_turn(id, question, Recovery::Input)?;
                tasks.end_turn(id, resumed)?;
                assert!(runs.report(tasks, id, 9, "private".into()).is_err());
                assert!(tasks.finish_with_result(id, "private".into()).is_err());
                Ok(())
            })
            .expect("answer in child");
        assert!(
            !fs::read_to_string(&path)
                .expect("task file")
                .contains("private")
        );
        reopen(&path)
            .update(|tasks| {
                assert!(runs.settle(tasks, id, 8, || panic!("stale run")).is_err());
                let event = runs.settle(tasks, id, 9, || panic!("no disclosure"))?;
                assert_eq!(
                    event,
                    Settlement {
                        task: id,
                        run: 9,
                        parent: 0,
                        queued: false
                    }
                );
                assert!(!tasks.get(0).expect("parent").children().contains(&id));
                Ok(())
            })
            .expect("silent completion");
        assert_eq!(snapshot(&path)["schema"], 1);
        assert!(
            reopen(&path)
                .update(|t| Ok(t.claim_results(0, 0)?.is_none()))
                .expect("idle")
        );
    }
}

#[test]
fn user_parent_and_explicit_updates_deliver_only_to_the_authorized_parent() {
    for source in [
        Followup::User,
        Followup::LocalThread("parent"),
        Followup::LinkedThread,
    ] {
        let (_root, path, mut store) = setup();
        let mode = source.parent_updates("parent").expect("source");
        let id = store
            .update(|tasks| {
                let id = tasks.delegate_with(0, binding("worker"), BTreeSet::new(), mode)?;
                if matches!(source, Followup::LinkedThread) {
                    assert!(tasks.request_updates(id, id).is_err());
                    tasks.request_updates(0, id)?;
                }
                Ok(id)
            })
            .expect("admit follow-up");
        let mut resumed = reopen(&path);
        assert_eq!(resumed.tasks().get(id).expect("child").recipient(), Some(0));
        resumed
            .update(|tasks| {
                let event = terminal(id).settle(tasks, id, 9, || Ok("reviewed".into()))?;
                assert_eq!(
                    event,
                    Settlement {
                        task: id,
                        run: 9,
                        parent: 0,
                        queued: true
                    }
                );
                assert!(tasks.request_updates(0, id).is_err());
                let batch = tasks.claim_results(0, 0)?.expect("delivery");
                assert_eq!(batch.results.len(), 1);
                assert_eq!(batch.results[0].text, "reviewed");
                Ok(())
            })
            .expect("deliver");
    }
    assert!(Followup::LocalThread("").parent_updates("parent").is_err());
    assert!(Followup::User.parent_updates(" ").is_err());
}

#[test]
fn a_peer_message_cannot_reopen_a_stopped_group_or_expand_grants() {
    let (_root, path, mut store) = setup();
    let mode = ParentUpdates::ObserveOnly;
    let id = store
        .update(|tasks| {
            assert!(
                tasks
                    .delegate_with(0, binding("worker"), BTreeSet::from(["write".into()]), mode)
                    .is_err()
            );
            let id = tasks.delegate_with(0, binding("worker"), BTreeSet::new(), mode)?;
            tasks.begin_turn(id)?;
            assert_eq!(tasks.stop(0)?, [id, 0]);
            Ok(id)
        })
        .expect("stop");
    reopen(&path)
        .update(|tasks| {
            assert_eq!(tasks.get(id).expect("stopped child").parent_updates(), mode);
            assert!(tasks.request_updates(0, id).is_err());
            assert!(
                terminal(id)
                    .settle(tasks, id, 9, || panic!("stopped"))
                    .is_err()
            );
            assert_eq!(tasks.finish(id)?, None);
            assert!(
                tasks
                    .delegate_with(0, binding("worker"), BTreeSet::new(), mode)
                    .is_err()
            );
            tasks.finish(0)?;
            assert!(
                tasks
                    .delegate_with(0, binding("worker"), BTreeSet::new(), mode)
                    .is_err()
            );
            Ok(())
        })
        .expect("shutdown");
    assert!(reopen(&path).tasks().get(0).is_none());
}

#[test]
fn peer_recovery_preserves_an_unread_result_and_its_original_attempt() {
    let (_root, path, mut store) = setup();
    let (id, turn, reader, receipt) = store
        .update(|tasks| {
            let reader = tasks.begin_turn(0)?;
            let previous = child(tasks);
            tasks.finish_with_result(previous, "approved".into())?;
            let receipt = tasks.claim_results(0, 0)?.expect("offer").receipt;
            tasks.wait_for_read(0, reader, receipt)?;
            let id = tasks.delegate_with(
                0,
                binding("worker"),
                BTreeSet::new(),
                ParentUpdates::ObserveOnly,
            )?;
            Ok((id, tasks.begin_turn(id)?, reader, receipt))
        })
        .expect("simultaneous receipt");
    assert_eq!(snapshot(&path)["schema"], 4);
    let retry = reopen(&path)
        .update(|tasks| tasks.recover_turn(id, turn, Recovery::Continue { limit: 2 }))
        .expect("replace interrupted attempt");
    reopen(&path)
        .update(|tasks| {
            assert_eq!(tasks.get(id).expect("child").recipient(), None);
            tasks.end_turn(id, retry)?;
            terminal(id).settle(tasks, id, 9, || panic!("no disclosure"))
        })
        .expect("complete follow-up");
    assert_eq!(snapshot(&path)["schema"], 3);
    let live = reopen(&path);
    let (attempt, batch) = live
        .tasks()
        .get(0)
        .expect("parent")
        .unread()
        .expect("original");
    assert_eq!(attempt.key(), reader.key());
    assert_eq!(batch.receipt.key(), receipt.key());
    assert_eq!(batch.results.len(), 1);
    assert_eq!(batch.results[0].text, "approved");
}

#[test]
fn a_quiet_child_cannot_be_downgraded_by_a_stale_writer_or_legacy_header() {
    let (_root, path, mut store) = setup();
    let mut stale = reopen(&path);
    store
        .update(|tasks| {
            tasks.delegate_with(
                0,
                binding("worker"),
                BTreeSet::new(),
                ParentUpdates::ObserveOnly,
            )
        })
        .expect("observe");
    assert!(stale.update(|tasks| Ok(child(tasks))).is_err());
    let original = snapshot(&path);
    for (target, value) in [
        ("/schema", json!(3)),
        ("/live/1/1/observe_only", json!(false)),
    ] {
        let mut file = original.clone();
        *file.pointer_mut(target).expect("field") = value;
        reject(&path, &file);
    }
    let mut file = original;
    file["live"][0][1]["observe_only"] = json!(true);
    reject(&path, &file);
}

fn reject(path: &Path, file: &Value) {
    fs::write(path, serde_json::to_vec(file).expect("serialize")).expect("write");
    assert!(TaskStore::open(path.to_owned(), "one", |_, _| panic!("invalid task")).is_err());
}
