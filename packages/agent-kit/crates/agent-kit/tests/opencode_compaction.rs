#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    compaction::{
        Action, Binding, Boundary, Engine, Error, Exchange, Job, Policy, Replacement, Strategy,
        Usage, Window,
    },
    config::{Layer, Settings},
    policy::Source,
};
use serde_json::{Value, json};

fn model(name: &str) -> Binding {
    Binding {
        provider: "local".into(),
        model: name.into(),
        scope: "team".into(),
    }
}

fn exchange(id: &str, tokens: u64) -> Exchange {
    Exchange {
        id: id.into(),
        tokens,
        body: json!({"id":id,"content":"a long exchange"}),
        reduced: Some(json!(id)),
    }
}

fn history() -> Engine {
    let mut state = Engine::new("team".into()).expect("engine");
    for name in ["one", "two", "three"] {
        state.record(exchange(name, 20)).expect("record");
    }
    state
}

fn usage(route: &Binding, total: u64) -> Usage<'_> {
    Usage {
        route,
        strategy: Strategy::Summary,
        window: Window {
            input: Some(100),
            context: Some(120),
        },
        total,
        fixed: 1,
    }
}

fn preset() -> Policy {
    let mut policy = Policy::preset().with_reserve(20);
    policy.keep = 40;
    policy
}

fn start(action: Action) -> Job {
    let Action::Prepare(job) = action else {
        panic!("expected a compaction request")
    };
    job
}

fn configured(value: &Value) -> Result<Policy, Error> {
    let settings =
        Settings::resolve([
            Layer::parse(Source::Global, &json!({"compaction":value}).to_string()).expect("layer"),
        ])
        .expect("settings");
    Policy::configured(&settings)
}

#[test]
fn percentages_use_the_lower_limit_and_token_overrides_respect_unknown_windows() {
    let window = Window {
        input: Some(100_000),
        context: Some(80_000),
    };
    let policy =
        configured(&json!({"auto":false,"background":false,"keep":{"tokens":7},"buffer":"12.5%"}))
            .unwrap();
    assert!(!policy.automatic && !policy.background);
    assert_eq!(policy.keep, 7);
    assert_eq!(policy.threshold(window), Some(70_000));
    assert_eq!(policy.threshold(Window::default()), None);
    assert_eq!(policy.with_reserve(80_000).threshold(window), Some(64_000));
    assert_eq!(
        Policy::preset().preparation(
            Window {
                input: Some(1_000_000),
                context: None
            },
            200_000
        ),
        Some(790_000)
    );
    assert_eq!(
        preset().preparation(usage(&model("small"), 20).window, 20),
        Some(50)
    );
    for bad in [
        json!("0%"),
        json!("100%"),
        json!("1.%"),
        json!("12.5"),
        json!(-5),
        json!(false),
    ] {
        assert!(configured(&json!({"buffer":bad})).is_err());
    }
    let provider = json!({"compaction":{"type":"native"}});
    assert_eq!(
        Strategy::select(&provider, &Value::Null).unwrap(),
        Strategy::Native
    );
    assert_eq!(
        Strategy::select(&provider, &json!({"compaction":{"type":"summary"}})).unwrap(),
        Strategy::Summary
    );
}

#[test]
fn small_windows_and_fractional_reserves_use_the_native_ceiling() {
    let window = |n| Window {
        input: None,
        context: Some(n),
    };
    let preset = Policy::preset();
    for (limit, threshold) in [
        (1, 1),
        (16_000, 13_600),
        (31_999, 27_200),
        (32_000, 16_000),
        (128_000, 108_800),
    ] {
        assert_eq!(preset.threshold(window(limit)), Some(threshold));
    }
    let fraction = configured(&json!({"buffer":"12.5%"})).unwrap();
    assert_eq!(fraction.threshold(window(100)), Some(87));
    assert_eq!(fraction.threshold(window(99)), Some(87));
    let rounded = configured(&json!({"buffer":"99.999%"})).unwrap();
    assert_eq!(rounded.threshold(window(100)), Some(85));
    assert_eq!(preset.with_reserve(0).threshold(window(100)), Some(100));
}

#[test]
fn manual_requests_merge_before_pending_input_even_with_automatic_work_disabled() {
    let mut engine = history();
    let route = model("m");
    let mut policy = preset();
    policy.automatic = false;
    assert_eq!(engine.request("msg_1").unwrap(), "msg_1");
    assert_eq!(engine.request("msg_2").unwrap(), "msg_1");
    let now = usage(&route, 30);
    let job = start(engine.advance(&policy, &now, Boundary::Pending).unwrap());
    assert!(!job.background());
    assert_eq!(job.messages().len(), 3);
    assert!(matches!(
        engine.advance(&policy, &now, Boundary::Pending).unwrap(),
        Action::Wait
    ));
    assert_eq!(engine.record(exchange("blocked", 20)), Err(Error::Busy));
    engine
        .complete(&job, Replacement::Summary("approved".into()))
        .unwrap();
    assert!(
        matches!(engine.advance(&policy,&now,Boundary::Pending).unwrap(),Action::Applied{manual:Some(id),recovering:false} if id=="msg_1")
    );
    let view = engine.context(&route).unwrap();
    assert!(matches!(view.checkpoint,Some(Replacement::Summary(text)) if text=="approved"));
    assert_eq!(view.messages, vec![&json!("two"), &json!("three")]);
    let mut restored = Engine::restore("team", engine.snapshot().unwrap()).unwrap();
    assert_eq!(restored.request("msg_2").unwrap(), "msg_1");
    assert!(matches!(
        restored.advance(&policy, &now, Boundary::Pending).unwrap(),
        Action::Proceed
    ));
    assert!(Engine::restore("different", engine.snapshot().unwrap()).is_err());
    restored.request("msg_3").unwrap();
    let next = start(restored.advance(&policy, &now, Boundary::Pending).unwrap());
    assert!(matches!(next.checkpoint(),Some(Replacement::Summary(text)) if text=="approved"));
}

#[test]
fn held_summaries_wait_for_the_threshold_and_keep_new_work_exact() {
    let route = model("m");
    let mut engine = history();
    let policy = preset();
    assert!(matches!(
        engine
            .advance(&policy, &usage(&route, 20), Boundary::Response)
            .unwrap(),
        Action::Proceed
    ));
    let job = start(
        engine
            .advance(&policy, &usage(&route, 50), Boundary::Response)
            .unwrap(),
    );
    assert!(job.background());
    engine
        .complete(&job, Replacement::Summary("held".into()))
        .unwrap();
    engine.record(exchange("new", 25)).unwrap();
    assert!(matches!(
        engine
            .advance(&policy, &usage(&route, 75), Boundary::Response)
            .unwrap(),
        Action::Proceed
    ));
    let archive = engine.snapshot().unwrap();
    assert!(!archive.to_string().contains("held"));
    assert!(engine.context(&route).unwrap().checkpoint.is_none());
    assert!(matches!(
        engine
            .advance(&policy, &usage(&route, 80), Boundary::Pending)
            .unwrap(),
        Action::Applied { .. }
    ));
    let view = engine.context(&route).unwrap();
    assert_eq!(view.messages.len(), 3);
    assert_eq!(view.messages[2], &exchange("new", 25).body);
    assert!(
        engine
            .complete(&job, Replacement::Summary("stale".into()))
            .is_err()
    );
    let mut restored = Engine::restore("team", archive).unwrap();
    assert!(
        !start(
            restored
                .advance(&policy, &usage(&route, 80), Boundary::Pending)
                .unwrap()
        )
        .background()
    );
}

#[test]
fn native_items_remain_exact_on_their_route_and_disappear_on_a_switch() {
    let mut engine = history();
    let route = model("m");
    let mut now = usage(&route, 80);
    now.strategy = Strategy::Native;
    let policy = preset();
    let job = start(engine.advance(&policy, &now, Boundary::Response).unwrap());
    let settings = Settings::resolve([Layer::parse(
        Source::Global,
        r#"{"agents":{"compaction":{"model":"local/fast"}}}"#,
    )
    .unwrap()])
    .unwrap();
    assert_eq!(
        job.target(&settings, |_| Err(Error::Stale)).unwrap().model,
        "m"
    );
    assert_eq!(
        engine.complete(&job, Replacement::Summary("foreign".into())),
        Err(Error::History)
    );
    engine
        .complete(&job, Replacement::Native(json!({"item":"opaque"})))
        .unwrap();
    assert!(matches!(
        engine.advance(&policy, &now, Boundary::Pending).unwrap(),
        Action::Applied { .. }
    ));
    let view = engine.context(&route).unwrap();
    assert!(matches!(view.checkpoint,Some(Replacement::Native(value)) if value["item"]=="opaque"));
    assert_eq!(view.messages[0], &exchange("two", 20).body);
    let other = model("different");
    let switched = engine.context(&other).unwrap();
    assert!(switched.checkpoint.is_none());
    assert_eq!(switched.messages.len(), 3);
    let fresh = start(
        engine
            .advance(&policy, &usage(&other, 88), Boundary::Cold)
            .unwrap(),
    );
    assert!(fresh.checkpoint().is_none());
    assert_eq!(
        fresh
            .target(&settings, |id| {
                assert_eq!(id, "local/fast");
                Ok(Some(model("fast")))
            })
            .unwrap()
            .model,
        "fast"
    );
    assert_eq!(
        fresh.target(&settings, |_| Ok(None)).unwrap().model,
        "different"
    );
    assert!(
        fresh
            .target(&settings, |_| Ok(Some(Binding {
                scope: "foreign".into(),
                ..model("fast")
            })))
            .is_err()
    );
    assert!(fresh.target(&settings, |_| Err(Error::Stale)).is_err());
}

#[test]
fn unknown_windows_recover_once_and_shorten_once_without_a_strategy_switch() {
    let mut engine = history();
    let route = model("m");
    let mut now = usage(&route, 100);
    now.window = Window::default();
    now.strategy = Strategy::Native;
    let policy = preset();
    assert!(matches!(
        engine.advance(&policy, &now, Boundary::Pending).unwrap(),
        Action::Proceed
    ));
    engine.rejected(&policy, "turn").unwrap();
    let mut job = start(engine.advance(&policy, &now, Boundary::Pending).unwrap());
    engine.shorten(&mut job).unwrap();
    assert!(job.shortened());
    assert_eq!(
        job.messages(),
        &[json!("one"), json!("two"), json!("three")]
    );
    assert_eq!(job.strategy(), Strategy::Native);
    assert_eq!(engine.shorten(&mut job), Err(Error::NoRoom));
    engine
        .complete(&job, Replacement::Native(json!({"opaque":"item"})))
        .unwrap();
    assert!(matches!(
        engine.advance(&policy, &now, Boundary::Pending).unwrap(),
        Action::Applied {
            recovering: true,
            ..
        }
    ));
    let mut recovered = Engine::restore("team", engine.snapshot().unwrap()).unwrap();
    assert_eq!(recovered.rejected(&policy, "turn"), Err(Error::NoRoom));
    let mut fixed = usage(&route, 81);
    fixed.fixed = 80;
    assert!(matches!(
        recovered.advance(&policy, &fixed, Boundary::Pending),
        Err(Error::NoRoom)
    ));
}

#[test]
fn budgeted_retries_rebuild_whole_exchanges_and_never_drop_the_newest() {
    use canonic_agent_kit::opencode::compaction::{Detail, Fragment, retry_budget};
    assert_eq!(
        [0, 1, 2, 3, 4].map(|n| retry_budget(100, n)),
        [Some(85), Some(70), Some(50), Some(35), None]
    );
    assert_eq!(retry_budget(90, 1), Some(62));
    let route = model("m");
    let mut engine = history();
    let mut job = start(
        engine
            .advance(&preset(), &usage(&route, 90), Boundary::Pending)
            .unwrap(),
    );
    let render = |item: &Value, level| {
        let id = item["id"].as_str().unwrap();
        let tokens = match level {
            Detail::Text => 30,
            Detail::ClippedOutputs => 20,
            Detail::OmitOutputs => 15,
            Detail::UserOnly => 10,
        };
        Ok(Some(Fragment {
            body: json!([id, tokens]),
            tokens,
        }))
    };
    assert_eq!(engine.fit(&mut job, 85, 5, render).unwrap(), 0);
    assert_eq!(
        job.messages(),
        &[json!(["one", 20]), json!(["two", 30]), json!(["three", 30])]
    );
    assert_eq!(engine.fit(&mut job, 85, 5, render), Err(Error::NoRoom));
    assert_eq!(engine.fit(&mut job, 50, 5, render).unwrap(), 0);
    assert_eq!(
        job.messages(),
        &[json!(["one", 15]), json!(["two", 15]), json!(["three", 15])]
    );
    assert_eq!(engine.fit(&mut job, 25, 5, render).unwrap(), 1);
    assert_eq!(job.messages(), &[json!(["two", 10]), json!(["three", 10])]);
    assert_eq!(engine.fit(&mut job, 14, 5, render), Err(Error::NoRoom));
    assert_eq!(
        engine.fit(&mut job, 16, 5, |_, _| Ok(None)),
        Err(Error::History)
    );
    assert_eq!(job.messages(), &[json!(["two", 10]), json!(["three", 10])]);
    assert_eq!(engine.fit(&mut job, 15, 5, render).unwrap(), 2);
    assert_eq!(job.messages(), &[json!(["three", 10])]);
    assert_eq!(engine.shorten(&mut job), Err(Error::NoRoom));
    assert_eq!(engine.context(&route).unwrap().messages.len(), 3);
    engine.rewind(2).unwrap();
    assert_eq!(engine.fit(&mut job, 13, 0, render), Err(Error::Stale));
}

fn speculative(engine: &mut Engine, route: &Binding) -> Job {
    let policy = preset();
    assert!(matches!(
        engine
            .advance(&policy, &usage(route, 20), Boundary::Response)
            .expect("record the first response"),
        Action::Proceed
    ));
    start(
        engine
            .advance(&policy, &usage(route, 55), Boundary::Response)
            .expect("prepare the background summary"),
    )
}

#[test]
fn interruptions_retire_only_unfinished_speculative_work() {
    let route = model("m");
    let mut state = history();
    let job = speculative(&mut state, &route);
    assert!(!job.retired());
    assert!(state.cancel_background());
    assert!(job.retired());
    assert!(!state.cancel_background());
    assert_eq!(
        state.complete(&job, Replacement::Summary("late".into())),
        Err(Error::Stale)
    );
    let pending = start(
        state
            .advance(&preset(), &usage(&route, 90), Boundary::Pending)
            .unwrap(),
    );
    assert!(!state.cancel_background());
    assert!(!pending.retired());
    state.fail(&pending).unwrap();
    assert!(pending.retired());
    let mut state = history();
    let done = speculative(&mut state, &route);
    state
        .complete(&done, Replacement::Summary("kept".into()))
        .unwrap();
    assert!(!state.cancel_background());
    assert!(matches!(
        state.advance(&preset(), &usage(&route, 90), Boundary::Pending),
        Ok(Action::Applied { .. })
    ));
    assert!(
        matches!(state.context(&route).unwrap().checkpoint,Some(Replacement::Summary(s)) if s=="kept")
    );
}

#[test]
fn small_buffer_leaves_space_for_summary_generation() {
    let window = Window {
        input: Some(60_000),
        context: Some(80_000),
    };
    let policy = Policy::preset().with_reserve(200);
    assert_eq!(policy.threshold(window), Some(59_800));
    assert_eq!(policy.summary_input(window), Some(44_000));
    assert_eq!(window.summary_room(Some(4_000)), Some(56_000));
    assert_eq!(window.summary_room(Some(u64::MAX)), Some(44_000));
    assert_eq!(policy.summary_input(Window::default()), None);
    assert_eq!(policy.summary_input(usage(&model("m"), 80).window), Some(0));
}

#[test]
fn discard_stale_jobs_and_wait_for_pending_ones_without_saving_failures() {
    let route = model("m");
    let mut engine = history();
    let policy = preset();
    let job = speculative(&mut engine, &route);
    engine.record(exchange("large", 33)).unwrap();
    assert!(matches!(
        engine
            .advance(&policy, &usage(&route, 88), Boundary::Pending)
            .unwrap(),
        Action::Cancel
    ));
    assert_eq!(engine.fail(&job), Err(Error::Stale));
    let foreground = start(
        engine
            .advance(&policy, &usage(&route, 88), Boundary::Pending)
            .unwrap(),
    );
    assert!(!foreground.background());
    engine.fail(&foreground).unwrap();
    assert!(engine.context(&route).unwrap().checkpoint.is_none());
    let mut engine = history();
    let job = speculative(&mut engine, &route);
    assert!(matches!(
        engine
            .advance(&policy, &usage(&route, 80), Boundary::Pending)
            .unwrap(),
        Action::Wait
    ));
    assert!(engine.rewind(2).unwrap());
    assert_eq!(
        engine.complete(&job, Replacement::Summary("stale".into())),
        Err(Error::Stale)
    );
    let job = speculative(&mut engine, &route);
    assert!(matches!(
        engine
            .advance(&policy, &usage(&route, 70), Boundary::Cold)
            .unwrap(),
        Action::Cancel
    ));
    assert_eq!(engine.fail(&job), Err(Error::Stale));
}
