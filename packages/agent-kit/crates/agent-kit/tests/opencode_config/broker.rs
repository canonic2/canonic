use super::{context, layer, read, rules, ticket};
use canonic_agent_kit::opencode::{
    approval::{
        Check, Choice, Grants, Queue, Request, Review,
        broker::{Broker, Persistence, SaveFailure},
    },
    config::Settings,
    definitions::{Effect, Invalid, Resource},
    policy::Source,
};
use serde_json::json;

fn broker() -> Broker<'static> {
    Broker::open("p", Grants::new("p").expect("initial rules")).expect("broker")
}

#[test]
fn concurrent_replies_reserve_the_slot_until_failure_cancellation_or_settlement() {
    let settings = rules();
    let ctx = context(&settings);
    let mut bus = broker();
    let request = ticket(
        bus.review(&ctx, read("one"), Some("message"), false)
            .unwrap(),
    );
    let pending = bus.claim(&ctx, &request, Choice::Always).unwrap();
    assert!(bus.pending(&request).is_none());
    assert!(bus.claim(&ctx, &request, Choice::Reject).is_err());
    assert!(bus.failed(pending));
    assert!(bus.pending(&request).is_some());
    assert_eq!(bus.grants().iter().count(), 0);
    let claim = bus.claim(&ctx, &request, Choice::Once).unwrap();
    assert!(claim.ticket() == &request);
    assert!(matches!(claim.choice(), Choice::Once));
    let result = bus
        .published(&ctx, claim, SaveFailure::Deny, |_, _| panic!())
        .unwrap();
    assert_eq!(result.effect, Effect::Allow);
    assert!(bus.claim(&ctx, &request, Choice::Once).is_err());

    let cancelled = ticket(bus.review(&ctx, read("two"), None, false).unwrap());
    let abandoned = bus.claim(&ctx, &cancelled, Choice::Always).unwrap();
    assert!(bus.withdraw(&cancelled));
    assert!(!bus.failed(abandoned));
    let one = ticket(bus.review(&ctx, read("one"), None, false).unwrap());
    let two = ticket(bus.review(&ctx, read("two"), None, false).unwrap());
    let first = bus.claim(&ctx, &one, Choice::Once).unwrap();
    let second = bus.claim(&ctx, &two, Choice::Always).unwrap();
    assert!(bus.close() == [one, two]);
    assert!(!bus.failed(first));
    assert!(
        bus.published(&ctx, second, SaveFailure::AllowOnce, |_, _| panic!())
            .is_err()
    );
    assert!(bus.review(&ctx, read("three"), None, false).is_err());
}

#[test]
fn rejection_followups_share_message_and_session_and_skip_publishing_siblings() {
    let settings = rules();
    let ctx = context(&settings);
    let mut bus = broker();
    let mut ask =
        |session, message| ticket(bus.review(&ctx, read(session), message, false).unwrap());
    let first = ask("one", Some("m"));
    let sibling = ask("one", Some("m"));
    let racing = ask("one", Some("m"));
    let separate = ask("one", Some("n"));
    let other = ask("two", Some("m"));
    let untagged = ask("one", None);
    let pending = bus.claim(&ctx, &racing, Choice::Once).unwrap();
    let reject = bus.claim(&ctx, &first, Choice::Reject).unwrap();
    let outcome = bus
        .published(&ctx, reject, SaveFailure::Deny, |_, _| panic!())
        .unwrap();
    assert_eq!(outcome.effect, Effect::Deny);
    assert!(outcome.follow == [sibling]);
    let next = &outcome.follow[0];
    let rejected = bus.claim(&ctx, next, Choice::Reject).unwrap();
    assert!(bus.failed(rejected));
    assert!(bus.failed(pending));
    for request in [next, &racing, &separate, &other, &untagged] {
        assert!(bus.pending(request).is_some());
    }
}

#[test]
fn saved_grants_recheck_each_candidate_and_never_override_required_or_changed_policy() {
    let settings = rules();
    let ctx = context(&settings);
    let mut bus = broker();
    let mut ask =
        |session, required| ticket(bus.review(&ctx, read(session), None, required).unwrap());
    let first = ask("one", false);
    let second = ask("two", false);
    let third = ask("three", false);
    let required = ask("four", true);
    let claim = bus.claim(&ctx, &first, Choice::Always).unwrap();
    let result = bus
        .published(&ctx, claim, SaveFailure::Deny, |before, after| {
            assert_eq!(before.iter().count(), 0);
            assert_eq!(
                after.iter().collect::<Vec<_>>(),
                [("shell", "git status *")]
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(result.persistence, Persistence::Saved);
    assert_eq!(result.follow.len(), 2);
    assert!(result.follow.contains(&second) && result.follow.contains(&third));
    assert!(bus.claim_covered(&ctx, &required).unwrap().is_none());
    assert!(bus.claim(&ctx, &required, Choice::Always).is_err());
    let automatic = bus.claim_covered(&ctx, &second).unwrap().unwrap();
    assert!(bus.claim_covered(&ctx, &second).unwrap().is_none());
    let allowed = bus
        .published(&ctx, automatic, SaveFailure::Deny, |_, _| panic!())
        .unwrap();
    assert_eq!(allowed.effect, Effect::Allow);
    assert_eq!(allowed.follow.len(), 0);
    let claim = bus.claim_covered(&ctx, &third).unwrap().unwrap();
    let restricted = Settings::with_builtin_roles([layer(
        Source::System,
        &json!({
            "policies":[{"action":"tool.use","resource":"shell:*","effect":"deny"}]
        }),
    )])
    .unwrap();
    let denied = bus
        .published(
            &context(&restricted),
            claim,
            SaveFailure::AllowOnce,
            |_, _| panic!(),
        )
        .unwrap();
    assert_eq!(denied.effect, Effect::Deny);
}

#[test]
fn failed_storage_after_publication_settles_only_the_announced_request() {
    let settings = rules();
    let ctx = context(&settings);
    for (failure, expected) in [
        (SaveFailure::AllowOnce, Effect::Allow),
        (SaveFailure::Deny, Effect::Deny),
    ] {
        let mut bus = broker();
        let one = ticket(bus.review(&ctx, read("one"), None, false).unwrap());
        let two = ticket(bus.review(&ctx, read("two"), None, false).unwrap());
        let claim = bus.claim(&ctx, &one, Choice::Always).unwrap();
        let result = bus
            .published(&ctx, claim, failure, |_, _| Err(Invalid))
            .unwrap();
        assert_eq!(result.effect, expected);
        assert_eq!(result.persistence, Persistence::Failed);
        assert_eq!(result.follow.len(), 0);
        assert_eq!(bus.grants().iter().count(), 0);
        assert!(bus.pending(&one).is_none() && bus.pending(&two).is_some());
    }
}

#[test]
fn administrative_controls_recheck_saved_patterns_and_preserve_one_time_review() {
    let settings = rules();
    let mut queue = Queue::open("p", Grants::new("p").unwrap()).unwrap();
    let ctx = context(&settings);
    let first = ticket(queue.review(&ctx, read("one")).unwrap());
    queue
        .reply(&ctx, &first, Choice::Always, |_, _| Ok(()))
        .unwrap();
    for (action, resource) in [
        ("experimental.permission.save", "shell:git status --short"),
        ("experimental.permission.save", "shell:git status ?"),
        ("experimental.tool.auto", "shell:*"),
    ] {
        let changed = Settings::with_builtin_roles([layer(
            Source::Managed,
            &json!({
                "permissions":[{"action":"shell","resource":"*","effect":"ask"}],
                "policies":[{"action":action,"resource":resource,"effect":"deny"}]
            }),
        )])
        .unwrap();
        let ctx = context(&changed);
        let controls = ctx.controls(&read("two"));
        assert!(!controls.save);
        assert_eq!(controls.required, action == "experimental.tool.auto");
        let next = ticket(queue.review(&ctx, read("two")).unwrap());
        assert!(
            queue
                .reply(&ctx, &next, Choice::Always, |_, _| panic!())
                .is_err()
        );
        assert_eq!(
            queue
                .reply(&ctx, &next, Choice::Once, |_, _| panic!())
                .unwrap()
                .effect,
            Effect::Allow
        );
    }
    assert!(matches!(
        queue.review(&ctx, read("three")).unwrap(),
        Review::Allow
    ));
}

#[test]
fn an_automatic_execution_restriction_overrides_role_allow_on_the_server_platform() {
    let settings = Settings::with_builtin_roles([layer(Source::System,&json!({
        "permissions":[{"action":"edit","resource":"*","effect":"allow"}],
        "policies":[{"action":"experimental.tool.auto","resource":"edit:C:/Private/*","effect":"deny"}]
    }))]).unwrap();
    let ctx = context(&settings);
    let mut bus = broker();
    let request = Request {
        session: "one",
        agent: "build",
        checks: vec![Check {
            action: "edit",
            resource: Resource::WindowsPath(r"c:\private\Notes.md"),
            remember: Some("*"),
        }],
    };
    let pending = ticket(bus.review(&ctx, request, None, false).unwrap());
    assert!(bus.claim(&ctx, &pending, Choice::Always).is_err());
    assert!(bus.claim(&ctx, &pending, Choice::Once).is_ok());
}
