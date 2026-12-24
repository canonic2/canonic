//! Public discovery with private native frames from independent account clients.
#![cfg(feature = "relay")]

#[path = "codex_models/tiers.rs"]
mod tiers;

use canonic_agent_kit::{
    codex::{
        accounts::{Client, Event, Reply},
        models::{CacheWatch, Options, Query, Refresh, Selection, ThreadTier},
    },
    relay::{Launch, LaunchOptions},
    terminal::Provider,
};
use serde_json::{Value, json};
use std::{
    fs,
    time::{Duration, Instant},
};

fn row(id: &str) -> Value {
    json!({"id":id,"model":format!("slug-{id}"),"displayName":format!("Name {id}"),
        "hidden":false,"isDefault":id=="a",
        "inputModalities":["text","audio","other"],
        "supportedReasoningEfforts":[{"reasoningEffort":"high","description":"More"}],
        "defaultReasoningEffort":"high",
        "serviceTiers":[{"id":"priority","name":"Fast","description":"Optional"}],
        "defaultServiceTier":"priority","additionalSpeedTiers":["obsolete"],
        "upgrade":{"future":true}})
}

fn response(frame: &Value, data: Value) -> Value {
    let mut reply = json!({"id":frame["id"]});
    reply["result"] = data;
    reply
}

fn reply(client: &mut Client, frame: &Value, data: Value) -> Reply {
    let Event::Reply { result, .. } = client.receive(response(frame, data)).expect("valid frame")
    else {
        panic!("missing reply")
    };
    result
}

fn page(rows: Vec<Value>, next: Option<&str>) -> Value {
    let mut result = json!({"nextCursor":next});
    result["data"] = Value::Array(rows);
    result
}

#[test]
fn native_pages_preserve_filters_and_expose_only_complete_valid_choices() {
    let mut client = Client::attached().unwrap();
    let first = client
        .models(Query {
            provider: Some("custom".into()),
            limit: Some(2),
            include_hidden: false,
        })
        .unwrap();
    assert_eq!(first["method"], "model/list");
    let params = json!({"modelProvider":"custom","includeHidden":false,"limit":2});
    assert_eq!(first["params"], params);
    assert!(client.more_models().is_err());
    let mut hidden = row("restricted");
    hidden["hidden"] = json!(true);
    let result = reply(
        &mut client,
        &first,
        page(vec![row("a"), hidden], Some("opaque/1+")),
    );
    assert!(
        matches!(result,Reply::Models(progress) if progress.received==2 && progress.available==1 && progress.more)
    );
    assert!(client.catalog().is_none());
    let second = client.more_models().unwrap();
    let mut expected = params;
    expected["cursor"] = json!("opaque/1+");
    assert_eq!(second["params"], expected);
    let mut legacy = row("b");
    legacy["serviceTiers"] = json!([]);
    legacy["additionalSpeedTiers"] = json!(["fast"]);
    legacy["defaultReasoningEffort"] = json!("unavailable");
    let complete = reply(&mut client, &second, page(vec![legacy], None));
    assert!(matches!(complete,Reply::Models(progress) if progress.available==2 && !progress.more));
    assert!(client.more_models().is_err());

    let catalog = client.catalog().unwrap();
    assert_eq!(catalog.provider(), Some("custom"));
    assert_eq!(catalog.suggested().unwrap().id(), "a");
    assert_eq!(
        catalog.preferred(&["hidden", "b", "a"]).unwrap().slug(),
        "slug-b"
    );
    assert!(catalog.get("restricted").is_none());
    let a = catalog.get("a").unwrap();
    assert_eq!(a.display_name(), "Name a");
    assert_eq!(a.default_effort(), Some("high"));
    assert_eq!(a.default_service_tier(), Some("priority"));
    assert_eq!(a.modalities(), ["text", "audio", "other"]);
    assert_eq!(a.raw()["upgrade"]["future"], true);
    let b = catalog.get("b").unwrap();
    assert_eq!(b.service_tiers()[0].id, "fast");
    assert_eq!(b.default_service_tier(), None);
    assert_eq!(b.default_effort(), None);
}

#[test]
fn choices_use_advertised_controls_and_expire_one_turn_overrides() {
    let mut client = Client::attached().unwrap();
    let request = client
        .models(Query {
            provider: Some("custom".into()),
            ..Query::default()
        })
        .unwrap();
    let mut other = row("b");
    other["serviceTiers"] = json!([]);
    reply(&mut client, &request, page(vec![row("a"), other], None));
    let catalog = client.catalog().unwrap();
    let options = Options {
        effort: Some("high".into()),
        service_tier: ThreadTier::Named("priority".into()),
        service_tier_for_turn: Some("default".into()),
    };
    let selected = catalog.select("a", options.clone()).unwrap();
    assert_eq!(
        selected.thread_params(),
        json!({"model":"slug-a","modelProvider":"custom","serviceTier":"priority"})
    );
    assert_eq!(
        selected.turn_params(),
        json!({"effort":"high","serviceTierForTurn":"default"})
    );
    assert_eq!(selected.continued().turn_params(), json!({"effort":"high"}));
    assert!(catalog.select("b", options).is_err());
    assert!(
        catalog
            .select(
                "a",
                Options {
                    effort: Some("missing".into()),
                    ..Options::default()
                }
            )
            .is_err()
    );
    assert!(
        catalog
            .select(
                "a",
                Options {
                    service_tier_for_turn: Some("obsolete".into()),
                    ..Options::default()
                }
            )
            .is_err()
    );
    assert!(catalog.select("missing", Options::default()).is_err());
}

#[test]
fn replacement_and_account_notifications_retire_only_their_own_lists() {
    let mut client = Client::attached().unwrap();
    let obsolete = client.models(Query::default()).unwrap();
    let recent = client.models(Query::default()).unwrap();
    reply(&mut client, &recent, page(vec![row("a")], Some("next")));
    let next = client.more_models().unwrap();
    assert!(matches!(
        reply(&mut client, &obsolete, page(vec![row("old")], None)),
        Reply::Stale
    ));
    assert!(matches!(
        reply(&mut client, &next, page(vec![row("b")], None)),
        Reply::Models(_)
    ));
    let previous = client
        .catalog()
        .unwrap()
        .page(None, Some(1))
        .unwrap()
        .next
        .unwrap();

    let usage = client.usage().unwrap();
    assert!(matches!(
        client
            .receive(json!({"method":"model/list/changed","params":{"source":"native"}}))
            .unwrap(),
        Event::ModelsChanged(_)
    ));
    assert!(client.catalog().is_none());
    assert!(matches!(
        reply(&mut client, &usage, json!({})),
        Reply::Usage(_)
    ));
    let listing = client.models(Query::default()).unwrap();
    reply(&mut client, &listing, page(vec![row("current")], None));
    let catalog = client.catalog().unwrap();
    assert!(catalog.get("old").is_none());
    assert!(catalog.page(Some(&previous), None).is_err());

    let pending = client.models(Query::default()).unwrap();
    client
        .receive(json!({"method":"account/updated","params":{"authMode":"new"}}))
        .unwrap();
    assert!(matches!(
        reply(&mut client, &pending, page(vec![row("old")], None)),
        Reply::Stale
    ));
    assert!(client.more_models().is_err());
    assert!(client.catalog().is_none());
}

fn effort_catalog(client: &mut Client) {
    let request = client.models(Query::default()).expect("model request");
    let mut supported = row("native");
    supported["supportedReasoningEfforts"] = json!([
        {"reasoningEffort":"medium"},{"reasoningEffort":"high"}
    ]);
    let mut custom = supported.clone();
    custom["id"] = json!("custom");
    custom["model"] = json!("custom-model");
    custom["isCustom"] = json!(true);
    reply(
        client,
        &request,
        page(vec![supported, row("other"), custom], None),
    );
}

fn effort_config(value: &str) -> Value {
    json!({"config":{"model_reasoning_effort":value,"unrelated":"private"}})
}

#[test]
fn instance_effort_is_opt_in_exact_and_limited_to_advertised_native_models() {
    let mut client = Client::attached().expect("connected");
    let config = client.config(None, false).expect("instance");
    reply(&mut client, &config, effort_config("medium"));
    assert!(
        client
            .select_with_effort("native", Options::default())
            .is_err()
    );
    effort_catalog(&mut client);
    let selected = client
        .select_with_effort("native", Options::default())
        .expect("supported");
    let thread = json!({"model":"slug-native","config":{"model_reasoning_effort":"medium"}});
    assert_eq!(selected.thread_params(), thread);
    assert_eq!(selected.turn_params(), json!({"effort":"medium"}));
    assert_eq!(selected.continued().thread_params(), thread);
    for id in ["other", "custom"] {
        let selection = client
            .select_with_effort(id, Options::default())
            .expect("fallback");
        assert_eq!(selection.turn_params(), json!({"effort":"high"}));
    }
    let explicit = Options {
        effort: Some("high".into()),
        ..Options::default()
    };
    let chosen = client
        .select_with_effort("native", explicit)
        .expect("explicit");
    assert_eq!(
        chosen.thread_params()["config"]["model_reasoning_effort"],
        "high"
    );
    assert_eq!(chosen.turn_params()["effort"], "high");
    let invalid = Options {
        effort: Some("unsupported".into()),
        ..Options::default()
    };
    assert!(client.select_with_effort("native", invalid).is_err());
    let inherited = client
        .catalog()
        .expect("complete")
        .select("native", Options::default())
        .expect("unchanged");
    assert_eq!(inherited.thread_params(), json!({"model":"slug-native"}));
    assert_eq!(inherited.turn_params(), json!({}));
}

#[test]
fn instance_effort_drops_stale_replies_and_cannot_cross_profiles_or_checkouts() {
    let mut client = Client::attached().expect("connected");
    effort_catalog(&mut client);
    let effort = |client: &Client| {
        client
            .select_with_effort("native", Options::default())
            .expect("selection")
            .options()
            .effort
            .clone()
    };
    let old = client.config(None, false).expect("old");
    let current = client.config(None, false).expect("current");
    reply(&mut client, &current, effort_config("Medium"));
    assert!(matches!(
        reply(&mut client, &old, effort_config("medium")),
        Reply::Stale
    ));
    assert_eq!(effort(&client).as_deref(), Some("high"));
    let global = client.config(None, false).expect("global");
    reply(&mut client, &global, effort_config("medium"));
    let project = client.config(Some("/work"), false).expect("project");
    reply(&mut client, &project, effort_config("high"));
    assert_eq!(effort(&client).as_deref(), Some("medium"));
    let mut other = Client::attached().expect("other");
    effort_catalog(&mut other);
    assert_eq!(effort(&other).as_deref(), Some("high"));
    client
        .receive(json!({"method":"account/updated","params":{"authMode":null}}))
        .expect("switch");
    effort_catalog(&mut client);
    assert_eq!(effort(&client).as_deref(), Some("high"));
    let refresh = client.config(None, false).expect("refresh");
    reply(&mut client, &refresh, effort_config("medium"));
    let failed = client.config(None, false).expect("replacement");
    client
        .receive(json!({"id":failed["id"],"error":{"code":-1}}))
        .expect("failure");
    assert_eq!(effort(&client).as_deref(), Some("high"));
}

#[test]
fn provider_settings_and_silent_identity_changes_do_not_cross_profiles() {
    let mut client = Client::attached().unwrap();
    let request = client.providers().unwrap();
    assert_eq!(request["method"], "modelProvider/list");
    let data = json!({"data":[{"id":"custom","name":"Custom","canEdit":true,"settings":{"extension":true}}],
        "canChangeDefault":true,"defaultProviderId":"custom"});
    assert!(matches!(reply(&mut client,&request,data.clone()),Reply::Providers(v) if v==data));
    let account =
        |id: &str| json!({"account":{"type":"chatgpt"},"requiresOpenaiAuth":true,"userId":id});
    let status = client.read(false).unwrap();
    reply(&mut client, &status, account("one"));
    let request = client
        .models(Query {
            include_hidden: true,
            ..Query::default()
        })
        .unwrap();
    let mut hidden = row("hidden");
    hidden["hidden"] = json!(true);
    reply(&mut client, &request, page(vec![hidden], None));
    let status = client.read(false).unwrap();
    reply(&mut client, &status, account("one"));
    let catalog = client.catalog().unwrap();
    assert!(catalog.get("hidden").is_some());
    assert!(catalog.preferred(&["hidden"]).is_none());
    let status = client.read(false).unwrap();
    reply(&mut client, &status, account("two"));
    assert!(client.catalog().is_none());
}

#[test]
fn cursor_cycles_page_overflows_duplicates_and_invalid_models_never_publish() {
    let mut malformed = row("model");
    malformed["serviceTiers"] = json!([{"reasoningEffort":"high"}]);
    let mut invalid = Client::attached().unwrap();
    let request = invalid.models(Query::default()).unwrap();
    assert!(
        invalid
            .receive(response(&request, page(vec![malformed], None)))
            .is_err()
    );
    let mut client = Client::attached().unwrap();
    for limit in [0, 101] {
        assert!(
            client
                .models(Query {
                    limit: Some(limit),
                    ..Query::default()
                })
                .is_err()
        );
    }
    for bad in [
        page(vec![], Some("again")),
        page(vec![row("a")], None),
        page(vec![row("")], None),
        page(vec![row("b"), row("c")], None),
        json!({"data":"invalid"}),
        json!({"data":[],"nextCursor":23}),
    ] {
        let mut client = Client::attached().unwrap();
        let request = client
            .models(Query {
                limit: Some(1),
                ..Query::default()
            })
            .unwrap();
        reply(&mut client, &request, page(vec![row("a")], Some("again")));
        let next = client.more_models().unwrap();
        assert!(client.receive(response(&next, bad)).is_err());
        assert!(client.catalog().is_none());
    }
}

#[test]
fn empty_continuations_are_bounded_and_failed_refreshes_cannot_publish() {
    let mut client = Client::attached().unwrap();
    let mut request = client.models(Query::default()).unwrap();
    for index in 1..128 {
        let receipt = reply(
            &mut client,
            &request,
            page(vec![], Some(&index.to_string())),
        );
        assert!(matches!(receipt,Reply::Models(progress) if progress.more));
        request = client.more_models().unwrap();
    }
    assert!(
        client
            .receive(response(&request, page(vec![], Some("overflow"))))
            .is_err()
    );
    assert!(client.catalog().is_none());

    let mut client = Client::attached().unwrap();
    let first = client.models(Query::default()).unwrap();
    reply(&mut client, &first, page(vec![row("a")], Some("second")));
    let second = client.more_models().unwrap();
    let failure = json!({"id":second["id"],"error":{"code":-32600,"message":"private"}});
    assert!(matches!(
        client.receive(failure).unwrap(),
        Event::Reply {
            result: Reply::Failed { code: Some(-32600) },
            ..
        }
    ));
    assert!(client.catalog().is_none());
    assert!(client.more_models().is_err());
}

#[test]
fn local_pages_honor_byte_limits_and_preserve_oversized_single_entries() {
    let mut client = Client::attached().unwrap();
    let request = client.models(Query::default()).unwrap();
    let mut large = row("large");
    large["extra"] = json!("x".repeat(270 * 1024));
    reply(
        &mut client,
        &request,
        page(vec![row("a"), large, row("b")], None),
    );
    let catalog = client.catalog().unwrap();
    let first = catalog.page(None, None).unwrap();
    assert_eq!(first.items.len(), 1);
    let middle = catalog.page(first.next.as_ref(), Some(100)).unwrap();
    assert_eq!(middle.items.len(), 1);
    assert_eq!(middle.items[0].id(), "large");
    let last = catalog.page(middle.next.as_ref(), None).unwrap();
    assert_eq!(last.items[0].id(), "b");
    assert!(last.next.is_none());
    assert!(catalog.page(None, Some(0)).is_err());
    assert!(catalog.page(None, Some(101)).is_err());
}

#[test]
fn explicit_selection_rejects_mismatched_launch_and_preserves_omission_and_clear() {
    let auto = Selection::new("custom".into(), None, Options::default()).unwrap();
    assert_eq!(auto.thread_params(), json!({"model":"custom"}));
    assert_eq!(auto.turn_params(), json!({}));
    assert!(
        Launch::new(Provider::Claude, "hi", LaunchOptions::default())
            .unwrap()
            .codex_model(auto.clone())
            .is_err()
    );
    let options = LaunchOptions {
        model: Some("different".into()),
        ..LaunchOptions::default()
    };
    assert!(
        Launch::new(Provider::Codex, "hi", options)
            .unwrap()
            .codex_model(auto)
            .is_err()
    );
    let explicit = Options {
        service_tier: ThreadTier::Clear,
        ..Options::default()
    };
    let clear = Selection::new("custom".into(), None, explicit).unwrap();
    assert_eq!(
        clear.thread_params(),
        json!({"model":"custom","serviceTier":null})
    );
    assert!(Selection::new("custom".into(), Some(" ".into()), Options::default()).is_err());
}

#[test]
fn a_bounded_profile_watch_reports_change_or_expiry_without_accepting_cached_models() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().canonicalize().unwrap();
    let now = Instant::now();
    let end = now + Duration::from_secs(4);
    let mut first = CacheWatch::start(&home, Some("editor"), end).unwrap();
    assert!(CacheWatch::start(&home, Some("../other"), end).is_err());
    fs::write(home.join("models_cache.json"), r#"{"fetched_at":"old"}"#).unwrap();
    let mut other = CacheWatch::start(&home, None, end).unwrap();
    assert_eq!(first.poll(now).unwrap(), Refresh::Waiting);
    let path = home.join("models_cache.editor.json");
    fs::write(&path, r#"{"fetched_at":"new","models":["untrusted"]}"#).unwrap();
    assert_eq!(first.poll(now).unwrap(), Refresh::Changed);
    assert_eq!(other.poll(now).unwrap(), Refresh::Waiting);
    assert_eq!(other.poll(end).unwrap(), Refresh::Expired);
    fs::write(&path, "{}").unwrap();
    assert!(CacheWatch::start(&home, Some("editor"), end).is_err());
    assert_eq!(first.poll(end).unwrap(), Refresh::Changed);
}
