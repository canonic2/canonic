//! Bounded, fixture-owned barriers for native failure acceptance, absent in release builds.
use std::{path::Path, time::Instant};

pub(crate) fn retirement_error(root: &Path, attempt: &str) -> bool {
    #[cfg(not(debug_assertions))]
    {
        let _ = (root, attempt);
        false
    }
    #[cfg(debug_assertions)]
    {
        if std::env::var_os("HUB_TEST_USER_DIR").is_none() {
            return false;
        }
        let path = root.join("handover-test-retirement-error.json");
        if !std::fs::metadata(&path).is_ok_and(|m| m.len() <= 4096) {
            return false;
        }
        let requested = crate::workspaces::storage::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|value| value == serde_json::json!({"attempt": attempt}));
        if requested {
            let _ = crate::workspaces::storage::atomic(
                &root.join("handover-test-retirement-hit.json"),
                serde_json::json!({"attempt": attempt, "pid": std::process::id()})
                    .to_string()
                    .as_bytes(),
            );
        }
        requested
    }
}

pub(crate) fn wait(root: &Path, attempt: &str, stage: &str, deadline: Instant) {
    #[cfg(not(debug_assertions))]
    let _ = (root, attempt, stage, deadline);
    #[cfg(debug_assertions)]
    {
        use crate::workspaces::storage;
        use serde::Deserialize;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Barrier {
            attempt: String,
            stage: String,
        }
        if std::env::var_os("HUB_TEST_USER_DIR").is_none() {
            return;
        }
        let path = root.join("handover-test.json");
        if !std::fs::metadata(&path).is_ok_and(|m| m.len() <= 4096) {
            return;
        }
        let Ok(barrier) = storage::read(&path).and_then(|bytes| storage::decode::<Barrier>(&bytes))
        else {
            return;
        };
        if barrier.attempt != attempt || barrier.stage != stage {
            return;
        }
        let Ok(process) = crate::execution::process::native::identity(std::process::id()) else {
            return;
        };
        let handover_phase = storage::Store::snapshot(root)
            .ok()
            .and_then(|state| state.handover.map(|record| record.phase));
        let hit = serde_json::json!({"attempt":attempt,"stage":stage,"process":process,"handover_phase":handover_phase});
        if storage::atomic(
            &root.join("handover-test-hit.json"),
            &hit.to_string().into_bytes(),
        )
        .is_err()
        {
            return;
        }
        while path.exists() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

/// Drop one post-adoption acknowledgement after the guard has durably changed
/// its owner. The caller must reconcile authenticated authority without replay.
pub(crate) fn drop_adopt_reply(root: &Path, attempt: &str) -> bool {
    #[cfg(not(debug_assertions))]
    {
        let _ = (root, attempt);
        false
    }
    #[cfg(debug_assertions)]
    {
        if std::env::var_os("HUB_TEST_USER_DIR").is_none() {
            return false;
        }
        let path = root.join("handover-test.json");
        if !std::fs::metadata(&path).is_ok_and(|m| m.len() <= 4096) {
            return false;
        }
        let Ok(bytes) = crate::workspaces::storage::read(&path) else {
            return false;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return false;
        };
        if value != serde_json::json!({"attempt":attempt,"stage":"adopt_reply"}) {
            return false;
        }
        if std::fs::remove_file(path).is_err() {
            return false;
        }
        let hit = serde_json::json!({"attempt":attempt,"stage":"adopt_reply"});
        let _ = crate::workspaces::storage::atomic(
            &root.join("handover-test-hit.json"),
            hit.to_string().as_bytes(),
        );
        true
    }
}
