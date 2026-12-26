//! Aged cache turnover keeps new observations writable without record edits.

use super::*;
use crate::features::agents::model::{Status, Verification};

fn observation(index: u64) -> Observation {
    Observation {
        agent_id: format!("{index:032x}"),
        observed_at: index,
        status: Status::Idle,
        original_status: "idle".into(),
        verification: Verification::Unverified,
        host_id: "fixture".into(),
        thread_id: format!("thread-{index}"),
        session_id: None,
        workspace: None,
        turn_id: None,
    }
}

#[test]
#[cfg_attr(
    not(unix),
    ignore = "the cache is bound to a workspace directory, which needs a Unix host"
)]
fn aged_cache_persists_new_records_after_more_than_64_agents() {
    let temp = assert_fs::TempDir::new().unwrap();
    let doc = crate::features::task::model::Document {
        workspace_id: "a".repeat(32),
        ..Default::default()
    };
    let reference = crate::features::task::storage::prepare(temp.path(), &doc, None).unwrap();
    for start in [0, 64, 128] {
        transaction(&reference, |cache| {
            for index in start..start + 64 {
                update(cache, observation(index))?;
            }
            Ok(())
        })
        .unwrap();
        let saved = load(Some(&reference)).unwrap();
        assert_eq!(saved.records.len(), 64);
        assert_eq!(
            saved.records.keys().next().unwrap(),
            &format!("{start:032x}")
        );
        assert_eq!(saved.evictions, start);
    }
    assert_eq!(load(Some(&reference)).unwrap().sequence, 192);
}

#[test]
fn byte_pressure_evicts_the_oldest_observations() {
    let mut cache = Observations::default();
    for index in 0..80 {
        let mut old = observation(index);
        old.original_status = "x".repeat(3500);
        update(&mut cache, old).unwrap();
    }
    assert!(storage::encode(&cache).unwrap().len() <= 256 * 1024);
    assert!(cache.evictions > 0);
    assert!(cache.records.contains_key(&format!("{:032x}", 79)));
    assert!(!cache.records.contains_key(&format!("{:032x}", 0)));
}
