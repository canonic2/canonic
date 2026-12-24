//! Opt-in cache activity and isolated request scheduling.
#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    config::{Layer, Release, Settings},
    models::Resolved,
    policy::Source,
    warming::{self, Choice, Error, Next, Outcome, PRESET, Schedule, Session},
};
use serde_json::{Value, json};
use std::time::Duration;

fn options(
    global: &Value,
    provider: &Value,
    model: &Value,
    prompt: Option<&str>,
) -> Result<Choice, Error> {
    let settings =
        Settings::resolve([Layer::parse(Source::Global, &global.to_string()).expect("fixture")])
            .expect("settings");
    warming::resolve(
        &settings,
        &Resolved {
            provider,
            model,
            variant: None,
            request: Value::Null,
        },
        prompt,
    )
}

fn current(cache: &Value, capabilities: &Value) -> Option<warming::Plan> {
    let layer = Layer::parse(Source::Global, r#"{"warming":true}"#).expect("fixture");
    let settings = Settings::resolve([layer]).expect("settings");
    let model = Resolved {
        provider: &Value::Null,
        model: &json!({"settings":{"cache":cache}}),
        variant: None,
        request: Value::Null,
    };
    warming::resolve_for(
        Release::V2_7_0,
        &settings,
        &model,
        capabilities,
        Some("ping"),
    )
    .expect("valid warming settings")
    .plan
}

#[test]
fn automatic_intervals_require_explicit_caching_and_expire_when_idle() {
    let empty = json!({});
    for unsupported in [
        Value::Null,
        json!(false),
        json!({"implicit":true}),
        json!({"explicit":false}),
    ] {
        assert!(current(&json!({"ttl":"2m"}), &json!({"cache":unsupported})).is_none());
    }
    let model = json!({"cache":{"explicit":{"ttl":["invalid","1h","5m","1.5m"]}}});
    let plan = current(&empty, &model).unwrap();
    assert_eq!(plan.interval(), tick(81));
    assert_eq!(plan.busy_limit(), tick(90));
    let configured = current(&json!({"ttl":"2m"}), &model).unwrap();
    assert_eq!(configured.interval(), tick(108));
    let fallback = json!({"cache":{"explicit":true}});
    let short = json!({"warming":{"duration":"5 minutes"}});
    assert!(current(&short, &fallback).is_none());
    let mut schedule = current(&empty, &fallback).unwrap().schedule();
    schedule.sent(Duration::ZERO, Session::Primary);
    assert_eq!(schedule.next(tick(240), false), Next::Ready);
    assert_eq!(schedule.next(tick(300), false), Next::Inactive);
}

#[test]
fn fixed_intervals_only_expire_on_cache_age_while_waiting_for_busy_work() {
    let timing = json!({"warming":{"interval":"6 minutes"},"ttl":"5m"});
    let plan = current(&timing, &Value::Null).unwrap();
    assert_eq!(plan.busy_limit(), tick(300));
    let mut schedule = plan.schedule();
    schedule.sent(Duration::ZERO, Session::Primary);
    assert_eq!(schedule.next(tick(300), false), Next::At(tick(360)));
    assert_eq!(schedule.next(tick(361), false), Next::Ready);
    schedule.sent(tick(400), Session::Primary);
    assert_eq!(schedule.next(tick(760), true), Next::Inactive);
    let no_ttl = json!({"warming":{"interval":"2 minutes"}});
    let model = json!({"cache":{"explicit":{"ttl":["1m"]}}});
    assert_eq!(current(&no_ttl, &model).unwrap().busy_limit(), tick(300));
}

fn tick(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn schedule() -> Schedule {
    options(
        &json!({"warming":true}),
        &json!({}),
        &json!({}),
        Some("host prompt"),
    )
    .expect("options")
    .plan
    .expect("schedule")
    .schedule()
}

#[test]
fn lifecycle_events_revoke_only_the_source_binding_and_stale_its_transport() {
    use warming::Reaction;
    let mut plan = schedule();
    let here = json!({"directory":"/work","workspaceID":"wrk_live"});
    let mut event = json!({"type":"session.moved","data":{"sessionID":"ses_one",
        "location":{"directory":"/work/part/../","workspaceID":"wrk_live"}}});
    plan.sent(tick(0), Session::Primary);
    let ticket = plan.begin(tick(240), false).unwrap();
    assert_eq!(
        plan.event("ses_one", &here, &event).unwrap(),
        Reaction::Ignore
    );
    event["data"]["location"]["workspaceID"] = "wrk_else".into();
    assert_eq!(
        plan.event("ses_two", &here, &event).unwrap(),
        Reaction::Ignore
    );
    assert!(plan.prompt(&ticket).is_ok());
    assert_eq!(
        plan.event("ses_one", &here, &event).unwrap(),
        Reaction::Stopped
    );
    assert!(matches!(plan.prompt(&ticket), Err(Error::Stale)));
    assert_eq!(plan.next(tick(241), false), Next::Inactive);
    plan.sent(tick(0), Session::Primary);
    event["data"]["location"]["workspaceID"] = "ws_else".into();
    assert!(plan.event("ses_one", &here, &event).is_err());
    assert_eq!(plan.next(tick(240), false), Next::Inactive);
    plan.sent(tick(0), Session::Primary);
    event["data"]["location"]["workspaceID"] = "wrk_else".into();
    event["data"]["location"]["directory"] = "relative".into();
    assert!(plan.event("ses_one", &here, &event).is_err());
    assert_eq!(plan.next(tick(240), false), Next::Inactive);
    for (kind, reaction) in [
        ("session.archived", Reaction::Stopped),
        ("session.deleted", Reaction::Stopped),
        ("session.execution.failed", Reaction::Stopped),
        ("session.execution.interrupted", Reaction::Wake),
        ("session.compaction.failed", Reaction::Wake),
        ("session.step.streamed", Reaction::Wake),
        ("model.updated", Reaction::Refresh),
        ("session.created", Reaction::Ignore),
    ] {
        plan.sent(tick(0), Session::Primary);
        event["type"] = kind.into();
        assert_eq!(plan.event("ses_one", &here, &event).unwrap(), reaction);
        assert_eq!(
            plan.next(tick(240), false) == Next::Inactive,
            reaction == Reaction::Stopped
        );
    }
}

#[test]
fn location_comparison_preserves_root_identity_and_platform_separators() {
    use canonic_agent_kit::opencode::api::session::Move;
    for (left, right, same) in [
        ("/", "/dir/..", true),
        ("/Work", "/work", false),
        (r"/path\file", "/path/file", false),
        (r"C:\root\child", "C:/root/./child/", true),
        (r"C:\root", "D:/root", false),
        (r"\\host\share\..\dir", r"\\host\share\dir", true),
    ] {
        let event = json!({"type":"session.moved","data":{"sessionID":"ses_one","location":{"directory":left}}});
        let destination = Move::from_event(&event).unwrap();
        assert_eq!(
            destination.arrives_at(&json!({"directory":right})).unwrap(),
            same
        );
    }
}

#[test]
fn disabled_and_missing_prompts_never_admit_implicit_instructions() -> Result<(), Error> {
    let empty = json!({});
    assert!(options(&empty, &empty, &empty, None)?.plan.is_none());
    assert!(matches!(
        options(&json!({"warming":true}), &empty, &empty, None),
        Err(Error::Prompt)
    ));
    let global =
        json!({"warming":{"duration":"1 hour","prompt":"configured","interval":"4 minutes"}});
    let disabled = json!({"settings":{"cache":{"warming":false}}});
    let local = json!({"settings":{"cache":{"ttl":"5m","warming":{"interval":"auto"}}}});
    assert!(options(&global, &local, &disabled, None)?.plan.is_none());
    let selected = options(&global, &disabled, &local, Some(PRESET))?
        .plan
        .expect("local override");
    assert_eq!(selected.interval(), tick(270));
    assert_eq!(selected.window(), tick(3600));
    assert_eq!(selected.prompt(), "configured");
    let invalid = json!({"settings":{"cache":{"warming":{"prompt":"unsupported"}}}});
    let choice = options(&global, &empty, &invalid, None)?;
    assert!(choice.ignored_override);
    assert_eq!(choice.plan.expect("global").interval(), tick(240));
    Ok(())
}

#[test]
fn lifetime_selection_and_impossible_windows() -> Result<(), Error> {
    let global = json!({"warming":true});
    let provider = json!({"settings":{"cache":{"ttl":"1h"}}});
    let empty = json!({});
    assert!(
        options(&global, &provider, &empty, Some(PRESET))?
            .plan
            .is_none()
    );
    let model = json!({"settings":{"cache":{"ttl":"5000ms"}}});
    let chosen = options(&global, &provider, &model, Some(PRESET))?
        .plan
        .expect("short ttl");
    assert_eq!(chosen.interval(), Duration::from_millis(4500));
    for invalid in [
        "5e3ms",
        "1.5m",
        "1 h",
        " 1s",
        "+5s",
        "1 minute",
        "18446744073709551615d",
    ] {
        let bad = json!({"settings":{"cache":{"ttl":invalid}}});
        assert!(matches!(
            options(&global, &provider, &bad, Some(PRESET)),
            Err(Error::Timing)
        ));
    }
    for interval in [
        "0s",
        "-1s",
        "30 minutes",
        "30 days",
        "NaNs",
        "infinite",
        "3",
    ] {
        let custom = json!({"warming":{"interval":interval}});
        assert!(matches!(
            options(&custom, &empty, &empty, Some(PRESET)),
            Err(Error::Timing)
        ));
    }
    Ok(())
}

#[test]
fn native_duration_units_work_in_inherited_model_overrides() -> Result<(), Error> {
    let global = json!({"warming":{"duration":"1 week","interval":"1 minute","prompt":"approved"}});
    for (text, expected) in [
        ("500 millis", Duration::from_millis(500)),
        ("2.5 seconds", Duration::from_millis(2500)),
        ("1 micro", Duration::from_micros(1)),
        ("10 nanos", Duration::from_nanos(10)),
    ] {
        let model = json!({"settings":{"cache":{"warming":{"interval":text}}}});
        let choice = options(&global, &json!({}), &model, None)?;
        assert!(!choice.ignored_override);
        let plan = choice.plan.expect("selected plan");
        assert_eq!(plan.interval(), expected);
        assert_eq!(plan.window(), Duration::from_hours(168));
    }
    Ok(())
}

#[test]
fn only_ordinary_sends_extend_the_window_and_failures_do_not_retry_early() -> Result<(), Error> {
    let mut warm = schedule();
    assert_eq!(warm.next(tick(0), false), Next::Inactive);
    warm.sent(tick(0), Session::Primary);
    for i in 1..=7 {
        let now = tick(240 * i);
        assert_eq!(warm.next(now.saturating_sub(tick(1)), false), Next::At(now));
        assert!(warm.begin(now, true).is_none());
        let ticket = warm.begin(now, false).expect("due");
        assert_eq!(warm.prompt(&ticket)?, "host prompt");
        assert_eq!(warm.next(now, false), Next::Busy);
        warm.finish(
            ticket,
            if i == 1 {
                Outcome::Failed
            } else {
                Outcome::Unreported
            },
        )?;
    }
    assert_eq!(warm.next(tick(1700), false), Next::At(tick(1800)));
    assert_eq!(warm.next(tick(1800), false), Next::Inactive);
    Ok(())
}

#[test]
fn busy_generations_wait_only_until_expiry() -> Result<(), Error> {
    let mut warm = options(
        &json!({"warming":true}),
        &json!({"settings":{"cache":{"ttl":"5m"}}}),
        &json!({}),
        Some(PRESET),
    )?
    .plan
    .expect("short cache")
    .schedule();
    warm.sent(tick(0), Session::Primary);
    assert_eq!(warm.next(tick(270), true), Next::Busy);
    let ticket = warm.begin(tick(285), false).expect("not expired");
    warm.finish(
        ticket,
        Outcome::Usage {
            read: 2,
            written: 2,
        },
    )?;
    assert_eq!(warm.next(tick(555), true), Next::Busy);
    assert!(warm.begin(tick(585), false).is_none());
    assert_eq!(warm.next(tick(590), false), Next::Inactive);
    Ok(())
}

#[test]
fn waiting_uses_a_finite_fallback_and_never_reopens_after_expiry() {
    let mut warm = schedule();
    warm.sent(tick(50), Session::Primary);
    assert_eq!(warm.next(tick(270), true), Next::At(tick(290)));
    assert_eq!(warm.wait_deadline(), None);
    assert_eq!(warm.next(tick(293), true), Next::Busy);
    assert_eq!(warm.wait_deadline(), Some(tick(350)));
    assert!(warm.begin(tick(350), false).is_none());
    assert_eq!(warm.wait_deadline(), None);
    assert_eq!(warm.next(tick(351), false), Next::Inactive);
    warm.sent(tick(400), Session::Primary);
    assert_eq!(warm.next(tick(640), true), Next::Busy);
    assert_eq!(warm.next(tick(655), false), Next::Ready);
    assert_eq!(warm.wait_deadline(), None);
    assert_eq!(warm.next(tick(650), false), Next::Inactive);
    warm.sent(tick(700), Session::Primary);
    assert_eq!(warm.next(tick(1010), false), Next::Ready);
}

#[test]
fn only_the_exact_transient_hook_preserves_the_ticket_and_miss_accounting() -> Result<(), Error> {
    let mut warm = schedule();
    let prompt = json!({"role":"user","content":[{"type":"text","text":"host prompt"}]});
    warm.observe(tick(0), Session::Primary, &[]);
    let ticket = warm.begin(tick(240), false).unwrap();
    warm.observe(tick(241), Session::Primary, std::slice::from_ref(&prompt));
    warm.finish(
        ticket,
        Outcome::usage(&json!({"text":"discard","tokens":{"cache":{"read":0,"write":1}}})),
    )?;
    assert_eq!(warm.next(tick(480), false), Next::Inactive);
    for message in [
        json!({"role":"assistant","content":prompt["content"]}),
        json!({"role":"user","content":[prompt["content"][0],{"type":"file"}]}),
        json!({"role":"user","content":[{"type":"text","text":"host prompt!"}]}),
    ] {
        warm.observe(tick(500), Session::Primary, &[message]);
        assert_eq!(warm.next(tick(520), false), Next::At(tick(740)));
        warm.stop();
    }
    warm.sent(tick(800), Session::Primary);
    warm.observe(tick(801), Session::Archived, &[prompt]);
    assert_eq!(warm.next(tick(1040), false), Next::Inactive);
    Ok(())
}

#[test]
fn late_foreign_and_archived_receipts_do_not_disable_new_work() -> Result<(), Error> {
    let mut left = schedule();
    let mut right = schedule();
    left.sent(tick(0), Session::Primary);
    right.sent(tick(0), Session::Primary);
    let old = left.begin(tick(240), false).expect("older attempt");
    let foreign = right.begin(tick(240), false).expect("another session");
    left.sent(tick(250), Session::Primary);
    let current = left.begin(tick(490), false).expect("fresh attempt");
    let miss = Outcome::usage(&json!({"cache":{"read":1,"write":2}}));
    assert_eq!(
        miss,
        Outcome::usage(&json!({"cache_read_input_tokens":1,"cache_creation_input_tokens":2}))
    );
    assert_eq!(
        Outcome::usage(&json!({"cache":{"write":5}})),
        Outcome::Unreported
    );
    assert_eq!(left.finish(old, miss), Err(Error::Stale));
    assert_eq!(left.finish(foreign, miss), Err(Error::Stale));
    left.finish(current, miss)?;
    assert_eq!(left.next(tick(730), false), Next::Inactive);
    for state in [Session::Subagent, Session::Archived] {
        left.sent(tick(800), Session::Primary);
        left.sent(tick(805), state);
        assert_eq!(left.next(tick(1100), false), Next::Inactive);
    }
    right.stop();
    assert_eq!(right.next(tick(1110), false), Next::Inactive);
    Ok(())
}

#[cfg(feature = "sessions")]
#[test]
fn one_transient_request_never_mutates_the_context() -> Result<(), Error> {
    use canonic_agent_kit::sessions::inference::{Format, Request};
    for (wire, field) in [
        (Format::ChatCompletions, "messages"),
        (Format::Messages, "messages"),
        (Format::Responses, "input"),
        (Format::GenerateContent, "contents"),
    ] {
        let original = Request::new(wire, "review", Some("host system"), "previous", 16, &[])
            .expect("request");
        let before = original.body().clone();
        let mut warm = schedule();
        warm.sent(tick(0), Session::Primary);
        assert_eq!(
            warm.run_once(tick(239), false, &original, |_| panic!("early"))?,
            None
        );
        let outcome = warm.run_once(tick(240), false, &original, |body| {
            let original_len = before[field].as_array().expect("history").len();
            let turns = body[field].as_array().expect("transient");
            assert_eq!(turns.len(), original_len + 1);
            let added = &turns[original_len];
            assert_eq!(added["role"], "user");
            let content = if wire == Format::GenerateContent {
                &added["parts"][0]["text"]
            } else {
                &added["content"]
            };
            assert_eq!(content, "host prompt");
            Outcome::Unreported
        })?;
        assert_eq!(outcome, Some(Outcome::Unreported));
        assert_eq!(original.body(), &before);
    }
    Ok(())
}
