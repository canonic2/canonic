//! Reservations outlive the connection. Only the worker that acquires
//! a queued ticket may use the places.
use super::open;
use canonic_agent_kit::dispatch::workflow::shared::{Admission, Pool};

fn pool(name: &str, limit: u32) -> Pool<'_> {
    Pool { name, limit }
}

#[test]
fn mixed_limits_respect_arrival_order_even_when_a_later_request_would_fit() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(dir.path()).shared().unwrap();
    let pair = [pool("builder", 2)];
    let first = db.enqueue("first", &pair).unwrap();
    let second = db.enqueue("second", &pair).unwrap();
    let exclusive = db.enqueue("alone", &[pool("builder", 1)]).unwrap();
    let later = db.enqueue("later", &[pool("builder", 10)]).unwrap();
    assert!(db.acquire(&second).unwrap().is_none());
    let a = db.acquire(&first).unwrap().unwrap();
    let b = db.acquire(&second).unwrap().unwrap();
    assert!(db.acquire(&first).is_err());
    db.release(&a).unwrap();
    assert!(db.acquire(&exclusive).unwrap().is_none());
    assert!(db.acquire(&later).unwrap().is_none());
    db.release(&b).unwrap();
    let lock = db.acquire(&exclusive).unwrap().unwrap();
    assert!(db.acquire(&later).unwrap().is_none());
    db.release(&lock).unwrap();
    assert_eq!(
        db.acquire(&later).unwrap().unwrap().admission(),
        Admission::Held
    );
}

#[test]
fn paused_operations_reacquire_all_pools_together_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let mut db = store.shared().unwrap();
    let both = [pool("a", 1), pool("b", 1)];
    let initial = db.enqueue("run", &both).unwrap();
    let held = db.acquire(&initial).unwrap().unwrap();
    let paused = db.pause(&held).unwrap();
    assert_eq!(paused.admission(), Admission::Paused);
    let busy = db.enqueue("busy", &[pool("b", 1)]).unwrap();
    let running = db.acquire(&busy).unwrap().unwrap();
    let other = db.enqueue("other", &[pool("a", 1)]).unwrap();
    drop(db);
    let mut db = store.shared().unwrap();
    let saved = db.ticket("run").unwrap().unwrap();
    let resumed = db.resume(&saved).unwrap();
    assert!(db.resume(&paused).is_err());
    assert!(db.acquire(&resumed).unwrap().is_none());
    assert!(db.acquire(&other).unwrap().is_none());
    assert_eq!(
        db.enqueue("run", &both).unwrap().admission(),
        Admission::Queued
    );
    assert!(db.release(&held).is_err());
    db.release(&running).unwrap();
    let active = db.acquire(&resumed).unwrap().unwrap();
    assert_eq!(active.operation(), "run");
    assert_eq!(
        db.enqueue("run", &both).unwrap().admission(),
        Admission::Held
    );
    assert!(db.acquire(&other).unwrap().is_none());
    db.release(&active).unwrap();
    let next = db.acquire(&other).unwrap().unwrap();
    db.release(&next).unwrap();
    assert!(db.ticket("run").unwrap().is_none());
}

#[test]
fn selection_changes_foreign_receipts_and_stale_releases_cannot_take_places() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut db = open(dir.path()).shared().unwrap();
    let mut second = open(other.path()).shared().unwrap();
    assert!(db.enqueue("run", &[pool("a", 1), pool("a", 2)]).is_err());
    assert!(db.enqueue("run", &[pool("a", 0)]).is_err());
    let queue = db.enqueue("run", &[pool("a", 1)]).unwrap();
    let foreign = second.enqueue("run", &[pool("a", 1)]).unwrap();
    assert!(db.enqueue("run", &[pool("a", 2)]).is_err());
    assert!(db.acquire(&foreign).is_err());
    db.release(&queue).unwrap();
    let newer = db.enqueue("run", &[pool("a", 1)]).unwrap();
    assert!(db.release(&queue).is_err());
    let mut competing = open(dir.path()).shared().unwrap();
    let held = competing.acquire(&newer).unwrap().unwrap();
    assert!(db.acquire(&newer).is_err());
    assert!(db.release(&newer).is_err());
    competing.release(&held).unwrap();
}
