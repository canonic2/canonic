use super::{Kind, Step, Store, Value, definition, json};
use canonic_agent_kit::dispatch::workflow::{
    Definition, Outcome, Run, Status,
    schedule::{Backoff, FetchFailure, Once},
};
use std::{net::TcpListener, path::Path};

fn job() -> Definition {
    let mut job = definition("1");
    job.steps.insert(
        0,
        Step {
            name: "checkout".into(),
            kind: Kind::Code,
            arguments: Value::Null,
        },
    );
    job
}

fn task() -> Once<'static> {
    Once {
        due_ms: 10,
        prepare: "checkout",
        backoff: Backoff::T3,
    }
}

fn prepare(store: &Store) -> Run {
    let run = task()
        .start(store, job(), "am", Value::Null, 100)
        .expect("schedule checkout");
    store.claim(&run).expect("claim first fetch")
}

fn outage(store: &Store, claim: &Run, now: u64) -> Run {
    store
        .fail_fetch(claim, FetchFailure::Network, now)
        .expect("record fetch outage")
}

#[test]
fn only_known_fetch_errors_of_one_time_preparation_get_another_slot() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().canonicalize().unwrap()).unwrap();
    assert!(task().start(&store, job(), "am", Value::Null, 9).is_err());
    assert!(
        task()
            .start(&store, definition("1"), "am", Value::Null, 10)
            .is_err()
    );
    let mut invalid = task();
    invalid.backoff.initial_ms = 0;
    assert!(invalid.start(&store, job(), "am", Value::Null, 10).is_err());
    let tick = super::Interval::t3(10, 60_000).unwrap().latest(10).unwrap();
    let cycle = tick.start(&store, job(), "am", Value::Null, 10).unwrap();
    let running = store.claim(&cycle).unwrap();
    assert!(
        store
            .fail_fetch(&running, FetchFailure::Network, 100)
            .is_err()
    );
    let claim = prepare(&store);
    assert_ne!(claim.key(), running.key());
    assert!(store.fail_fetch(&claim, FetchFailure::Network, 99).is_err());
    let failed = store.fail_fetch(&claim, FetchFailure::Other, 101).unwrap();
    assert_eq!(failed.status(), &Status::Failed);
    assert_eq!(failed.preparation_retry_ms(), None);
    assert!(store.claim_preparation_retry(&failed, u64::MAX).is_err());
    assert!(
        invalid
            .start(&store, job(), "am", Value::Null, 210)
            .is_err()
    );
}

#[test]
fn exponential_slots_use_actual_start_and_check_the_window_at_failure_time() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().canonicalize().unwrap()).unwrap();
    let mut claim = prepare(&store);
    let mut now = 100;
    for minutes in [1, 2, 4, 8, 16, 32, 60, 60] {
        let failed = outage(&store, &claim, now);
        now += minutes * 60_000;
        assert_eq!(failed.preparation_retry_ms(), Some(now));
        claim = store.claim_preparation_retry(&failed, now).unwrap();
    }
    let last = outage(&store, &claim, 86_400_099);
    assert_eq!(last.preparation_retry_ms(), Some(90_000_099));
    let claim = store.claim_preparation_retry(&last, 90_000_099).unwrap();
    assert_eq!(
        outage(&store, &claim, 90_000_099).preparation_retry_ms(),
        None
    );
    let late = task()
        .start(&store, job(), "late", Value::Null, u64::MAX - 1)
        .unwrap();
    let claim = store.claim(&late).unwrap();
    assert_eq!(
        outage(&store, &claim, u64::MAX).preparation_retry_ms(),
        None
    );
}

#[test]
fn manual_retry_supersession_and_cancellation_each_invalidate_a_read_timer() {
    for action in [Some(Status::Ready), Some(Status::Cancelled), None] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().canonicalize().unwrap()).unwrap();
        let slot = outage(&store, &prepare(&store), 100);
        let next = match action {
            Some(target) => store.control(&slot, target).unwrap(),
            None => store.clear_preparation_retry(&slot).unwrap(),
        };
        assert_eq!(next.preparation_retry_ms(), None);
        assert!(store.claim_preparation_retry(&slot, 60_100).is_err());
        assert!(store.claim_preparation_retry(&next, 60_100).is_err());
        if next.status() == &Status::Ready {
            let manual = store.claim(&next).unwrap();
            assert_eq!(manual.current().unwrap().name, "checkout");
        }
    }
}

#[test]
fn fetch_diagnostics_ignore_remote_text_authentication_and_local_failures() {
    for stderr in [
        "fatal: unable to access 'https://example.invalid/': Could not resolve host: example.invalid",
        "ssh: connect to host example.invalid port 22: Network is unreachable",
        "ssh: Could not resolve hostname example.invalid: nodename nor servname provided",
        "Connection reset by 192.0.2.1 port 22\nfatal: Could not read from remote repository.",
        "error: RPC failed; curl 28 Operation too slow. Less than 1 bytes/sec",
        "error: RPC failed; curl 18 transfer closed\nfatal: early EOF\nfatal: fetch-pack: invalid index-pack output",
    ] {
        assert_eq!(FetchFailure::git(stderr), FetchFailure::Network);
    }
    for stderr in [
        "fatal: Authentication failed for 'https://example.invalid/'",
        "fatal: repository 'https://example.invalid/Could not resolve host:' not found",
        "remote: Connection reset by peer\nfatal: Could not read from remote repository.",
        "fatal: unable to access 'https://example.invalid/': The requested URL returned error: 403",
        "Permission denied (publickey).\nConnection closed by 192.0.2.1 port 22",
        "Host key verification failed.",
        "fatal: unable to access 'https://example.invalid/': access denied\nfatal: the remote end hung up unexpectedly",
        "fatal: couldn't find remote ref main",
        "error: cannot lock ref 'refs/remotes/origin/main'",
        "Git timed out",
    ] {
        assert_eq!(FetchFailure::git(stderr), FetchFailure::Other);
    }
}

#[path = "../support/git.rs"]
mod fixture;
use fixture::command as git;

fn checked(path: &Path, args: &[&str]) {
    assert!(
        git(path)
            .args(args)
            .output()
            .expect("run fixture Git")
            .status
            .success()
    );
}

#[test]
fn restored_remote_fetches_a_later_commit_without_repeating_the_gate_or_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let store = Store::new(root.join("runs")).unwrap();
    let mut workflow = job();
    workflow.steps.insert(
        0,
        Step {
            name: "gate".into(),
            kind: Kind::Shell,
            arguments: Value::Null,
        },
    );
    let prompt = json!({"prompt":"summarize the selected commit"});
    let start = task()
        .start(&store, workflow.clone(), "once", prompt.clone(), 10)
        .unwrap();
    let run = store
        .execute(&start, |_| Ok((Outcome::Complete(json!("authorized")), 11)))
        .unwrap();
    let claim = store.claim(&run).unwrap();
    checked(&root, &["init", "-b", "main", "checkout"]);
    let repo = root.join("checkout");
    let port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}/offline");
    checked(&repo, &["remote", "add", "origin", &url]);
    let fetch = ["fetch", "origin", "main"];
    let failed = git(&repo).args(fetch).output().unwrap();
    assert!(!failed.status.success());
    let reason = FetchFailure::git(&String::from_utf8(failed.stderr).unwrap());
    let failed = store.fail_fetch(&claim, reason, 12).unwrap();
    assert_eq!(failed.preparation_retry_ms(), Some(60_012));
    drop(store);

    checked(&root, &["init", "-b", "main", "remote"]);
    let remote = root.join("remote");
    std::fs::write(remote.join("tip"), "later").unwrap();
    checked(&remote, &["add", "tip"]);
    checked(&remote, &["commit", "-m", "later"]);
    checked(&repo, &["remote", "set-url", "origin", "../remote"]);
    let store = Store::new(root.join("runs")).unwrap();
    let mut queue = Vec::new();
    store
        .pending(|r| {
            queue.push(r);
            Ok(())
        })
        .unwrap();
    assert_eq!(queue.len(), 1);
    let slot = queue.pop().unwrap();
    assert!(store.claim_preparation_retry(&slot, 60_011).is_err());
    let retry = store.claim_preparation_retry(&slot, 60_012).unwrap();
    assert!(store.claim_preparation_retry(&slot, 60_012).is_err());
    assert!(store.control(&slot, Status::Ready).is_err());
    assert_eq!(retry.key(), start.key());
    assert_eq!(retry.outputs(), &[json!("authorized")]);
    assert_eq!(retry.current().unwrap().name, "checkout");
    let recovered = task()
        .start(&store, workflow, "once", prompt.clone(), 60_013)
        .unwrap();
    assert_eq!(recovered.operation_id(), retry.operation_id());
    assert!(store.claim_preparation_retry(&recovered, 60_014).is_err());
    assert!(store.claim(&recovered).is_err());
    checked(&repo, &fetch);
    checked(
        &repo,
        &["worktree", "add", "--detach", "../prepared", "FETCH_HEAD"],
    );
    assert_eq!(
        std::fs::read_to_string(root.join("prepared/tip")).unwrap(),
        "later"
    );
    let send = store
        .finish(&retry, Outcome::Complete(json!("prepared")), 60_015)
        .unwrap();
    assert!(send.current().unwrap().kind == Kind::Agent);
    let completed = store
        .execute(&send, |run| {
            assert_eq!(run.input(), &prompt);
            Ok((Outcome::Complete(Value::Null), 60_016))
        })
        .unwrap();
    assert_eq!(completed.status(), &Status::Completed);
    assert!(store.claim(&send).is_err());
    assert!(store.claim_preparation_retry(&completed, 65_000).is_err());
}
