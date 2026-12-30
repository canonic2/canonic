//! Timer recovery uses the store's ordinary delivery identity.
#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::workflow::{
    Definition, Kind, Step, Store, Trigger,
    schedule::{Daily, Interval, LocalDay},
    watch::{Opened, Watch},
};
use serde_json::{Value, json};
use std::num::NonZeroU64;

#[path = "workflow_schedule/preparation.rs"]
mod preparation;

fn definition(version: &str) -> Definition {
    Definition {
        name: "triage".into(),
        version: version.into(),
        steps: vec![Step {
            name: "read".into(),
            kind: Kind::Agent,
            arguments: Value::Null,
        }],
    }
}

#[test]
fn anchored_ticks_survive_clock_gaps_and_rediscovery_after_deployment() {
    assert!(Interval::t3(10, 59_999).is_err());
    let every = Interval::t3(10, 60_000).unwrap();
    assert_eq!(every.next(None), Some(10));
    assert_eq!(every.next(Some(5)), Some(10));
    assert_eq!(every.next(Some(10)), Some(60_010));
    assert_eq!(every.next(Some(180_020)), Some(240_010));
    assert_eq!(every.next(Some(u64::MAX)), None);
    let fast = Interval {
        first_ms: 0,
        period_ms: NonZeroU64::new(2).unwrap(),
    };
    assert_eq!(fast.latest(u64::MAX).unwrap().due_ms(), u64::MAX - 1);
    assert!(every.due_after(Some(10), 60_009).is_none());
    assert_eq!(every.due_after(Some(10), 180_020).unwrap().due_ms(), 60_010);
    assert!(every.latest(9).is_none());
    let missed = every.latest(180_020).unwrap();
    assert_eq!(missed.due_ms(), 180_010);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let store = Store::new(root.clone()).unwrap();
    let input = json!({"selected":"scope"});
    assert!(
        missed
            .start(&store, definition("1"), "review", input.clone(), 180_009)
            .is_err()
    );
    let run = missed
        .start(&store, definition("1"), "review", input.clone(), 180_020)
        .unwrap();
    assert!(matches!(
        run.trigger(),
        Trigger::Scheduled { due_ms: 180_010 }
    ));
    let receipt = store.claim(&run).unwrap();
    drop(store);

    let store = Store::new(root).unwrap();
    let later = every.latest(220_000).unwrap();
    let retried = later
        .start(&store, definition("2"), "review", input.clone(), 220_000)
        .unwrap();
    assert_eq!(retried.operation_id(), receipt.operation_id());
    assert!(store.claim(&retried).is_err());
    let separate = later
        .start(&store, definition("2"), "another", input, 220_000)
        .unwrap();
    assert_ne!(separate.key(), retried.key());
}

#[test]
fn fixed_offsets_resolve_the_previous_local_date_and_the_grace_boundary() {
    let daily = Daily::t3("23:59").unwrap();
    assert!(daily.fixed(0, 0).unwrap().is_none());
    assert_eq!(
        daily.fixed(86_400_000, 0).unwrap().unwrap().due_ms(),
        86_340_000
    );
    // Local midnight west of UTC, one minute after the previous local day's tick.
    assert_eq!(
        daily.fixed(3_600_000, -3600).unwrap().unwrap().due_ms(),
        3_540_000
    );
    let morning = Daily::t3("5:45").unwrap();
    assert_eq!(morning.fixed(600_000, 20_700).unwrap().unwrap().due_ms(), 0);
    assert!(morning.fixed(600_001, 20_700).unwrap().is_none());
    assert!(morning.fixed(0, i32::MIN).is_err());
    assert!(morning.fixed(0, 86_400).is_err());
}

#[test]
fn a_daily_schedule_skips_missed_days_and_never_runs_twice_for_a_repeated_hour() {
    for invalid in [
        "24:00",
        "9:6",
        "11:60",
        "+1:00",
        "1:05Z",
        " 1:00",
        "９:０１",
    ] {
        assert!(Daily::t3(invalid).is_err());
    }
    let daily = Daily::t3("01:30").unwrap();
    assert!(daily.latest(1, |_, _, _| Ok(None)).unwrap().is_none());
    let first = |hour, minute, now| {
        assert_eq!((hour, minute), (1, 30));
        assert!(now > 0);
        Ok(Some(LocalDay {
            day: 100,
            due_ms: 10_000,
        }))
    };
    assert!(daily.latest(9_999, first).is_err());
    assert!(daily.latest(610_001, first).unwrap().is_none());
    let tick = daily.latest(610_000, first).unwrap().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().canonicalize().unwrap()).unwrap();
    assert!(
        tick.start(&store, definition("1"), "nightly", Value::Null, 610_001)
            .is_err()
    );
    let run = tick
        .start(&store, definition("1"), "nightly", Value::Null, 610_000)
        .unwrap();
    let second = daily
        .latest(3_610_000, |_, _, _| {
            Ok(Some(LocalDay {
                day: 100,
                due_ms: 3_610_000,
            }))
        })
        .unwrap()
        .unwrap();
    assert!(
        second
            .start(&store, definition("1"), "nightly", Value::Null, 3_610_000)
            .is_err()
    );
    let mut remaining = Vec::new();
    store
        .pending(|run| {
            remaining.push(run.operation_id());
            Ok(())
        })
        .unwrap();
    assert_eq!(remaining, [run.operation_id()]);
}

fn item(id: &str, opened_ms: u64) -> Opened<'_> {
    Opened {
        id,
        opened_ms,
        input: json!({"item":id}),
    }
}

#[test]
fn repeated_and_out_of_order_event_pages_retain_the_first_activation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let scope = "tenant-a";
    let claim = {
        let store = Store::new(root.clone()).unwrap();
        let inbox = Watch::register(&store, "triage", "inbox", scope, 10).unwrap();
        assert!(
            inbox
                .deliver(definition("1"), item("one", 10), 12)
                .unwrap()
                .is_none()
        );
        assert!(inbox.deliver(definition("1"), item("one", 14), 12).is_err());
        let one = inbox
            .deliver(definition("1"), item("one", 14), 18)
            .unwrap()
            .unwrap();
        assert!(matches!(one.trigger(), Trigger::Event {source} if source=="inbox"));
        assert_eq!(one.input(), &json!({"item":"one"}));
        store.claim(&one).unwrap()
    };
    let store = Store::new(root).unwrap();
    let watch = Watch::register(&store, "triage", "inbox", scope, 25).unwrap();
    assert_eq!(watch.since_ms(), 10);
    let older = watch
        .deliver(definition("2"), item("two", 11), 25)
        .unwrap()
        .unwrap();
    assert_ne!(older.key(), claim.key());
    let same = watch
        .deliver(definition("2"), item("one", 14), 25)
        .unwrap()
        .unwrap();
    assert_eq!(same.operation_id(), claim.operation_id());
    assert!(store.claim(&same).is_err());
    let mut changed = item("one", 14);
    changed.input = Value::Null;
    assert!(watch.deliver(definition("2"), changed, 25).is_err());
    let schedule = Watch::register(&store, "triage", "calendar", scope, 11).unwrap();
    let event = schedule
        .deliver(definition("2"), item("one", 14), 25)
        .unwrap()
        .unwrap();
    assert_ne!(event.key(), claim.key());
    assert!(matches!(event.trigger(), Trigger::Event {source} if source=="calendar"));
    let other = Watch::register(&store, "triage", "inbox", "other", 25).unwrap();
    assert!(
        other
            .deliver(definition("2"), item("one", 14), 25)
            .unwrap()
            .is_none()
    );
}

#[test]
fn invalid_scope_clock_and_lost_registration_block_admission() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().canonicalize().unwrap()).unwrap();
    let register = |scope, now| Watch::register(&store, "triage", "inbox", scope, now);
    assert!(register(" ", 10).is_err());
    assert!(Watch::register(&store, "triage", " ", "scope", 10).is_err());
    let watch = register("scope", 10).unwrap();
    assert!(register("scope", 9).is_err());
    let mut other = definition("1");
    other.name = "publish".into();
    assert!(watch.deliver(other, item("one", 11), 12).is_err());
    assert!(watch.deliver(definition("1"), item("", 11), 12).is_err());
    let mut files = std::fs::read_dir(dir.path().join("watches")).unwrap();
    let path = files.next().unwrap().unwrap().path();
    std::fs::write(path, "{}").unwrap();
    assert!(watch.deliver(definition("1"), item("one", 11), 12).is_err());
    assert!(register("scope", 20).is_err());
    store.pending(|_| panic!("no authorized job")).unwrap();
}
