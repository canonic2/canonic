//! Concurrent admission and origin ownership, without native process I/O.
use canonic_supervisor_kit::{
    Error, Result,
    generations::{Backend, Phase, Pool},
    protocol::Identity,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};

struct Application {
    identity: Identity,
    clean: Arc<AtomicBool>,
    retired: Arc<AtomicUsize>,
}

fn application(id: &str) -> Application {
    Application {
        identity: Identity {
            manager_id: id.into(),
            build: "1.0.0".into(),
            protocol: 1,
            control_version: 1,
            capabilities: Vec::new(),
        },
        clean: Arc::new(AtomicBool::new(true)),
        retired: Arc::new(AtomicUsize::new(0)),
    }
}

impl Backend for Application {
    fn identity(&self) -> &Identity {
        &self.identity
    }
    fn retire(&self, _: Instant) -> Result<()> {
        self.retired.fetch_add(1, Ordering::SeqCst);
        if self.clean.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(Error::Worker)
        }
    }
}

#[test]
fn new_calls_use_successor_while_old_call_and_approval_remain_owned() {
    let first = application("first");
    let retired = first.retired.clone();
    let pool = Pool::new(first, 2, 8).unwrap();
    let old_call = pool.admit().unwrap();
    let approval = old_call.hold().unwrap();
    assert!(
        pool.prepare()
            .unwrap()
            .publish(application("second"))
            .is_ok()
    );
    let new_call = pool.admit().unwrap();
    assert_eq!(new_call.backend().identity.manager_id, "second");
    assert_eq!(old_call.backend().identity.manager_id, "first");
    assert_eq!(
        approval.admit().unwrap().backend().identity.manager_id,
        "first"
    );
    drop(old_call);
    pool.reap(Instant::now()).unwrap();
    assert_eq!(
        retired.load(Ordering::SeqCst),
        0,
        "an approval outlives its call"
    );
    assert!(matches!(pool.prepare(), Err(Error::Capacity)));
    drop(approval);
    pool.reap(Instant::now()).unwrap();
    assert_eq!(retired.load(Ordering::SeqCst), 1);
    assert!(pool.prepare().is_ok());
}

#[test]
fn uncertain_cleanup_keeps_capacity_until_positive_retirement() {
    let first = application("first");
    first.clean.store(false, Ordering::SeqCst);
    let clean = first.clean.clone();
    let retired = first.retired.clone();
    let pool = Pool::new(first, 2, 8).unwrap();
    assert!(
        pool.prepare()
            .unwrap()
            .publish(application("second"))
            .is_ok()
    );
    assert!(pool.reap(Instant::now()).is_err());
    assert!(
        pool.status()
            .generations
            .iter()
            .any(|generation| generation.phase == Phase::CleanupRequired)
    );
    assert!(matches!(pool.prepare(), Err(Error::Capacity)));
    assert_eq!(
        pool.admit().unwrap().backend().identity.manager_id,
        "second"
    );
    clean.store(true, Ordering::SeqCst);
    pool.reap(Instant::now()).unwrap();
    assert_eq!(retired.load(Ordering::SeqCst), 2);
    assert!(pool.prepare().is_ok());
}

#[test]
fn failed_candidate_is_owned_without_affecting_serving_generation() {
    let pool = Pool::new(application("first"), 2, 8).unwrap();
    let failed = application("failed");
    let retired = failed.retired.clone();
    assert!(pool.prepare().unwrap().retain(failed).is_ok());
    assert_eq!(pool.admit().unwrap().backend().identity.manager_id, "first");
    assert!(matches!(pool.prepare(), Err(Error::Capacity)));
    pool.reap(Instant::now()).unwrap();
    assert_eq!(retired.load(Ordering::SeqCst), 1);
    assert!(pool.prepare().is_ok());
}

#[test]
fn closing_stops_new_work_but_routes_existing_cleanup() {
    let pool = Pool::new(application("first"), 2, 8).unwrap();
    let call = pool.admit().unwrap();
    let owner = call.hold().unwrap();
    let preparation = pool.prepare().unwrap();
    pool.close();
    let (error, candidate) = preparation.publish(application("second")).err().unwrap();
    assert!(matches!(error, Error::Draining));
    assert_eq!(
        candidate.identity.manager_id, "second",
        "rejected native ownership is returned"
    );
    assert!(matches!(pool.admit(), Err(Error::Draining)));
    assert_eq!(
        owner.admit().unwrap().backend().identity.manager_id,
        "first"
    );
    drop(call);
    pool.reap(Instant::now()).unwrap();
    assert_eq!(pool.status().generations.len(), 1);
    drop(owner);
    pool.reap(Instant::now()).unwrap();
    assert!(pool.status().generations.is_empty());
}

#[test]
fn candidate_slots_and_obligations_are_bounded() {
    assert!(Pool::new(application("first"), 1, 8).is_err());
    let pool = Pool::new(application("first"), 2, 2).unwrap();
    let preparing = pool.prepare().unwrap();
    assert!(pool.status().preparing);
    assert!(matches!(pool.prepare(), Err(Error::Capacity)));
    drop(preparing);
    assert!(!pool.status().preparing);
    let call = pool.admit().unwrap();
    let owner = call.hold().unwrap();
    assert!(matches!(pool.admit(), Err(Error::Capacity)));
    assert!(matches!(owner.admit(), Err(Error::Capacity)));
    drop(call);
    assert!(owner.admit().is_ok());
    assert!(
        pool.prepare()
            .unwrap()
            .publish(application("first"))
            .is_err()
    );
    assert!(pool.prepare().is_ok());
}

#[test]
fn simultaneous_cutover_never_retargets_an_admitted_call() {
    let pool = Arc::new(Pool::new(application("first"), 2, 1024).unwrap());
    let old_call = pool.admit().unwrap();
    let admission = pool.clone();
    let reader = std::thread::spawn(move || {
        let mut calls = Vec::new();
        for _ in 0..128 {
            calls.push(admission.admit().unwrap());
        }
        calls
    });
    assert!(
        pool.prepare()
            .unwrap()
            .publish(application("second"))
            .is_ok()
    );
    for call in reader.join().unwrap() {
        assert!(matches!(
            call.backend().identity.manager_id.as_str(),
            "first" | "second"
        ));
    }
    assert_eq!(old_call.backend().identity.manager_id, "first");
    assert_eq!(
        pool.admit().unwrap().backend().identity.manager_id,
        "second"
    );
}
