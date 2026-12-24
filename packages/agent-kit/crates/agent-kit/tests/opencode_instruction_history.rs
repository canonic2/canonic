//! Session-owned instruction observations and replay.
#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    api::session::Action,
    definitions::Invalid,
    instructions::history::{ENTRY_BYTES, History, Reading, fingerprint},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write;

#[test]
fn canonical_keys_follow_javascript_and_use_the_native_exponent_thresholds() -> Result<(), Invalid>
{
    let value = json!({"\u{e000}":"tail", "😀":{"z":null, "abc":[1.0, -0.0, 1e-6,1e-7,1e20,1e21,1.25,-0.003]}});
    let wire = r#"{"😀":{"abc":[1,0,0.000001,1e-7,100000000000000000000,1e+21,1.25,-0.003],"z":null},"":"tail"}"#;
    let mut expected = String::new();
    for byte in Sha256::digest(wire.as_bytes()) {
        write!(expected, "{byte:02x}").map_err(|_| Invalid)?;
    }
    assert_eq!(fingerprint(&value)?, expected);
    assert!(fingerprint(&json!(9_007_199_254_740_993_u64)).is_err());
    Ok(())
}

#[test]
fn the_first_read_is_atomic_and_later_missing_sources_are_not_removals() -> Result<(), Invalid> {
    let mut log = History::default();
    let context = json!({"before":"abc","after":2});
    let first = ("api/context", Reading::Value(&context));
    assert!(
        log.prepare(1, [first, ("core/agent", Reading::Unavailable)])
            .is_err()
    );
    assert!(log.prepare(1, [first, first]).is_err());
    assert!(log.through().is_none());
    let initial = log.prepare(1, [first, ("local/same", Reading::Value(&context))])?;
    assert!(initial.initial());
    assert_eq!(initial.additions().len(), 1);
    initial.commit();
    let unchanged = json!({"after":2.0,"before":"abc"});
    let check = log.prepare(
        2,
        [
            ("api/context", Reading::Value(&unchanged)),
            ("local/same", Reading::Unavailable),
        ],
    )?;
    assert!(check.delta().is_empty());
    assert!(check.sequence().is_none());
    check.commit();
    assert_eq!(log.through(), Some(1));
    let changes = [
        ("local/same", Reading::Removed),
        ("api/context", Reading::Value(&Value::Null)),
    ];
    {
        let preview = log.prepare(4, changes)?;
        let rendered: Vec<_> = preview
            .changes()
            .map(|v| (v.key, v.previous, v.current))
            .collect();
        assert_eq!(
            rendered,
            [
                ("local/same", Some(&context), None),
                ("api/context", Some(&context), Some(&Value::Null))
            ]
        );
    }
    assert_eq!(log.get("local/same"), Some(&context));
    log.prepare(4, changes)?.commit();
    assert!(log.get("local/same").is_none());
    assert_eq!(log.get("api/context"), Some(&Value::Null));
    assert_eq!(log.through(), Some(4));
    Ok(())
}

#[test]
fn replay_revalidates_values_and_rewind_drops_all_retired_content() -> Result<(), Invalid> {
    let mut log = History::default();
    log.prepare(3, [])?.commit();
    let one = json!("one");
    let two = json!("two");
    log.prepare(5, [("core/tools/a", Reading::Value(&one))])?
        .commit();
    log.prepare(8, [("core/tools/a", Reading::Value(&two))])?
        .commit();
    log.prepare(9, [("core/tools/a", Reading::Removed)])?
        .commit();
    assert!(log.at(2).is_none());
    assert!(log.at(3).is_some_and(|v| v.is_empty()));
    let mut restored = History::default();
    for (sequence, delta) in log.revisions() {
        if sequence == 5 {
            assert!(restored.replay(sequence, delta, |_| None).is_err());
            assert!(restored.replay(sequence, delta, |_| Some(&two)).is_err());
            assert_eq!(restored.through(), Some(3));
        }
        restored.replay(sequence, delta, |id| log.values().get(id))?;
        assert!(
            restored
                .replay(sequence, delta, |id| log.values().get(id))
                .is_err()
        );
    }
    assert_eq!(restored.at(7).ok_or(Invalid)?["core/tools/a"], &one);
    assert_eq!(restored.at(8).ok_or(Invalid)?["core/tools/a"], &two);
    assert_eq!(restored.values().len(), 2);
    let branch = restored.rewind(8)?;
    assert_eq!(branch.get("core/tools/a"), Some(&one));
    assert_eq!(branch.values().len(), 1);
    assert!(branch.compact(4).is_err());
    let new_epoch = branch.compact(12)?;
    assert!(new_epoch.at(11).is_none());
    assert_eq!(new_epoch.get("core/tools/a"), Some(&one));
    assert!(new_epoch.rewind(12)?.through().is_none());
    assert!(restored.compact(13)?.values().is_empty());
    assert_eq!(log.through(), Some(9));
    Ok(())
}

#[test]
fn instruction_actions_enforce_client_keys_and_the_encoded_byte_limit() {
    let id = "ses_example";
    for key in ["", "A", "-foo", "a/b", "hello world", "a\n", "🦀"] {
        assert!(
            Action::PutInstruction(key, Value::Null)
                .operation(id)
                .is_err()
        );
        assert!(Action::RemoveInstruction(key).operation(id).is_err());
    }
    let exact = json!("é".repeat(ENTRY_BYTES / 2 - 1));
    assert!(
        Action::PutInstruction("x.y_1-z", exact)
            .operation(id)
            .is_ok()
    );
    let overflow = json!("\n".repeat(ENTRY_BYTES / 2));
    assert!(
        Action::PutInstruction("x", overflow.clone())
            .operation(id)
            .is_err()
    );
    let mut log = History::default();
    assert!(
        log.prepare(1, [("api/x", Reading::Value(&overflow))])
            .is_err()
    );
    for key in ["a", "core/", "api/a/b", "a/-", "/test", "x.y/X"] {
        assert!(log.prepare(1, [(key, Reading::Removed)]).is_err());
    }
}
