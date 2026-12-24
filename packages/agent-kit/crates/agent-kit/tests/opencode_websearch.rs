#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    definitions::Resource,
    tools::websearch::{Call, Failure, Mode, Pool, Query},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn query() -> Query {
    Query::parse(&json!({"query":"today's news"})).expect("query fixture")
}

fn hit(provider: &str) -> Value {
    json!({"providerID":provider,"results":[
        {"url":"https://example.com/story","title":"Source","content":"Text","time":{"published":123}}
    ]})
}

fn random<'a>(session: &'a str, query: &'a Query) -> Call<'a> {
    Call {
        session,
        query,
        mode: Mode::Random,
    }
}

#[test]
fn no_implicit_selection_and_model_arguments_cannot_select_a_recipient() {
    assert_eq!(Mode::from_config(&json!({})), Ok(Mode::Select));
    assert_eq!(
        Mode::from_config(&json!({"websearch":false})),
        Ok(Mode::Disabled)
    );
    assert_eq!(
        Mode::from_config(&json!({"websearch":{"provider":"random"}})),
        Ok(Mode::Random)
    );
    assert_eq!(
        Mode::from_config(&json!({"websearch":{"provider":"custom"}})),
        Ok(Mode::Fixed("custom"))
    );
    for input in [
        json!({"query":" "}),
        json!({"query":"secret","providerID":"third"}),
    ] {
        assert!(Query::parse(&input).is_err());
    }
    let query = query();
    for (mode, expected) in [
        (Mode::Disabled, Failure::Denied),
        (Mode::Select, Failure::Selection),
        (Mode::Fixed("absent"), Failure::Unavailable),
    ] {
        let call = Call {
            mode,
            ..random("one", &query)
        };
        let result = Pool::default().run(
            call,
            &["p"],
            |_| panic!(),
            Instant::now,
            |_| panic!(),
            |_| panic!(),
        );
        assert_eq!(result, Err(expected));
    }
}

#[test]
fn sticky_selection_is_per_session_and_cooldowns_are_shared_until_the_deadline() {
    let query = query();
    let now = Instant::now();
    let mut pool = Pool::default();
    let call = random("one", &query);
    let providers = ["a", "b", "c"];
    let mut recipients = Vec::new();
    let mut picks = [1, 0].into_iter();
    let result = pool
        .run(
            call,
            &providers,
            |_| Ok(picks.next().unwrap()),
            || now,
            |attempt| {
                recipients.push(attempt.provider.to_owned());
                let check = attempt.query.check();
                assert_eq!(check.action, "websearch");
                assert!(matches!(check.resource, Resource::Literal("today's news")));
                true
            },
            |attempt| {
                if attempt.provider == "b" {
                    Err(Failure::RateLimit(None))
                } else {
                    Ok(hit(attempt.provider))
                }
            },
        )
        .unwrap();
    assert_eq!(recipients, ["b", "a"]);
    assert_eq!(result["results"][0]["time"]["published"], 123);
    let end = now + Duration::from_secs(60);
    assert_eq!(pool.retry_at("b"), Some(end));
    let options = |size| {
        assert_eq!(size, 2);
        Ok(1)
    };
    let other = random("two", &query);
    let next = pool
        .run(
            other,
            &providers,
            options,
            || now,
            |_| true,
            |a| Ok(hit(a.provider)),
        )
        .unwrap();
    assert_eq!(next["providerID"], "c");
    for (request, id) in [(call, "a"), (other, "c")] {
        let value = pool
            .run(
                request,
                &providers,
                |_| panic!(),
                || end,
                |_| true,
                |a| Ok(hit(a.provider)),
            )
            .unwrap();
        assert_eq!(value["providerID"], id);
    }
    pool.forget("one");
    let value = pool
        .run(
            call,
            &providers,
            |count| {
                assert_eq!(count, 3);
                Ok(1)
            },
            || end,
            |_| true,
            |a| Ok(hit(a.provider)),
        )
        .unwrap();
    assert_eq!(value["providerID"], "b");
}

#[test]
fn only_reported_provider_failures_fail_over_and_the_last_failure_survives() {
    let query = query();
    let mut pool = Pool::default();
    let now = Instant::now();
    let call = random("s", &query);
    let ids = ["a", "b", "c"];
    let failures = [
        Failure::RateLimit(Some(Duration::from_secs(4))),
        Failure::Quota,
        Failure::Service,
    ];
    let mut remaining = failures.into_iter();
    let result = pool.run(
        call,
        &ids,
        |_| Ok(0),
        || now,
        |_| true,
        |_| Err(remaining.next().unwrap()),
    );
    assert_eq!(result, Err(Failure::Service));
    for (id, secs) in [("a", 4), ("b", 900), ("c", 900)] {
        assert_eq!(pool.retry_at(id), Some(now + Duration::from_secs(secs)));
    }
    assert_eq!(
        pool.run(call, &ids, |_| panic!(), || now, |_| panic!(), |_| panic!()),
        Err(Failure::Unavailable)
    );
    for issue in [
        Failure::Uncertain,
        Failure::Cancelled,
        Failure::Invalid,
        Failure::Denied,
    ] {
        let mut attempts = 0;
        let outcome = Pool::default().run(
            call,
            &ids,
            |_| Ok(0),
            || now,
            |_| true,
            |_| {
                attempts += 1;
                Err(issue)
            },
        );
        assert_eq!(outcome, Err(issue));
        assert_eq!(attempts, 1);
    }
}

#[test]
fn explicit_selection_and_denial_do_not_disclose_the_query_to_another_provider() {
    let query = query();
    let call = random("s", &query);
    let fixed = Call {
        mode: Mode::Fixed("b"),
        ..call
    };
    let mut pool = Pool::default();
    let ids = ["a", "b"];
    assert_eq!(
        pool.run(
            fixed,
            &ids,
            |_| panic!(),
            Instant::now,
            |_| true,
            |attempt| {
                assert_eq!(attempt.provider, "b");
                Err(Failure::Quota)
            }
        ),
        Err(Failure::Quota)
    );
    let mut sent = 0;
    let result = pool.run(
        call,
        &ids,
        |_| Ok(0),
        Instant::now,
        |a| a.provider == "a",
        |_| {
            sent += 1;
            Err(Failure::Service)
        },
    );
    assert_eq!(result, Err(Failure::Denied));
    assert_eq!(sent, 1);
    for value in [
        hit("other"),
        json!({"providerID":"b","results":[{"url":"x"}]}),
    ] {
        assert_eq!(
            pool.run(
                fixed,
                &ids,
                |_| panic!(),
                Instant::now,
                |_| true,
                |_| Ok(value.clone())
            ),
            Err(Failure::Invalid)
        );
    }
}

#[cfg(feature = "relay")]
#[path = "fixtures/service.rs"]
mod service;

#[cfg(feature = "relay")]
#[test]
fn sdk_search_checks_visible_backends_and_only_returns_correlated_results() {
    use canonic_agent_kit::opencode::{
        api::services::Providers,
        config::{Layer, Settings},
        policy::Source,
    };
    let managed = Layer::parse(
        Source::Managed,
        r#"{"policies":[{"action":"websearch.use","resource":"blocked","effect":"deny"}]}"#,
    )
    .unwrap();
    let settings = Settings::resolve([managed]).unwrap();
    let policies = settings.policies();
    assert!(Providers::from_data(json!([{"id":"one"},{"id":"one"}])).is_err());
    let list = Providers::from_data(json!([{"id":"one"},{"id":"blocked"}])).unwrap();
    assert_eq!(list.visible(policies).count(), 1);
    for id in ["blocked", "unknown"] {
        assert!(list.prepare(id, "term", policies).is_err());
    }
    let prepare = || list.prepare("one", "exact term", policies).unwrap();
    assert_eq!(
        prepare().input(),
        &json!({"providerID":"one","query":"exact term"})
    );
    assert!(prepare().confirm(hit("other")).is_err());
    assert!(
        prepare()
            .confirm(json!({"providerID":"one","results":[{"url":"x"}]}))
            .is_err()
    );
    assert_eq!(prepare().confirm(hit("one")).unwrap(), hit("one"));
}

#[cfg(feature = "relay")]
#[test]
fn service_search_respects_provider_policy_cooldown_and_location_invalidation() {
    use canonic_agent_kit::opencode::{
        api::{Api, Response},
        config::{Layer, Settings},
        policy::Source,
    };
    let doc = service::schema(&[
        (
            "websearch.providers",
            "get",
            "/api/websearch/provider",
            "location",
            false,
            200,
        ),
        (
            "websearch.query",
            "post",
            "/api/websearch",
            "location",
            true,
            200,
        ),
    ]);
    let api = Api::discover(&doc).unwrap();
    let scope = api
        .location(None, |_| {
            Ok(Response {
                status: 200,
                body: Some(json!({"directory":"/work",
        "project":{"id":"p","directory":"/work","canonical":"/work"}})),
            })
        })
        .unwrap();
    let scoped = |data: &Value| Response {
        status: 200,
        body: Some(json!({"location":{"directory":"/work"},"data":data})),
    };
    let search = scope
        .search_providers(|_| Ok(scoped(&json!([{"id":"a"},{"id":"b"},{"id":"c"}]))))
        .unwrap();
    let managed = Layer::parse(
        Source::Managed,
        r#"{"policies":[{"action":"websearch.use","resource":"c","effect":"deny"}]}"#,
    )
    .unwrap();
    let settings = Settings::resolve([managed]).unwrap();
    let mut pool = Pool::default();
    let query = query();
    let call = random("one", &query);
    let mut seen = Vec::new();
    let mut requests = 0;
    let result = search
        .execute(
            &mut pool,
            call,
            settings.policies(),
            |a| {
                seen.push(a.provider.to_owned());
                true
            },
            |req| {
                let body = req.body.unwrap();
                assert_eq!(body["query"], query.text());
                let id = body["providerID"].as_str().unwrap();
                assert_ne!(id, "c");
                requests += 1;
                if requests == 1 {
                    return Ok(Response {
                        status: 429,
                        body: None,
                    });
                }
                Ok(scoped(&hit(id)))
            },
        )
        .unwrap();
    assert_eq!(seen.len(), 2);
    assert_ne!(seen[0], seen[1]);
    assert_eq!(result["providerID"], seen[1]);
    assert!(pool.retry_at(&seen[0]).is_some());
    scope.invalidate();
    assert_eq!(
        search.execute(
            &mut pool,
            call,
            settings.policies(),
            |_| panic!(),
            |_| panic!()
        ),
        Err(Failure::Unavailable)
    );
}
