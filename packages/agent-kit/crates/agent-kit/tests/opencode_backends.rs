#![cfg(all(feature = "sessions", feature = "relay", unix))]
#[path = "support/opencode.rs"]
mod support;
use canonic_agent_kit::plugin::{
    Plugin,
    backend::{Outcome, Registry},
};
use serde_json::json;
use std::path::Path;
use support::{limits, node, runtime};

async fn open(home: &Path) -> Plugin {
    Plugin::open(
        node(home),
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-backends.mjs"),
        "providers",
        json!({}),
        json!({}),
        limits(),
    )
    .await
    .expect("plugin")
}

async fn check_queries(plugin: &mut Plugin, list: &Registry) {
    let query = list
        .method("websearch", "search", "execute")
        .expect("search");
    assert_eq!(query.identity(), ("websearch", "search", "execute"));
    assert_eq!(list.items()["websearch"]["selected"], false);
    assert!(
        plugin
            .backend(&query, json!({"query":"private"}), None, |_, _| false)
            .await
            .is_err()
    );
    let result = plugin
        .backend(&query, json!({"query":"example"}), None, |meta, input| {
            meta["id"] == "search" && input["query"] == "example"
        })
        .await
        .expect("query");
    assert!(matches!(result,Outcome::Returned(data) if data[0]["title"]=="example"));
    let info = list.method("vcs", "local", "info").expect("vcs");
    let result = plugin
        .backend(&info, json!({"worktree":"/work"}), None, |_, _| true)
        .await
        .expect("info");
    assert!(matches!(result,Outcome::Returned(data) if data["branch"]["current"]=="/work"));
    let init = list.method("vcs", "local", "init").expect("initializer");
    let result = plugin
        .backend(&init, json!({"worktree":"/work"}), None, |_, _| true)
        .await
        .expect("init");
    assert!(matches!(result,Outcome::Returned(data) if data.is_null()));
}

#[test]
fn worktrees_use_the_recorded_owner_and_never_retry_a_force_request() {
    runtime().block_on(async {
        let temp = tempfile::tempdir().expect("home");
        let mut plugin = open(temp.path()).await;
        let list = plugin.backends().await.expect("catalog");
        check_queries(&mut plugin, &list).await;
        assert_eq!(list.items()["worktree"]["selected"], "new");
        assert!(list.method("worktree", "unavailable", "remove").is_none());
        let remove = list.method("worktree", "saved", "remove").expect("owner");
        let input = json!({"directory":"/work/checkout","force":false});
        let result = plugin
            .backend(&remove, input.clone(), None, |item, args| {
                item["id"] == "saved" && args["force"] == false
            })
            .await
            .expect("attempt");
        assert!(matches!(result, Outcome::ForceRequired));
        let state = plugin
            .hook("session.context", json!({"close":true}))
            .await
            .expect("dispose");
        assert_eq!(state["removals"], 1);
        let result = plugin
            .backend(&remove, input, None, |_, _| true)
            .await
            .expect("old selection");
        assert!(matches!(result, Outcome::Stale));
        let current = plugin.backends().await.expect("fresh");
        assert_eq!(current.items()["worktree"]["selected"], "saved");
        let list = current.method("worktree", "saved", "list").expect("owner");
        let result = plugin
            .backend(&list, json!("/work"), None, |_, _| true)
            .await
            .expect("roots");
        assert!(matches!(result,Outcome::Returned(data) if data[0]["directory"]=="/work"));
        let prior = plugin.generation();
        let candidate = open(temp.path()).await;
        let _ = plugin.reload(&prior, candidate, |_| true).await;
        let result = plugin
            .backend(&list, json!("/work"), None, |_, _| {
                panic!("wrong generation")
            })
            .await
            .expect("stale");
        assert!(matches!(result, Outcome::Stale));
        plugin.close().await.expect("closed");
    });
}
