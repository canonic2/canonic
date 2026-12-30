use super::{Client, Options, Query, json, page, reply, row};
use canonic_agent_kit::dispatch::t3::{
    Action, Selection,
    tiers::{Caller, Choice, Request, Saved, Target},
};

fn client() -> Client {
    let mut client = Client::attached().expect("account");
    let request = client.models(Query::default()).expect("models");
    let mut model = row("a");
    model["serviceTiers"] = json!([
        {"id":"priority","name":"Fast"},
        {"id":"ultrafast"},
        {"id":"flex"},
        {"id":"x","name":"Fast"},
        {"id":"y","name":"Ultrafast"},
        {"id":"default","name":"Fast"}
    ]);
    let mut legacy = row("legacy");
    legacy["serviceTiers"] = json!([]);
    legacy["additionalSpeedTiers"] = json!(["fast"]);
    let mut plain = row("plain");
    plain["serviceTiers"] = json!([]);
    plain["additionalSpeedTiers"] = json!([]);
    reply(
        &mut client,
        &request,
        page(vec![model, legacy, plain], None),
    );
    client
}

fn parent(choice: Option<Choice<'static>>) -> Saved<'static> {
    Saved {
        instance: "east",
        model: "slug-a",
        choice,
    }
}

#[test]
fn scheduled_and_linked_agent_launches_opt_out_of_implicit_acceleration() {
    let client = client();
    let catalog = client.catalog().unwrap();
    for configured in [
        None,
        Some("fast"),
        Some("priority"),
        Some("ultrafast"),
        Some("x"),
        Some("y"),
    ] {
        let target = Target {
            instance: "east",
            model: catalog.get("a").unwrap(),
            configured,
        };
        let direct = target
            .resolve(Caller::Direct, &[], Request::Omitted)
            .unwrap();
        assert_eq!(direct.option(), None);
        assert_eq!(
            direct.effective(),
            Some(match configured {
                None | Some("fast") => "priority",
                Some(id) => id,
            })
        );
        for caller in [Caller::Agent, Caller::Linked] {
            let decision = target.resolve(caller, &[], Request::Omitted).unwrap();
            assert_eq!(decision.effective(), Some("default"));
            let options = [decision.option().unwrap()];
            let project = std::env::temp_dir();
            let call = Action::Start {
                project: &project,
                worktree: None,
                selection: Selection {
                    provider: Some("east"),
                    model: Some(target.model.slug()),
                    options: &options,
                },
                prompt: "exact",
                wait: false,
            }
            .prepare()
            .unwrap();
            assert!(
                call.argv
                    .windows(2)
                    .any(|args| args[0] == "--option" && args[1] == "serviceTier=default")
            );
            assert_eq!(call.stdin, Some("exact"));
            let native = catalog
                .select(
                    "a",
                    Options {
                        effort: Some("high".into()),
                        service_tier: decision.native(),
                        ..Options::default()
                    },
                )
                .unwrap();
            assert_eq!(
                native.thread_params(),
                json!({"model":"slug-a","serviceTier":null})
            );
            assert_eq!(native.turn_params(), json!({"effort":"high"}));
        }
    }
}

#[test]
fn a_local_child_inherits_only_on_the_same_instance_and_model() {
    let client = client();
    let target = Target {
        instance: "east",
        model: client.catalog().unwrap().get("a").unwrap(),
        configured: None,
    };
    let saved = [parent(Some(Choice::Id("flex")))];
    let child = Caller::Child(parent(None));
    let inherited = target.resolve(child, &saved, Request::Omitted).unwrap();
    assert_eq!(inherited.effective(), Some("priority"));
    assert_eq!(inherited.option(), None);
    for caller in [
        Caller::Linked,
        Caller::Child(Saved {
            instance: "west",
            ..parent(None)
        }),
        Caller::Child(Saved {
            model: "a",
            ..parent(None)
        }),
    ] {
        assert_eq!(
            target
                .resolve(caller, &[], Request::Omitted)
                .unwrap()
                .option(),
            Some(("serviceTier", "default"))
        );
        assert_eq!(
            target
                .resolve(caller, &saved, Request::Omitted)
                .unwrap()
                .option(),
            Some(("serviceTier", "flex"))
        );
    }
    let explicit = Caller::Child(parent(Some(Choice::Id("priority"))));
    assert_eq!(
        target
            .resolve(explicit, &saved, Request::Omitted)
            .unwrap()
            .effective(),
        Some("priority")
    );
    assert_eq!(
        target
            .resolve(explicit, &saved, Request::Reset)
            .unwrap()
            .option(),
        Some(("serviceTier", "default"))
    );
    assert_eq!(
        target
            .resolve(explicit, &saved, Request::Set(Choice::Id("ultrafast")))
            .unwrap()
            .effective(),
        Some("ultrafast")
    );
}

#[test]
fn saved_and_legacy_choices_round_trip_by_listed_id() {
    let client = client();
    let catalog = client.catalog().unwrap();
    let target = Target {
        instance: "east",
        model: catalog.get("a").unwrap(),
        configured: None,
    };
    for (value, id) in [
        (Choice::Id("fast"), "priority"),
        (Choice::FastMode(true), "priority"),
        (Choice::FastMode(false), "default"),
        (Choice::Id("flex"), "flex"),
    ] {
        let saved = [
            Saved {
                instance: "west",
                ..parent(Some(Choice::Id("x")))
            },
            parent(Some(value)),
            parent(Some(Choice::Id("y"))),
        ];
        let advertised = target
            .resolve(Caller::Linked, &saved, Request::Omitted)
            .unwrap();
        assert_eq!(advertised.effective(), Some(id));
        let direct = target
            .resolve(
                Caller::Linked,
                &[],
                Request::Set(Choice::Id(advertised.effective().unwrap())),
            )
            .unwrap();
        assert_eq!(direct.option(), advertised.option());
        assert_eq!(direct.option(), Some(("serviceTier", id)));
    }
    let legacy = Target {
        model: catalog.get("legacy").unwrap(),
        ..target
    };
    assert_eq!(
        legacy
            .resolve(Caller::Agent, &[], Request::Omitted)
            .unwrap()
            .effective(),
        Some("default")
    );
    let selection = legacy
        .resolve(Caller::Agent, &[], Request::Set(Choice::Id("priority")))
        .unwrap();
    assert_eq!(selection.option(), Some(("serviceTier", "fast")));
}

#[test]
fn preserve_slower_defaults_and_reject_unavailable_or_obsolete_choices() {
    let client = client();
    let catalog = client.catalog().unwrap();
    for configured in ["flex", "default"] {
        let target = Target {
            instance: "east",
            model: catalog.get("a").unwrap(),
            configured: Some(configured),
        };
        let choice = target
            .resolve(Caller::Agent, &[], Request::Omitted)
            .unwrap();
        assert_eq!(choice.option(), None);
        assert_eq!(choice.effective(), Some(configured));
    }
    let plain = Target {
        instance: "east",
        model: catalog.get("plain").unwrap(),
        configured: None,
    };
    let choice = plain
        .resolve(Caller::Linked, &[], Request::Omitted)
        .unwrap();
    assert_eq!(choice.option(), None);
    assert_eq!(choice.effective(), None);
    assert!(
        plain
            .resolve(Caller::Agent, &[], Request::Set(Choice::FastMode(true)))
            .is_err()
    );
    let stale = Target {
        configured: Some("unknown"),
        ..plain
    };
    assert!(stale.resolve(Caller::Agent, &[], Request::Omitted).is_err());
    assert_eq!(
        stale
            .resolve(Caller::Agent, &[], Request::Set(Choice::Id("default")))
            .unwrap()
            .effective(),
        Some("default")
    );
}
