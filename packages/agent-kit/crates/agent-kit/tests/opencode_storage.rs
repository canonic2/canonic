#![cfg(all(feature = "sessions", feature = "relay", unix))]
#[path = "support/opencode.rs"]
mod support;
use canonic_agent_kit::{
    plugin::{
        Host, Plugin,
        storage::{Quota, Store},
    },
    sessions::Error,
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    path::Path,
    sync::{Arc, Mutex},
};
use support::{limits, node, runtime};

fn quota() -> Quota {
    Quota {
        bytes: NonZeroUsize::new(100).expect("budget"),
        page: NonZeroUsize::new(2).expect("page"),
    }
}

#[test]
fn two_hosts_reopen_a_private_store_and_reject_cross_plugin_access() {
    runtime().block_on(async {
        let temp = tempfile::tempdir().expect("home");
        let disk = Arc::new(Mutex::new(BTreeMap::new()));
        for write in [true, false] {
            let initial = disk.lock().expect("snapshot").clone();
            let shared = Arc::clone(&disk);
            let store = Store::open("notes", quota(), initial, move |key, value| {
                let mut saved = shared.lock().expect("writer");
                match value {
                    Some(item) => {
                        saved.insert(key, item);
                    }
                    None => {
                        saved.remove(&key);
                    }
                }
                async { Ok(()) }
            })
            .expect("store");
            let mut host = Host::default();
            host.storage(&store).expect("bind");
            assert!(host.storage(&store).is_err());
            let entry =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-storage.mjs");
            let mut wrong = Host::default();
            wrong.storage(&store).expect("bind");
            let denied = Plugin::open_with(
                node(temp.path()),
                &entry,
                "other",
                json!({}),
                json!({}),
                limits(),
                wrong,
            )
            .await;
            assert!(matches!(denied, Err(Error::Configuration)));
            let plugin = Plugin::open_with(
                node(temp.path()),
                &entry,
                "notes",
                json!({"write":write}),
                json!({}),
                limits(),
                host,
            )
            .await
            .expect("host");
            plugin.close().await.expect("close");
        }
        assert_eq!(disk.lock().expect("stored").len(), 2);
    });
}

#[test]
fn failed_writes_keep_the_previous_value_and_uncertain_writes_require_reload() {
    use std::{
        future::{Future, pending},
        task::{Context, Waker},
    };
    let initial = [("key".to_owned(), json!("old"))];
    let store = Store::open("notes", quota(), initial, |key, value| async move {
        assert_eq!(key, "key");
        if value.is_none() {
            pending::<()>().await;
        }
        Err(Error::Request)
    })
    .expect("store");
    runtime().block_on(async {
        assert!(matches!(
            store
                .write("over".into(), Some(json!("x".repeat(100))))
                .await,
            Err(Error::Limit)
        ));
        assert!(store.write("key".into(), Some(json!("new"))).await.is_err());
        assert_eq!(store.get("key").expect("previous"), Some(json!("old")));
    });
    let mut write = Box::pin(store.write("key".into(), None));
    assert!(
        write
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert!(store.get("key").is_err());
    drop(write);
    assert!(store.scan("", None, None).is_err());
}
