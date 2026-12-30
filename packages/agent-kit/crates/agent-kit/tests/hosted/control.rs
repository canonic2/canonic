//! A server-owned handoff outlives the observer of one answer.
use super::{
    Definition, Error, Kind, Outcome, Run, Status, Step, Store, Trigger, Value, deliver, json,
    open, pipeline,
};
use canonic_agent_kit::dispatch::workflow::{
    Decision, Question,
    control::{Admission, Command, Reply, channel},
};
use std::sync::mpsc;

fn ask(store: &Store) -> Run {
    let question = Kind::Question(Question {
        title: "Destination".into(),
        choices: vec!["staging".into(), "production".into()],
        links: vec![],
        kind: None,
        timeout_ms: None,
    });
    let definition = Definition {
        name: "deploy".into(),
        version: "1".into(),
        steps: vec![
            Step {
                name: "where".into(),
                kind: question,
                arguments: Value::Null,
            },
            Step {
                name: "send".into(),
                kind: Kind::Agent,
                arguments: Value::Null,
            },
        ],
    };
    store
        .start(definition, "release", Trigger::Manual, Value::Null, 10)
        .expect("start deployment at the destination question")
}

fn answer() -> Command {
    Command::Answer {
        name: "where".into(),
        by: "reviewer".into(),
        choice: "staging".into(),
        reason: None,
    }
}

#[test]
fn closing_the_request_after_admission_cannot_lose_the_answer_or_its_wakeup() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path());
    let run = ask(&store);
    let (client, worker) = channel(2);
    let result = client.submit(run.clone(), answer()).unwrap();
    let duplicate = client.submit(run, answer()).unwrap();
    drop(result);
    drop(client);
    let server = open(root.path());
    let saved = worker
        .recv()
        .unwrap()
        .process(
            &server,
            20,
            |_, _| Ok(()),
            |ready| {
                assert_eq!(ready.status(), &Status::Ready);
                server.execute(ready, |claimed| {
                    assert_eq!(claimed.outputs()[0]["choice"], "staging");
                    Ok((Outcome::Complete(json!("dispatched")), 21))
                })?;
                Ok(())
            },
        )
        .unwrap();
    assert!(
        matches!(saved.decision("where"),Some(Decision::Answered{by,at_ms:20}) if by=="reviewer")
    );
    assert!(
        worker
            .recv()
            .unwrap()
            .process(&server, 22, |_, _| Ok(()), |_| panic!("duplicate wake"))
            .is_err()
    );
    assert_eq!(duplicate.recv().unwrap(), Reply::Failed);
    let reopened = open(root.path()).load("deploy", "release").unwrap();
    assert_eq!(reopened.status(), &Status::Completed);
    assert_eq!(reopened.outputs()[1], "dispatched");
}

#[test]
fn losing_the_client_between_commit_and_dispatch_does_not_leave_a_resumed_run_idle() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path());
    let paused = store.control(&deliver(&store), Status::Paused).unwrap();
    let (client, worker) = channel(1);
    let receipt = client.submit(paused, Command::Resume).unwrap();
    let (committed, read) = mpsc::sync_channel(0);
    let (closed, wait) = mpsc::sync_channel(0);
    std::thread::scope(|scope| {
        let server = &store;
        scope.spawn(move || {
            worker
                .recv()
                .unwrap()
                .process(
                    server,
                    30,
                    |_, _| Ok(()),
                    |run| {
                        committed.send(()).unwrap();
                        wait.recv().unwrap();
                        server.execute(run, |_| Ok((Outcome::Complete(Value::Null), 31)))?;
                        Ok(())
                    },
                )
                .unwrap();
        });
        read.recv().unwrap();
        assert_eq!(
            store.load("triage", "delivery").unwrap().status(),
            &Status::Ready
        );
        assert!(matches!(receipt.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(receipt);
        drop(client);
        closed.send(()).unwrap();
    });
    assert_eq!(
        open(root.path())
            .load("triage", "delivery")
            .unwrap()
            .status(),
        &Status::Waiting
    );
}

#[test]
fn cancellation_completes_host_owned_child_cleanup_even_when_the_client_is_gone() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path());
    let parent = deliver(&store);
    let child = store
        .start(pipeline(), "child", Trigger::Manual, Value::Null, 11)
        .unwrap();
    let (client, worker) = channel(1);
    drop(client.submit(parent, Command::Cancel).unwrap());
    worker
        .recv()
        .unwrap()
        .process(
            &store,
            20,
            |_, _| Ok(()),
            |saved| {
                assert_eq!(saved.status(), &Status::Cancelled);
                store.control(&child, Status::Cancelled)?;
                Ok(())
            },
        )
        .unwrap();
    let reopened = open(root.path());
    for key in ["delivery", "child"] {
        assert_eq!(
            reopened.load("triage", key).unwrap().status(),
            &Status::Cancelled
        );
    }
}

#[test]
fn backpressure_shutdown_and_a_worker_refusal_do_not_change_the_run() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path());
    let run = deliver(&store);
    let (client, worker) = channel(1);
    let reply = client.submit(run.clone(), Command::Cancel).unwrap();
    assert!(matches!(
        client.submit(run.clone(), Command::Cancel),
        Err(Admission::Full)
    ));
    let work = worker.recv().unwrap();
    assert!(
        work.process(
            &store,
            20,
            |_, _| Err(Error::Conflict("private".into())),
            |_| panic!("denied")
        )
        .is_err()
    );
    assert_eq!(reply.recv().unwrap(), Reply::Failed);
    let dropped = client.submit(run.clone(), Command::Cancel).unwrap();
    drop(worker);
    assert!(dropped.recv().is_err());
    assert!(matches!(
        client.submit(run.clone(), Command::Cancel),
        Err(Admission::Closed)
    ));
    assert_eq!(
        store.load("triage", "delivery").unwrap().revision(),
        run.revision()
    );
}

#[test]
fn a_failed_wakeup_reports_the_committed_revision_and_does_not_repeat_the_answer() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path());
    let run = ask(&store);
    let (client, worker) = channel(2);
    let reply = client.submit(run, answer()).unwrap();
    let work = worker.recv().unwrap();
    assert!(
        work.process(
            &store,
            20,
            |_, _| Ok(()),
            |_| Err(Error::Conflict("scheduler unavailable".into()))
        )
        .is_err()
    );
    let saved = open(root.path()).load("deploy", "release").unwrap();
    assert_eq!(reply.recv().unwrap(), Reply::Reconcile(saved.revision()));
    assert_eq!(saved.status(), &Status::Ready);
    let done = client.submit(saved, Command::Cancel).unwrap();
    let committed = worker
        .recv()
        .unwrap()
        .process(&store, 22, |_, _| Ok(()), |_| Ok(()))
        .unwrap();
    assert_eq!(done.recv().unwrap(), Reply::Applied(committed.revision()));
}
