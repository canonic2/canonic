#![cfg(all(feature = "sessions", feature = "relay", unix))]
use canonic_agent_kit::plugin::{EventDelivery, Host, Plugin};
use serde_json::json;
use std::{num::NonZeroU32, path::Path};
#[path = "support/opencode.rs"]
mod support;

#[test]
fn filtered_delivery_refuses_partial_fanout_and_allows_a_single_retry() {
    support::runtime().block_on(async {
        let home = tempfile::tempdir().unwrap();
        let mut host = Host::default();
        assert!(host.effect(Path::new("relative.mjs")).is_err());
        host.events(NonZeroU32::MIN);
        let mut plugin = Plugin::open_with(
            support::node(home.path()),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-events.mjs"),
            "example.events",
            json!({}),
            json!({}),
            support::limits(),
            host,
        )
        .await
        .unwrap();
        assert!(
            plugin
                .event(&json!({"type":"server.connected"}))
                .await
                .is_err()
        );
        let one = json!({"type":"config.updated","id":"evt_1"});
        let two = json!({"type":"config.updated","id":"evt_2"});
        assert_eq!(plugin.event(&one).await.unwrap(), EventDelivery::Queued(2));
        assert_eq!(
            plugin
                .hook("session.context", json!({"read":true}))
                .await
                .unwrap()["first"],
            one
        );
        assert_eq!(plugin.event(&two).await.unwrap(), EventDelivery::Full);
        assert_eq!(
            plugin
                .hook("session.context", json!({"second":true}))
                .await
                .unwrap()["next"],
            one
        );
        assert_eq!(plugin.event(&two).await.unwrap(), EventDelivery::Queued(2));
        let read = plugin
            .hook(
                "session.context",
                json!({"read":true,"second":true,"stop":true}),
            )
            .await
            .unwrap();
        assert_eq!(read["first"], two);
        assert_eq!(read["next"], two);
        assert_eq!(plugin.event(&one).await.unwrap(), EventDelivery::Queued(1));
        plugin.close().await.unwrap();
    });
}
