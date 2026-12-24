#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    config::{Layer, Settings},
    models::{Binding, Selection},
    policy::Source,
};
use serde_json::{Value, json};

fn data() -> Value {
    json!({
        "providers":[{"info":{"id":"vendor","activation":"enabled","integrationID":"team",
             "headers":{"x-route":"base"},"settings":{"mode":1}},
             "sourceConnection":{"type":"credential","id":"blue"}}],
        "active":["vendor"],
        "models":[{"id":"selected","providerID":"vendor","enabled":true,
             "body":{"option":1},"settings":{"mode":2},
             "variants":[{"id":"deep","settings":{"mode":3},"headers":{"x-route":"v"}}]}]
    })
}

fn selected() -> Selection<'static> {
    Selection {
        provider: "vendor",
        model: "selected",
        variant: Some("deep"),
        binding: Binding::Credential("blue"),
    }
}

#[test]
fn explicit_variant_composes_once_and_every_dispatch_checks_the_current_account() {
    let catalog = data();
    let settings = Settings::resolve([]).unwrap();
    let mut request = selected();
    let chosen = request.resolve(&catalog, settings.policies()).unwrap();
    assert_eq!(
        chosen.request,
        json!({"headers":{"x-route":"v"},"body":{"option":1},"settings":{"mode":3}})
    );
    assert_eq!(catalog, data());
    request.variant = None;
    assert_eq!(
        request
            .resolve(&catalog, settings.policies())
            .unwrap()
            .request["settings"]["mode"],
        2
    );
    request.variant = Some("missing");
    assert!(request.resolve(&catalog, settings.policies()).is_err());
    request.variant = Some("deep");
    for binding in [
        Binding::Anonymous,
        Binding::Environment("blue"),
        Binding::Credential("red"),
    ] {
        request.binding = binding;
        assert!(request.resolve(&catalog, settings.policies()).is_err());
    }
    let layer = Layer::parse(
        Source::Managed,
        r#"{"policies":[{"action":"integration.use","resource":"team#blue","effect":"deny"}]}"#,
    )
    .unwrap();
    let blocked = Settings::resolve([layer]).unwrap();
    assert!(selected().resolve(&catalog, blocked.policies()).is_err());
}

#[test]
fn ambiguity_disabled_providers_and_inactive_models_never_select_a_fallback() {
    let settings = Settings::resolve([]).unwrap();
    let refused = |v: &Value| assert!(selected().resolve(v, settings.policies()).is_err());
    for field in ["providers", "models"] {
        let mut snapshot = data();
        let first = snapshot[field][0].clone();
        snapshot[field].as_array_mut().unwrap().push(first);
        refused(&snapshot);
    }
    let mut snapshot = data();
    snapshot["active"] = json!([]);
    refused(&snapshot);
    let mut snapshot = data();
    snapshot["providers"][0]["info"]["activation"] = "disabled".into();
    refused(&snapshot);
    let mut snapshot = data();
    snapshot["models"][0]["enabled"] = false.into();
    refused(&snapshot);
}

#[cfg(all(feature = "sessions", feature = "relay", unix))]
#[path = "support/opencode.rs"]
mod support;

#[cfg(all(feature = "sessions", feature = "relay", unix))]
#[test]
fn active_sources_replay_after_switch_and_only_admitted_methods_can_propose_turns() {
    use canonic_agent_kit::plugin::{Delivery, Host, Invocation, Plugin};
    use std::{path::Path, sync::mpsc};
    support::runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let approved = json!({"active":{"vendor":{"type":"credential","id":"blue"}}});
        let mut host = Host::new(approved.clone(), json!({"version":"test"}));
        host.provide("integration.connection.active", |args| async move {
            assert_eq!(args, [json!("vendor")]);
            Ok(Some(json!({"id":"blue","type":"credential"})))
        })
        .unwrap();
        let (tx, rx) = mpsc::channel();
        host.provide("session.prompt", move |args| {
            tx.send(args).expect("active receiver");
            async { Ok(None) }
        })
        .unwrap();
        assert!(
            host.provide("session.prompt", |_| async { Ok(None) })
                .is_err()
        );
        let mut plugin = Plugin::open_with(
            support::node(temp.path()),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-catalog.mjs"),
            "inventory",
            json!({}),
            json!({"directory":temp.path()}),
            support::limits(),
            host,
        )
        .await
        .unwrap();
        let settings = Settings::resolve([]).unwrap();
        let first = plugin.catalogs(None).await.unwrap();
        let resolved = selected().resolve(&first, settings.policies()).unwrap();
        assert_eq!(resolved.model["name"], "candidate");
        assert_eq!(first["preferred"]["modelID"], "selected");
        assert_eq!(first["mcp"][0][1]["disabled"], true);
        assert_eq!(first["reference"][0][0], "intro");
        assert_eq!(first["skill"][0]["name"], "refreshed");
        assert_eq!(first["integration"][0]["methods"][0]["id"], "job");
        let changed = json!({"active":{"vendor":{"type":"credential","id":"red"}}});
        let hidden = plugin.catalogs(Some(&changed)).await.unwrap();
        assert_eq!(hidden["models"], json!([]));
        assert!(hidden.get("preferred").is_none());
        assert_eq!(plugin.catalogs(Some(&approved)).await.unwrap(), first);
        let call = Invocation {
            name: "check",
            session: "s",
            prompt: &json!({"text":"go","attachments":[{"id":"a"}]}),
            delivery: Delivery::Queue,
        };
        assert!(plugin.command(&call, |_, _| false).await.is_err());
        assert!(rx.try_recv().is_err());
        plugin
            .command(&call, |item, v| {
                item["name"] == "check" && v["delivery"] == "queue"
            })
            .await
            .unwrap();
        assert_eq!(
            rx.try_recv().unwrap(),
            [json!({"text":"go","attachments":[{"id":"a"}],"sessionID":"s","delivery":"queue"})]
        );
        plugin.close().await.unwrap();
    });
}
