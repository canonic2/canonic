#![cfg(all(feature = "opencode", feature = "sessions", feature = "relay", unix))]
#[path = "support/opencode.rs"]
mod support;
use canonic_agent_kit::{
    opencode::api::rpc::{Call, Reply},
    plugin::{Host, Interrupt, Plugin},
};
use serde_json::json;
use std::{num::NonZeroU32, path::Path};
use support::{limits, node, runtime};

#[test]
fn cancellation_discards_only_the_active_result_and_blocks_late_host_actions() {
    runtime().block_on(async {
        let temp = tempfile::tempdir().expect("home");
        let rpc = Interrupt::new(NonZeroU32::MIN);
        let tool = Interrupt::new(NonZeroU32::MIN);
        let mut host = Host::default();
        let signals = (rpc.clone(), tool.clone());
        host.provide("storage.get", move |args| {
            match args[0].as_str() {
                Some("rpc") => signals.0.cancel(),
                Some("tool") => signals.1.cancel(),
                _ => panic!("late service call"),
            }
            async { Ok(None) }
        })
        .expect("coordinator");
        let mut plugin = Plugin::open_with(
            node(temp.path()),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-interrupt.mjs"),
            "interrupt",
            json!({}),
            json!({"directory":"/work"}),
            limits(),
            host,
        )
        .await
        .expect("plugin");
        let call = Call {
            id: "gate",
            method: "hold",
            directory: None,
        };
        let first = plugin
            .rpc_with(&call, json!({"wait":"rpc"}), |_| true, Some(&rpc))
            .await
            .expect("ack");
        assert!(first.is_none());
        assert!(rpc.cancelled());
        let skipped = plugin
            .rpc_with(&call, json!({}), |_| panic!("pre-cancelled"), Some(&rpc))
            .await
            .expect("skip");
        assert!(skipped.is_none());
        let reply = plugin
            .rpc(&call, json!({"round":2}), |_| true)
            .await
            .expect("next RPC");
        assert!(matches!(Reply::decode(reply), Ok(Reply::Output(value)) if value["round"] == 2));
        let held = plugin
            .execute_with("hold", json!({"wait":"tool"}), |_, _| true, Some(&tool))
            .await
            .expect("ack");
        assert!(held.is_none());
        assert!(tool.cancelled());
        let value = plugin
            .execute("hold", json!({"round":3}), |_, _| true)
            .await
            .expect("next tool");
        assert_eq!(value["result"]["output"]["round"], 3);
        plugin.close().await.expect("clean shutdown");
    });
}
