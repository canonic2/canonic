#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    api::{
        Error,
        session::persistent::{self, Budget, KEY, NATIVE, Notice, REMINDER, State, Step, Timing},
    },
    config::Settings,
    models::{Binding, Selection},
};
use serde_json::{Value, json};

fn synthetic(state: State) -> Value {
    json!({"type":"synthetic","metadata":{(REMINDER):state}})
}

fn step(now: u64, window: &[Value]) -> Step<'_> {
    Step {
        enabled: true,
        child: false,
        first: false,
        now,
        window,
    }
}

#[test]
fn account_advertisement_and_explicit_text_control_activation() {
    let policies = Settings::resolve([]).unwrap();
    for (provider, effort, active) in [
        ("openai", "high", true),
        ("custom", "disabled", true),
        ("custom", "high", false),
    ] {
        let mut catalog = json!({
            "providers":[{"info":{"id":provider,"activation":"enabled"}}],
            "models":[{"id":"sample","providerID":provider,"enabled":true,"variants":[
                {"id":"persistent","settings":{"reasoningEffort":effort}}]}],
            "active":[provider],
        });
        let choice = Selection {
            provider,
            model: "sample",
            variant: Some("persistent"),
            binding: Binding::Anonymous,
        };
        let resolved = choice.resolve(&catalog, policies.policies()).unwrap();
        assert_eq!(persistent::selected(&resolved), active);
        catalog["models"][0]["variants"] = json!([]);
        assert!(choice.resolve(&catalog, policies.policies()).is_err());
    }
    let (op, body) = persistent::instruction(&[], true, "app policy")
        .unwrap()
        .unwrap()
        .operation("ses_example")
        .unwrap();
    assert_eq!(op, "experimental.session.instructions.entry.put");
    assert_eq!(
        body,
        json!({"sessionID":"ses_example","key":KEY,"value":"app policy"})
    );
    let entries = [json!({"key":KEY,"value":"earlier"})];
    assert!(
        persistent::instruction(&entries, true, "")
            .unwrap()
            .is_none()
    );
    assert!(persistent::instruction(&[], true, "").is_err());
    let (op, body) = persistent::instruction(&entries, false, "")
        .unwrap()
        .unwrap()
        .operation("ses_example")
        .unwrap();
    assert_eq!(op, "experimental.session.instructions.entry.remove");
    assert_eq!(body, json!({"sessionID":"ses_example","key":KEY}));
    assert!(persistent::instruction(&[entries[0].clone(), entries[0].clone()], false, "").is_err());
}

#[test]
fn clock_renewal_and_task_boundaries_preserve_their_own_deadlines() {
    let timing = Timing {
        tick: 20,
        renewal: 100,
        budget: 200,
    };
    let start = timing.plan(step(1, &[]), []).unwrap().unwrap();
    assert_eq!(
        start.notices,
        [Notice::Start { deadline: 201 }, Notice::Clock { now: 1 }]
    );
    let rendered = start
        .render(|notice| match notice {
            Notice::Start { .. } => "begin".into(),
            Notice::Clock { .. } => "now".into(),
            _ => panic!(),
        })
        .unwrap();
    assert_eq!(rendered[0]["text"], "begin");
    assert_eq!(rendered[1]["text"], "now");
    assert!(start.render(|_| String::new()).is_err());
    let window = [synthetic(start.state)];
    assert!(
        timing
            .plan(
                Step {
                    first: true,
                    ..step(20, &window)
                },
                [Err(Error::Response)]
            )
            .unwrap()
            .is_none()
    );
    let tick = timing.plan(step(21, &window), []).unwrap().unwrap();
    assert_eq!(tick.notices, [Notice::Clock { now: 21 }]);
    assert_eq!(tick.state.budget, start.state.budget);
    let latest = [synthetic(State {
        clock: 99,
        ..tick.state
    })];
    let renewal = timing.plan(step(101, &latest), []).unwrap().unwrap();
    assert_eq!(renewal.notices, [Notice::Renew { deadline: 301 }]);
    assert_eq!(renewal.state.clock, 99);
    let user = [synthetic(renewal.state), json!({"type":"user"})];
    let fresh = timing
        .plan(
            Step {
                first: true,
                ..step(103, &user)
            },
            [],
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        fresh.state.budget,
        Some(Budget {
            deadline: 303,
            renewed: 103
        })
    );
    assert!(timing.plan(step(u64::MAX, &[]), []).is_err());
}

#[test]
fn compacted_turn_restores_metadata_but_child_or_disabled_step_clears_it_once() {
    let prior = State {
        clock: 100,
        budget: Some(Budget {
            deadline: 86_400_100,
            renewed: 100,
        }),
    };
    let history = [
        json!({"type":"user","metadata":{(REMINDER):prior}}),
        json!({"type":"synthetic","metadata":{(REMINDER):{"clock":1,"budget":null}}}),
        synthetic(prior),
    ];
    assert!(history[..2].iter().all(|m| State::read(m).is_none()));
    let resumed = NATIVE
        .plan(step(150, &[]), history.iter().map(Ok))
        .unwrap()
        .unwrap();
    assert_eq!(
        resumed.notices,
        [
            Notice::Start {
                deadline: 86_400_100
            },
            Notice::Clock { now: 150 }
        ]
    );
    for (enabled, child) in [(false, false), (true, true)] {
        let paused = || Step {
            enabled,
            child,
            ..step(160, &history)
        };
        let clear = NATIVE
            .plan(paused(), history.iter().map(Ok))
            .unwrap()
            .unwrap();
        assert_eq!(clear.notices, [Notice::Clear]);
        assert_eq!(
            clear.state,
            State {
                clock: 100,
                budget: None
            }
        );
        let latest = synthetic(clear.state);
        assert!(
            NATIVE
                .plan(paused(), [Ok(&latest), Err(Error::Response)])
                .unwrap()
                .is_none()
        );
        let none = std::iter::repeat_n(&history[1], 20)
            .map(Ok)
            .chain([Err(Error::Response)]);
        assert!(NATIVE.plan(paused(), none).unwrap().is_none());
    }
    assert!(NATIVE.plan(step(160, &[]), [Err(Error::Response)]).is_err());
}
