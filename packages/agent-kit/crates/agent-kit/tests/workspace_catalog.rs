#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::{
    Binding,
    workspace::catalog::{Catalog, Policy, Reply},
};
use std::{
    num::NonZeroU8,
    time::{Duration, Instant},
};

fn binding() -> Binding {
    Binding {
        agent: "local-1".into(),
        account: "acme".into(),
        workspace: "workspace".into(),
        environment: "staging".into(),
    }
}

fn listing() -> Catalog<&'static str> {
    Catalog::new(binding(), "/project".into(), Policy::T3).expect("valid workspace")
}

#[test]
fn only_the_newest_scan_can_publish_even_when_reloads_share_a_timestamp() {
    let now = Instant::now();
    let mut catalog = listing();
    let first = catalog.due(now).unwrap();
    assert_eq!(first.binding().agent, "local-1");
    assert_eq!(first.binding().environment, "staging");
    assert_eq!(first.cwd(), "/project");
    assert!(!first.fresh());
    assert_eq!(catalog.next_check(now), None);
    assert!(catalog.due(now).is_none());
    let second = catalog.after_send(" /ReLoAd-skills\t", now).unwrap();
    let third = catalog.after_send("/reload-PLUGINS", now).unwrap();
    assert!(third.fresh());
    assert!(!catalog.finish(&second, Reply::Failed, now));
    assert!(!catalog.finish(&first, Reply::Complete("old"), now));
    assert_eq!(catalog.current(now), None);
    assert!(catalog.finish(&third, Reply::Complete("new"), now));
    assert!(!catalog.finish(&third, Reply::Complete("duplicate"), now));
    for message in [
        "please /reload-skills",
        "/reload-plugins now",
        "/reload-skills-other",
        "`/reload-skills`",
        "/reload-skills\n/reload-plugins",
    ] {
        assert!(catalog.after_send(message, now).is_none());
        assert_eq!(catalog.current(now), Some(&"new"));
    }
}

#[test]
fn a_reply_cannot_move_across_directories_or_a_reopened_workspace() {
    let now = Instant::now();
    let old = listing().refresh(now);
    let other = Catalog::<()>::new(binding(), "/other".into(), Policy::T3)
        .unwrap()
        .refresh(now);
    let mut catalog = listing();
    let pending = catalog.refresh(now);
    assert!(!catalog.finish(&other, Reply::Complete("neighbor"), now));
    assert!(!catalog.finish(&old, Reply::Complete("previous"), now));
    assert!(catalog.finish(&pending, Reply::Complete("current"), now));
    assert_eq!(catalog.current(now), Some(&"current"));
}

#[test]
fn pending_fallback_and_failed_scans_back_off_without_exposing_commands() {
    let mut now = Instant::now();
    let mut catalog = listing();
    let mut scan = catalog.refresh(now);
    for (reply, pending) in [(Reply::StillScanning, true), (Reply::OtherDirectory, false)] {
        assert!(catalog.scanning());
        assert!(catalog.finish(&scan, reply, now));
        assert_eq!(catalog.scanning(), pending);
        assert_eq!(catalog.current(now), None);
        assert_eq!(catalog.next_check(now), Some(Duration::from_secs(10)));
        assert!(catalog.due(now + Duration::from_secs(9)).is_none());
        now += Duration::from_secs(10);
        scan = catalog.due(now).unwrap();
        assert!(scan.fresh());
    }
    assert!(catalog.finish(&scan, Reply::StillScanning, now));
    assert!(!catalog.scanning());
    assert_eq!(catalog.next_check(now), Some(Duration::from_mins(5)));
    assert!(catalog.due(now + Duration::from_secs(299)).is_none());
    now += Duration::from_mins(5);
    let next = catalog.due(now).unwrap();
    assert!(catalog.finish(&next, Reply::Failed, now));
    assert_eq!(catalog.next_check(now), Some(Policy::T3.cooldown));
    catalog.invalidate();
    let retry = catalog.due(now).unwrap();
    assert!(!retry.fresh());
    assert!(catalog.finish(&retry, Reply::Complete("ready"), now));
    assert_eq!(catalog.current(now), Some(&"ready"));
}

#[test]
fn explicit_refresh_and_snapshot_loss_lift_delays_and_invalidate_pending_work() {
    let now = Instant::now();
    let mut catalog = listing();
    let first = catalog.due(now).unwrap();
    assert!(catalog.finish(&first, Reply::Failed, now));
    let forced = catalog.refresh(now);
    assert!(forced.fresh());
    catalog.invalidate();
    assert!(!catalog.finish(&forced, Reply::Complete("discard"), now));
    let next = catalog.due(now).unwrap();
    assert!(catalog.finish(&next, Reply::Complete("ready"), now));
    catalog.invalidate();
    assert_eq!(catalog.current(now), None);
    assert!(catalog.due(now).is_some());
}

#[test]
fn expiration_counts_from_submission_including_empty_and_slow_responses() {
    let now = Instant::now();
    let policy = Policy {
        lifetime: Duration::from_secs(8),
        cooldown: Duration::from_secs(1),
        attempts: NonZeroU8::MIN,
    };
    let mut catalog = Catalog::new(binding(), "/acme".into(), policy).unwrap();
    let first = catalog.due(now).unwrap();
    let later = now + Duration::from_secs(7);
    assert!(catalog.finish(&first, Reply::Complete(Vec::<String>::new()), later));
    assert_eq!(catalog.current(later).unwrap().len(), 0);
    assert_eq!(catalog.next_check(later), Some(Duration::from_secs(1)));
    let expiry = now + policy.lifetime;
    assert!(catalog.current(expiry).is_none());
    let second = catalog.due(expiry).unwrap();
    let late = expiry + policy.lifetime;
    assert!(catalog.finish(&second, Reply::Complete(vec!["stale".into()]), late));
    assert!(catalog.current(late).is_none());
    let third = catalog.due(late).unwrap();
    assert!(catalog.finish(&third, Reply::Failed, late));
    assert_eq!(catalog.next_check(late), Some(policy.lifetime));
}

#[test]
fn invalid_scope_or_timing_never_opens_a_catalog() {
    let mut invalid = binding();
    invalid.account.clear();
    assert!(Catalog::<()>::new(invalid, "/acme".into(), Policy::T3).is_err());
    for cwd in ["", "   ", "/acme\0"] {
        assert!(Catalog::<()>::new(binding(), cwd.into(), Policy::T3).is_err());
    }
    let invalid = Policy {
        cooldown: Duration::ZERO,
        ..Policy::T3
    };
    assert!(Catalog::<()>::new(binding(), "/acme".into(), invalid).is_err());
}
