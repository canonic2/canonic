use super::{Catalog, json, negotiated};
use canonic_agent_kit::{
    mcp::{
        Protocol,
        discovery::{
            Scope,
            project::{Checks, Limits, Request},
        },
    },
    relay,
};
use canonic_mcp_kit::Tool;
use std::{
    sync::Mutex,
    task::Poll,
    thread,
    time::{Duration, Instant},
};

const SCOPE: Scope = Scope {
    environment: 1,
    project: 2,
    registration: 3,
    revision: 4,
};

fn request(thread: u64) -> Request {
    Request {
        scope: SCOPE,
        principal: 5,
        thread,
    }
}

#[test]
fn ten_connections_share_one_running_check_but_authorize_and_list_separately() {
    let limits = Limits {
        wait: Duration::from_secs(30),
        ..Limits::T3
    };
    let checks = Mutex::new(Checks::new(limits).unwrap());
    let now = Instant::now();
    let shared = &checks;
    let clients = thread::scope(|workers| {
        let calls: Vec<_> = (0..10)
            .map(|id| {
                workers.spawn(move || {
                    let pair = shared
                        .lock()
                        .unwrap()
                        .begin(now, || Ok(request(id)))
                        .unwrap();
                    (id, pair)
                })
            })
            .collect();
        calls
            .into_iter()
            .map(|call| call.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut joins = Vec::new();
    let mut worker = None;
    for (id, (observation, probe)) in clients {
        if let Some(probe) = probe {
            assert!(worker.replace(probe).is_none());
        }
        joins.push((id, observation));
    }
    thread::scope(|threads| {
        let readers: Vec<_> = joins
            .into_iter()
            .map(|(id, view)| {
                threads.spawn(move || {
                    // Capabilities are deliberately different for siblings of one owner.
                    let can_list = !id.is_multiple_of(3);
                    let available = view.wait();
                    assert_eq!(available, Some(true));
                    let tool = (can_list && available == Some(true))
                        .then(|| Tool::new("review", "Read review", json!({"type":"object"})));
                    let profile = if id.is_multiple_of(2) {
                        Protocol::Initialize
                    } else {
                        Protocol::Discover
                    };
                    let mut client = negotiated(profile, tool);
                    let list = client.refresh(Catalog::Tools).unwrap();
                    assert!(list.contains_key("echo"));
                    assert_eq!(list.contains_key("review"), can_list);
                })
            })
            .collect();
        assert!(worker.unwrap().finish(Instant::now(), Some(true)));
        for reader in readers {
            reader.join().unwrap();
        }
    });

    let later = Instant::now();
    let mut checks = checks.lock().unwrap();
    assert!(
        checks
            .begin(later, || Err(relay::Error {
                code: "revoked".into(),
                message: "denied".into()
            }))
            .is_err()
    );
    let (fresh, probe) = checks.begin(later, || Ok(request(11))).unwrap();
    assert!(probe.unwrap().finish(later, Some(false)));
    assert_eq!(fresh.wait(), Some(false));
    let (original, probe) = checks.begin(later, || Ok(request(1))).unwrap();
    assert!(probe.is_none());
    assert_eq!(original.wait(), Some(true));
}

#[test]
fn one_wait_per_thread_late_answers_and_new_project_lookups_are_independent() {
    let mut checks = Checks::new(Limits::T3).unwrap();
    let start = Instant::now();
    let half = start + Duration::from_millis(500);
    let limit = start + Duration::from_secs(1);
    let late = limit + Duration::from_millis(10);
    let (first, old) = checks.begin(start, || Ok(request(1))).unwrap();
    let (same, probe) = checks.begin(half, || Ok(request(1))).unwrap();
    assert!(probe.is_none());
    let (sibling, probe) = checks.begin(half, || Ok(request(2))).unwrap();
    assert!(probe.is_none());
    assert_eq!(first.poll(half), Poll::Pending);
    assert_eq!(first.poll(limit), Poll::Ready(None));
    assert_eq!(same.poll(limit), Poll::Ready(None));
    assert_eq!(sibling.poll(limit), Poll::Pending);
    let (again, probe) = checks.begin(limit, || Ok(request(1))).unwrap();
    assert!(probe.is_none());
    assert_eq!(again.poll(limit), Poll::Ready(None));
    let (new, probe) = checks.begin(limit, || Ok(request(3))).unwrap();
    assert!(probe.unwrap().finish(limit, Some(false)));
    assert!(old.unwrap().finish(late, Some(true)));
    assert_eq!(first.poll(late), Poll::Ready(None));
    assert_eq!(sibling.poll(late), Poll::Ready(Some(true)));
    assert_eq!(new.poll(late), Poll::Ready(Some(false)));
    let (updated, probe) = checks.begin(late, || Ok(request(1))).unwrap();
    assert!(probe.is_none());
    assert_eq!(updated.poll(late), Poll::Ready(Some(true)));
    let expires = late + Duration::from_secs(60);
    assert_eq!(updated.poll(expires), Poll::Ready(None));
    let (after, probe) = checks.begin(expires, || Ok(request(1))).unwrap();
    assert!(probe.unwrap().finish(expires, Some(false)));
    assert_eq!(after.poll(expires), Poll::Ready(Some(false)));
}

#[test]
fn a_dropped_observer_never_cancels_the_probe_and_scopes_cannot_receive_one_anothers_results() {
    let mut checks = Checks::new(Limits::T3).unwrap();
    let now = Instant::now();
    let (view, probe) = checks.begin(now, || Ok(request(1))).unwrap();
    drop(view);
    let (sibling, second) = checks.begin(now, || Ok(request(2))).unwrap();
    assert!(second.is_none());
    for key in [
        Request {
            principal: 8,
            ..request(2)
        },
        Request {
            scope: Scope {
                environment: 8,
                ..SCOPE
            },
            ..request(2)
        },
        Request {
            scope: Scope {
                project: 8,
                ..SCOPE
            },
            ..request(2)
        },
        Request {
            scope: Scope {
                registration: 8,
                ..SCOPE
            },
            ..request(2)
        },
        Request {
            scope: Scope {
                revision: 8,
                ..SCOPE
            },
            ..request(2)
        },
    ] {
        let (other, worker) = checks.begin(now, || Ok(key)).unwrap();
        assert!(worker.unwrap().finish(now, Some(false)));
        assert_eq!(other.poll(now), Poll::Ready(Some(false)));
    }
    assert_eq!(sibling.poll(now), Poll::Pending);
    assert!(probe.unwrap().finish(now, Some(true)));
    assert_eq!(sibling.poll(now), Poll::Ready(Some(true)));
    checks.invalidate(SCOPE);
    assert_eq!(sibling.poll(now), Poll::Ready(None));
    let (fresh, worker) = checks.begin(now, || Ok(request(1))).unwrap();
    checks.invalidate(SCOPE);
    assert!(!worker.unwrap().finish(now, Some(true)));
    assert_eq!(fresh.wait(), None);
}

#[test]
fn capacity_dead_workers_and_an_unknown_answer_never_fabricate_availability() {
    let mut checks = Checks::new(Limits {
        capacity: 1,
        ..Limits::T3
    })
    .unwrap();
    let now = Instant::now();
    let (first, worker) = checks.begin(now, || Ok(request(1))).unwrap();
    assert!(checks.begin(now, || Ok(request(2))).is_err());
    drop(worker);
    assert_eq!(first.wait(), None);
    let (other, worker) = checks.begin(now, || Ok(request(2))).unwrap();
    assert!(worker.unwrap().finish(now, None));
    assert_eq!(other.poll(now), Poll::Ready(None));
    let (_, work) = checks.begin(now, || Ok(request(2))).unwrap();
    assert!(work.is_none());
    let (pending, worker) = checks.begin(now, || Ok(request(3))).unwrap();
    drop(checks);
    assert_eq!(pending.wait(), None);
    assert!(!worker.unwrap().finish(now, Some(true)));
}
