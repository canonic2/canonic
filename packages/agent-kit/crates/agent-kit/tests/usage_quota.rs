//! Observation and aggregation with synthetic account keys and response bodies.
use canonic_agent_kit::usage::quota::{
    Error, Identity, Kind, Member, Snapshot, Status, Update, Window, decode_http, pool,
};
use serde_json::{Value, json};
use std::num::NonZeroU32;

#[test]
fn revoking_usage_discards_windows_and_retires_probes_across_reauthorization() {
    use canonic_agent_kit::usage::quota::access::{Access, Monitor};
    let mut local = Monitor::default();
    let mut remote = Monitor::default();
    assert_eq!(local.access(), Access::Unanswered);
    assert!(local.ticket().is_none());
    assert!(local.set_access(Access::Allowed));
    assert!(remote.set_access(Access::Allowed));
    let first = local.ticket().unwrap();
    let foreign = remote.ticket().unwrap();
    assert!(!local.set_access(Access::Allowed));
    assert_eq!(
        local.apply(&first, 1, Update::Read(vec![session(30.0)])),
        Ok(true)
    );
    assert_eq!(local.apply(&foreign, 2, Update::NoAccess), Ok(false));
    assert_eq!(local.snapshot().unwrap().windows().count(), 1);

    assert!(local.set_access(Access::Denied));
    assert!(local.ticket().is_none());
    assert!(local.snapshot().is_none());
    assert_eq!(local.apply(&first, 3, Update::Failed), Ok(false));
    assert!(local.set_access(Access::Allowed));
    assert_eq!(
        local.apply(&first, 4, Update::Read(vec![session(90.0)])),
        Ok(false)
    );
    assert_eq!(local.snapshot().unwrap().windows().count(), 0);
    let current = local.ticket().unwrap();
    assert_eq!(local.apply(&current, 1, Update::NoAccess), Ok(true));
    assert_eq!(local.snapshot().unwrap().status(), Status::NoAccess);
    assert_eq!(local.access(), Access::Allowed);
    assert!(local.set_access(Access::Unanswered));
    assert!(local.snapshot().is_none());
}

#[cfg(feature = "t3-links")]
#[path = "usage_quota/accounts.rs"]
mod accounts;
#[cfg(feature = "t3-links")]
#[path = "usage_quota/sources.rs"]
mod sources;

fn account() -> Value {
    json!({
        "id":"acme","label":"Acme plan","providerInstanceId":"work",
        "windows":[{"id":"cap","kind":"monthly","label":"Budget","usedPercent":37.5,
                    "resetsAt":"2027-01-01T00:00:00Z"}]
    })
}

fn body(rows: &[Value]) -> Vec<u8> {
    serde_json::to_vec(&json!({"version":1, "accounts":rows, "future":true})).expect("response")
}

fn close(value: f64, expected: f64) {
    assert!((value - expected).abs() < 1e-9, "{value} != {expected}");
}

fn session(used: f64) -> Window {
    Window::new("session", Kind::Session, used)
}

fn snapshot(windows: Vec<Window>) -> Snapshot {
    let mut view = Snapshot::default();
    assert!(view.apply(10, Update::Read(windows)).expect("snapshot"));
    view
}

fn member<'a>(view: &'a Snapshot, workspace: &'a str) -> Member<'a> {
    Member {
        identity: Identity::Shared {
            provider: "acme",
            workspace,
            account: "one",
        },
        snapshot: view,
        slot: "session",
        capacity: None,
        requires: None,
    }
}

#[test]
fn bound_and_unbound_accounts_use_the_callers_clock_once_per_supplied_reset() {
    let bytes = body(&[
        account(),
        json!({
            "id":"other","label":"Acme plan","windows":[
                {"id":"cap","kind":"weekly","label":"Plan","usedPercent":0}
            ]
        }),
    ]);
    let mut parses = 0;
    let mut accounts = decode_http(&bytes, bytes.len(), |iso| {
        parses += 1;
        (iso == "2027-01-01T00:00:00Z").then_some(1_798_761_600_000)
    })
    .expect("version 1");
    assert_eq!(parses, 1);
    let unbound = accounts.pop().expect("second");
    assert!(unbound.provider_instance_id.is_none());
    assert_eq!(unbound.windows[0].resets_at, None);
    let bound = accounts.pop().expect("first");
    assert_eq!(bound.provider_instance_id.as_deref(), Some("work"));
    let view = snapshot(bound.windows);
    let window = view.window("cap").expect("monthly window");
    assert_eq!(window.kind, Kind::Monthly);
    assert_eq!(window.resets_at, Some(1_798_761_600_000));
    close(window.used_percent, 37.5);
}

#[test]
fn oversized_future_malformed_and_ambiguous_inputs_are_rejected_privately() {
    let bytes = body(&[account()]);
    assert!(matches!(
        decode_http(&bytes, bytes.len() - 1, |_| panic!()),
        Err(Error::Size)
    ));
    assert!(matches!(
        decode_http(&bytes, bytes.len(), |_| None),
        Err(Error::Reset)
    ));
    assert!(matches!(
        decode_http(br#"{"version":2,"accounts":[]}"#, 100, |_| None),
        Err(Error::Version)
    ));
    let bad = |rows: &[Value]| {
        decode_http(&body(rows), 4096, |_| Some(100))
            .err()
            .expect("reject")
    };
    assert_eq!(bad(&[account(), account()]), Error::Duplicate);
    assert_eq!(bad(&[json!(["id", "name", "instance", []])]), Error::Format);
    assert!(matches!(
        decode_http(b"[1,[]]", 6, |_| None),
        Err(Error::Format)
    ));
    let mut row = account();
    let first = row["windows"][0].clone();
    row["windows"].as_array_mut().expect("windows").push(first);
    assert_eq!(bad(&[row]), Error::Duplicate);
    for (path, value) in [
        ("/id", json!("  ")),
        ("/providerInstanceId", Value::Null),
        ("/windows/0/label", json!("a\nb")),
        ("/windows/0/usedPercent", json!(101)),
        ("/windows/0/usedPercent", json!(-0.01)),
        ("/windows/0/kind", json!("private")),
        ("/windows/0/resetsAt", Value::Null),
    ] {
        let mut row = account();
        *row.pointer_mut(path).expect("path") = value;
        let error = bad(&[row]);
        assert!(!format!("{error:?} {error}").contains("private"));
    }
}

#[test]
fn sparse_and_failed_reads_never_refresh_unrelated_or_revoked_windows() {
    let mut view = snapshot(vec![session(30.0), Window::new("week", Kind::Weekly, 60.0)]);
    let failed = view.apply(11, Update::Changed(vec![session(20.0), session(90.0)]));
    assert_eq!(failed, Err(Error::Duplicate));
    assert_eq!(view.checked_at(), Some(10));
    assert_eq!(
        view.apply(11, Update::Read(vec![session(f64::NAN)])),
        Err(Error::Invalid)
    );
    close(
        view.window("session").expect("preserved").used_percent,
        30.0,
    );
    assert_eq!(view.apply(11, Update::Failed), Ok(true));
    assert_eq!(view.status(), Status::Failed);
    assert!(view.stale("week"));
    assert_eq!(
        view.apply(12, Update::Changed(vec![session(50.0)])),
        Ok(true)
    );
    assert_eq!(view.observed_at("week"), Some(10));
    assert!(view.stale("week"));
    assert!(!view.stale("session"));
    assert_eq!(view.apply(11, Update::Read(vec![])), Ok(false));
    assert_eq!(view.apply(12, Update::Read(vec![])), Ok(false));
    assert_eq!(view.windows().count(), 2);
    assert_eq!(view.apply(13, Update::NoAccess), Ok(true));
    assert_eq!(view.status(), Status::NoAccess);
    assert_eq!(view.windows().count(), 0);
    assert_eq!(view.observed_at("session"), None);
    assert_eq!(
        view.apply(14, Update::Changed(vec![session(20.0)])),
        Ok(true)
    );
    assert!(view.window("week").is_none());
    assert_eq!(view.apply(15, Update::Unsupported), Ok(true));
    assert_eq!(view.status(), Status::Unsupported);
    assert_eq!(view.windows().count(), 0);
}

#[test]
fn only_confirmed_shared_accounts_coalesce_by_workspace_and_slot_time() {
    let mut old = snapshot(vec![session(90.0)]);
    let mut newer = snapshot(vec![]);
    newer
        .apply(11, Update::Changed(vec![session(30.0)]))
        .expect("second login");
    old.apply(
        12,
        Update::Changed(vec![Window::new("week", Kind::Weekly, 50.0)]),
    )
    .expect("unrelated");
    let local = |environment| Member {
        identity: Identity::Local {
            environment,
            source: "quota",
            account: "one",
        },
        ..member(&old, "unused")
    };
    let reports = [
        member(&newer, "a"),
        member(&old, "a"),
        member(&old, "b"),
        local("left"),
        local("right"),
    ];
    for order in [
        reports,
        [reports[1], reports[0], reports[2], reports[3], reports[4]],
    ] {
        let result = pool(order, 20).expect("pool");
        assert_eq!(result.members.len(), 4);
        assert_eq!(result.measured, 4);
        close(result.used_percent.expect("average"), 75.0);
    }
    newer
        .apply(13, Update::Read(vec![]))
        .expect("explicit removal");
    let result = pool([member(&old, "a"), member(&newer, "a")], 20).expect("pool");
    assert_eq!(result.used_percent, None);
    assert_eq!(result.measured, 0);
    assert!(pool([member(&old, "  ")], 20).is_err());
}

#[test]
fn weighted_resets_and_pace_exclude_missing_evidence_and_untimed_members() {
    let mut window = session(25.0);
    window.duration_minutes = Some(5);
    window.resets_at = Some(120_100);
    let left = snapshot(vec![window]);
    let mut other = session(100.0);
    other.resets_at = Some(30_100);
    let right = snapshot(vec![other]);
    let mut stale = snapshot(vec![session(100.0)]);
    stale.apply(30, Update::Failed).expect("failed");
    let small = Member {
        capacity: NonZeroU32::new(1),
        ..member(&left, "small")
    };
    let big = Member {
        capacity: NonZeroU32::new(5),
        ..member(&right, "big")
    };
    let result = pool([small, big, member(&stale, "stale")], 100).expect("pool");
    assert!(result.weighted);
    assert_eq!(result.measured, 2);
    assert_eq!(result.members.len(), 3);
    close(result.used_percent.expect("weighted"), 87.5);
    let pace = result.pace.expect("timed");
    assert_eq!(pace.members, 1);
    close(pace.elapsed_percent, 60.0);
    close(pace.used_percent, 25.0);
    assert_eq!(result.resets[0].at, 30_100);
    close(result.resets[0].restores_percent, 500.0 / 6.0);
    let unknown = pool([member(&left, "small"), big], 100).expect("unknown");
    assert!(!unknown.weighted);
    close(unknown.used_percent.expect("equal"), 62.5);
    let expired = pool([small, big], 30_100).expect("expired");
    assert_eq!(expired.measured, 1);
    close(expired.used_percent.expect("measured"), 25.0);
}

#[test]
fn a_required_weekly_cap_changes_availability_without_manufacturing_a_reset() {
    for (used, own, other, expected) in [
        (40.0, Some(50), Some(60), Some((60, 100.0))),
        (40.0, Some(60), Some(50), Some((50, 60.0))),
        (100.0, Some(60), Some(50), Some((60, 100.0))),
        (40.0, None, Some(50), None),
        (40.0, Some(50), None, None),
    ] {
        let mut window = session(used);
        window.resets_at = own;
        window.duration_minutes = Some(5);
        let mut week = Window::new("week", Kind::Weekly, 100.0);
        week.resets_at = other;
        let view = snapshot(vec![window, week]);
        let report = Member {
            requires: Some("week"),
            ..member(&view, "a")
        };
        let result = pool([report], 20).expect("pool");
        close(result.used_percent.expect("blocked"), 100.0);
        assert!(result.pace.is_none());
        if let Some((at, refill)) = expected {
            assert_eq!(result.resets[0].at, at);
            close(result.resets[0].restores_percent, refill);
        } else {
            assert!(result.resets.is_empty());
        }
    }
}

#[test]
fn model_scopes_overages_and_elapsed_clocks_are_independent_of_authorization() {
    let mut window = session(100.0);
    window.models = Some(["model".into()].into());
    window.providers = Some(["custom".into()].into());
    window.resets_at = Some(100);
    assert!(window.applies_to("custom", "model"));
    assert!(!window.applies_to("custom", "other"));
    assert!(!window.applies_to("other", "model"));
    assert!(window.exhausted(99));
    assert!(!window.exhausted(100));
    window.overage_allowed = true;
    assert!(!window.exhausted(99));
    let view = snapshot(vec![window]);
    let report = Member {
        requires: Some("missing"),
        ..member(&view, "a")
    };
    assert_eq!(pool([report], 99).expect("unknown").measured, 0);
}

#[cfg(feature = "relay")]
#[test]
fn codex_event_preserves_native_seconds_and_converts_only_the_selected_bucket() {
    use canonic_agent_kit::codex::accounts::{Client, Event};
    let mut client = Client::attached().expect("attached");
    let event = client.receive(json!({"method":"account/rateLimits/updated","params":{
        "rateLimits":{"limitId":"native","primary":{"usedPercent":40,"windowDurationMins":300,"resetsAt":123}}
    }})).expect("event");
    let Event::Limits(limits) = event else {
        panic!("expected limits")
    };
    let mut slot = limits.current().primary.expect("slot");
    let normalized = Window::from_codex("primary", Kind::Session, slot).expect("window");
    assert_eq!(slot.resets_at, Some(123));
    assert_eq!(normalized.resets_at, Some(123_000));
    assert_eq!(normalized.duration_minutes, Some(300));
    slot.resets_at = Some(i64::MAX);
    assert!(matches!(
        Window::from_codex("primary", Kind::Session, slot),
        Err(Error::Reset)
    ));
}
