#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::{
    acp::{
        Error,
        mcp::{Registrations, configuration, declaration},
    },
    api::mcp::Change,
};
use serde_json::{Value, json};

fn config() -> Value {
    json!({"type":"local","command":["example","--stdio"],"environment":{"LANG":"C"}})
}

#[test]
fn acp_declarations_are_reviewable_without_opening_a_transport() {
    let local = json!({"name":"docs","command":"example","args":["--stdio"],"env":[{"name":"LANG","value":"C"}]});
    assert_eq!(configuration(&local).unwrap(), ("docs", config()));
    let mut remote = json!({"name":"docs","type":"http","url":"https://example.invalid/mcp","headers":[{"name":"X-Scope","value":"sample"}]});
    assert_eq!(
        configuration(&remote).unwrap().1,
        json!({
            "type":"remote","url":"https://example.invalid/mcp","headers":{"X-Scope":"sample"},"oauth":false
        })
    );
    remote["headers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"x-scope","value":"other"}));
    assert!(configuration(&remote).is_err());
    remote["headers"] = json!([{"name":"name","value":"a\nb"}]);
    assert!(configuration(&remote).is_err());
    remote["headers"] = json!([]);
    remote["url"] = json!("file:///example");
    assert!(configuration(&remote).is_err());
    remote["type"] = json!("sse");
    assert!(matches!(configuration(&remote), Err(Error::Capability)));
}

#[test]
fn approved_transports_round_trip_without_silently_discarding_options() -> Result<(), Error> {
    let remote = json!({"type":"remote","url":"https://example.invalid/mcp","headers":{"X-Purpose":"review"},"oauth":false});
    for original in [config(), remote.clone()] {
        let proposal = declaration("notes", &original)?;
        assert_eq!(configuration(&proposal)?, ("notes", original));
    }
    let simple = declaration(
        "view",
        &json!({"type":"local","command":["example"],"enabled":true}),
    )?;
    assert_eq!(
        simple,
        json!({"name":"view","command":"example","args":[],"env":[]})
    );
    for (key, value) in [
        ("enabled", json!(false)),
        ("oauth", json!(true)),
        ("timeout", json!(500)),
        ("headers", json!({"X-Key":"a","x-key":"b"})),
        ("headers", json!({"Tag":"a\nb"})),
        ("url", json!("https://user@example.invalid/")),
    ] {
        let mut invalid = remote.clone();
        invalid[key] = value;
        assert!(declaration("notes", &invalid).is_err());
    }
    assert!(
        declaration(
            "notes",
            &json!({"type":"remote","url":"https://example.invalid"})
        )
        .is_err()
    );
    assert!(declaration("notes", &json!({"type":"local","command":["tool",4]})).is_err());
    Ok(())
}

#[test]
fn reattachment_only_projects_the_reviewed_owners_settings() -> Result<(), Error> {
    let cwd = std::env::current_dir().unwrap();
    let mut ledger = Registrations::new(&cwd)?;
    let first = ledger.attach("one")?;
    let other = ledger.attach("two")?;
    ledger.bind(&first, "docs", config(), |_, _, _, _| true)?;
    ledger.bind(&other, "private", config(), |_, _, _, _| true)?;
    assert!(ledger.declarations(&first, |_, _, _| false).is_err());
    let replacement = ledger.attach("one")?;
    assert!(
        ledger
            .declarations(&first, |_, _, _| panic!("stale lease"))
            .is_err()
    );
    let projection = ledger.declarations(&replacement, |directory, owner, servers| {
        Some(directory) == cwd.to_str()
            && owner == "one"
            && servers.len() == 1
            && servers[0]["name"] == "docs"
    })?;
    assert_eq!(projection, [declaration("docs", &config())?]);
    assert_eq!(ledger.changes()?.len(), 2);
    ledger.close(&replacement)?;
    assert!(ledger.declarations(&replacement, |_, _, _| true).is_err());
    Ok(())
}

#[test]
fn shared_owners_survive_replacement_and_delayed_removal() -> Result<(), Error> {
    let cwd = std::env::current_dir().unwrap();
    let mut ledger = Registrations::new(&cwd)?;
    let first = ledger.attach("one")?;
    let second = ledger.attach("two")?;
    ledger.bind(&first, "docs", config(), |dir, session, name, value| {
        cwd.to_str() == Some(dir) && session == "one" && name == "docs" && value == &config()
    })?;
    assert!(ledger.begin("docs", |_, _, _| false).is_err());
    let add = ledger.begin("docs", |_, _, action| matches!(action, Change::Install(_)))?;
    assert_eq!(add.method, "experimental.mcp.add");
    assert_eq!(add.input["config"], config());
    assert!(
        ledger
            .bind(&second, "docs", config(), |_, _, _, _| false)
            .is_err()
    );
    ledger.bind(&second, "docs", config(), |_, _, _, _| true)?;
    let different = json!({"type":"local","command":["other"]});
    assert!(
        ledger
            .bind(&first, "docs", different.clone(), |_, _, _, _| panic!())
            .is_err()
    );
    let newer = ledger.attach("one")?;
    assert!(ledger.close(&first).is_err());
    ledger.settle(&add, true)?;
    assert!(ledger.settle(&add, true).is_err());
    ledger.close(&newer)?;
    assert!(ledger.changes()?.is_empty());
    ledger.close(&second)?;
    let remove = ledger.begin("docs", |_, _, change| matches!(change, Change::Remove))?;
    assert_eq!(remove.method, "experimental.mcp.remove");
    assert!(remove.input.get("config").is_none());
    let third = ledger.attach("three")?;
    ledger.bind(&third, "docs", different.clone(), |_, _, _, _| true)?;
    assert!(ledger.begin("docs", |_, _, _| panic!()).is_err());
    assert!(ledger.settle(&add, true).is_err());
    ledger.settle(&remove, true)?;
    assert!(ledger.changes()?.contains("docs"));
    let replace = ledger.begin("docs", |_, _, _| true)?;
    assert_eq!(replace.input["config"], different);
    ledger.settle(&replace, true)?;
    assert!(ledger.changes()?.is_empty());
    Ok(())
}

#[test]
fn failed_loads_reconcile_and_location_shutdown_invalidates_old_writes() -> Result<(), Error> {
    let cwd = std::env::current_dir().unwrap();
    let mut ledger = Registrations::new(&cwd)?;
    let mut other = Registrations::new(&cwd)?;
    let lease = ledger.attach("one")?;
    let foreign = other.attach("one")?;
    assert!(ledger.close(&foreign).is_err());
    ledger.bind(&lease, "docs", config(), |_, _, _, _| true)?;
    let add = ledger.begin("docs", |_, _, _| true)?;
    ledger.close(&lease)?;
    ledger.settle(&add, true)?;
    let remove = ledger.begin("docs", |_, _, _| true)?;
    ledger.settle(&remove, false)?;
    assert!(ledger.changes()?.contains("docs"));
    ledger.shutdown();
    assert!(ledger.changes()?.is_empty());
    let lease = ledger.attach("one")?;
    ledger.bind(&lease, "docs", config(), |_, _, _, _| true)?;
    let old = ledger.begin("docs", |_, _, _| true)?;
    ledger.shutdown();
    let current = ledger.begin("docs", |_, _, _| true)?;
    assert!(ledger.settle(&old, true).is_err());
    ledger.settle(&current, false)?;
    assert!(ledger.changes()?.contains("docs"));
    ledger.unbind(&lease, "docs")?;
    assert!(ledger.changes()?.is_empty());
    Ok(())
}
