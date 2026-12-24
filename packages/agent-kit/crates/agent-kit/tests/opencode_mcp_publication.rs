#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::{
    Format, document,
    entries::{Connection, EnvValue, OAuth},
    hosts,
    opencode::mcp::{
        Mode, Plan,
        publication::{Edit, Entry, Error, Options, edit},
    },
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn local() -> Entry {
    Entry::encode(
        &Connection::Stdio {
            command: "acme",
            args: &["serve".into(), "--local".into()],
            cwd: Some("tools"),
            env: &BTreeMap::from([
                (
                    "API_KEY".into(),
                    EnvValue::Reference("EXAMPLE_TOKEN".into()),
                ),
                ("STYLE".into(), EnvValue::Literal("plain".into())),
            ]),
        },
        Options::default(),
    )
    .expect("stdio definition")
}

fn remote() -> Entry {
    Entry::parse(json!({"type":"remote","url":"https://example.com/mcp","identity":"service",
        "oauth":{"client_id":"example","client_secret":"{env:EXAMPLE_SECRET}","scope":"tools.read",
            "auth_server_metadata_url":"https://example.com/.well-known/oauth-authorization-server"}
    })).expect("remote definition")
}

fn read(source: &str, name: &str) -> Value {
    document::edit_path(source, Format::Jsonc, &["mcp", "servers"], name, None)
        .expect("document")
        .0
        .expect("nested entry")
}

#[test]
fn v2_round_trip_keeps_native_references_and_only_selected_policy() {
    let entry = local();
    assert_eq!(
        entry.value(),
        &json!({
            "type":"local","command":["acme","serve","--local"],"cwd":"tools",
            "environment":{"API_KEY":"{env:EXAMPLE_TOKEN}","STYLE":"plain"}
        })
    );
    let connection = Connection::Http {
        url: "https://example.com/api",
        headers: &BTreeMap::from([("X-Account".into(), "one".into())]),
        oauth: Some(OAuth {
            client_id: "test",
            callback_url: "http://127.0.0.1:4333/return",
            callback_port: 4333,
        }),
    };
    assert!(hosts::entry("opencode", "docs", &connection).is_err());
    let next = Entry::encode(
        &connection,
        Options {
            protocol: Some(Mode::Discover),
            pool: Some(false),
            disabled: Some(false),
            codemode: Some(true),
            startup_ms: Some(250),
            execution_ms: Some(700),
            catalog_ms: None,
        },
    )
    .unwrap();
    assert_eq!(
        next.value(),
        &json!({"type":"remote","url":"https://example.com/api","headers":{"X-Account":"one"},
            "oauth":{"client_id":"test","redirect_uri":"http://127.0.0.1:4333/return","callback_port":4333},
            "protocol":"2026-07-28","pool":false,"disabled":false,"codemode":true,
            "timeout":{"startup":250,"execution":700}
        })
    );
    let source = edit("{}", Format::Json, "docs", Edit::Create(&next)).unwrap();
    let config: Value = serde_json::from_str(&source).unwrap();
    let plan = Plan::parse(&config["mcp"], "docs", |_| panic!()).unwrap();
    assert_eq!(plan.mode, Mode::Discover);
    assert!(!plan.pool);
    assert_eq!(plan.timeouts.execution.as_millis(), 700);
}

#[test]
fn private_jsonc_edits_preserve_neighbors_and_require_a_matching_receipt() {
    let text = "{\n// local\n\"mcp\":{\"timeout\":{\"catalog\":3000},\"servers\":{\"other\":{\"type\":\"remote\",\"url\":\"https://example.com\"}}},\n\"model\":\"custom\",\n}";
    let first = local();
    let added = edit(text, Format::Jsonc, "docs", Edit::Create(&first)).unwrap();
    assert_eq!(read(&added, "docs"), *first.value());
    assert_eq!(
        edit(&added, Format::Jsonc, "docs", Edit::Create(&first)),
        Err(Error::Conflict)
    );
    let second = remote();
    let replacement = Edit::Replace {
        published: first.value(),
        next: &second,
    };
    let changed = edit(&added, Format::Jsonc, "docs", replacement).unwrap();
    assert_eq!(read(&changed, "docs"), *second.value());
    assert_eq!(
        edit(&changed, Format::Jsonc, "docs", replacement),
        Err(Error::Conflict)
    );
    assert_eq!(
        edit(
            &changed,
            Format::Jsonc,
            "docs",
            Edit::Remove {
                published: first.value()
            }
        ),
        Err(Error::Conflict)
    );
    let removed = edit(
        &changed,
        Format::Jsonc,
        "docs",
        Edit::Remove {
            published: second.value(),
        },
    )
    .unwrap();
    assert!(removed.contains("// local"));
    assert!(removed.contains("\"catalog\":3000"));
    assert_eq!(read(&removed, "other"), read(text, "other"));
    assert!(!removed.contains("EXAMPLE_SECRET"));
}

#[test]
fn legacy_conversion_preserves_pins_references_and_explicit_enablement() {
    let old = json!({"type":"remote","url":"{env:URL}","headers":{"X-User":"{env:NAME}"},
        "protocol":"legacy","enabled":false,"codemode":false,"timeout":1200,
        "oauth":{"clientId":"client","client_secret":"{env:SECRET}","scope":"tools.read",
            "callbackPort":4444,"redirect_uri":"http://127.0.0.1:4444/callback"}});
    let next = Entry::from_legacy(&old).unwrap();
    let source = json!({"mcp":{"docs":old,"kept":{"enabled":false}}}).to_string();
    let migrated = edit(
        &source,
        Format::Json,
        "docs",
        Edit::Migrate {
            legacy: &old,
            next: &next,
        },
    )
    .unwrap();
    assert_eq!(
        read(&migrated, "docs"),
        json!({"type":"remote","url":"{env:URL}","headers":{"X-User":"{env:NAME}"},
        "protocol":"legacy","disabled":true,"codemode":false,
        "timeout":{"startup":1200,"catalog":1200,"execution":1200},
        "oauth":{"client_id":"client","client_secret":"{env:SECRET}","scope":"tools.read",
            "callback_port":4444,"redirect_uri":"http://127.0.0.1:4444/callback"}})
    );
    let local = json!({"type":"local","command":["acme"],"protocol":"2026-07-28","cwd":"tools",
        "environment":{"USER":"{env:NAME}"}});
    assert_eq!(Entry::from_legacy(&local).unwrap().value(), &local);
    let disabled =
        json!({"type":"remote","url":"https://example.com","oauth":false,"enabled":true});
    assert_eq!(
        *Entry::from_legacy(&disabled).unwrap().value(),
        json!({"type":"remote","url":"https://example.com","oauth":false,"disabled":false})
    );
}

#[test]
fn lossless_legacy_conversion_refuses_shadowed_or_unrecognized_fields() {
    for (key, field) in [
        ("timeout", json!(0)),
        ("timeout", json!({"startup":2})),
        ("protocol", json!("unknown")),
        ("enabled", json!(null)),
        ("disabled", json!(false)),
        ("pool", json!(true)),
        ("identity", json!("user")),
        ("custom", json!("option")),
        ("oauth", json!({"clientId":"first","client_id":"shadow"})),
        (
            "oauth",
            json!({"auth_server_metadata_url":"https://example.com/metadata"}),
        ),
    ] {
        let mut entry = json!({"type":"remote","url":"https://example.com"});
        entry[key] = field;
        assert!(Entry::from_legacy(&entry).is_err());
    }
    assert!(Entry::from_legacy(&json!({"enabled":false})).is_err());
}

#[test]
fn an_explicit_move_is_the_only_operation_that_can_remove_an_owned_v1_entry() {
    let legacy = json!({"type":"local","command":["previous"],"enabled":true});
    let source = json!({"mcp":{"docs":legacy,"kept":{"enabled":false}}}).to_string();
    let next = local();
    assert_eq!(
        edit(&source, Format::Json, "docs", Edit::Create(&next)),
        Err(Error::Conflict)
    );
    assert_eq!(
        edit(
            &source,
            Format::Json,
            "docs",
            Edit::Migrate {
                legacy: &json!({}),
                next: &next
            }
        ),
        Err(Error::Conflict)
    );
    let moved = edit(
        &source,
        Format::Json,
        "docs",
        Edit::Migrate {
            legacy: &legacy,
            next: &next,
        },
    )
    .unwrap();
    let parsed: Value = serde_json::from_str(&moved).unwrap();
    assert!(parsed["mcp"].get("docs").is_none());
    assert_eq!(parsed["mcp"]["kept"]["enabled"], false);
    assert_eq!(read(&moved, "docs"), *next.value());
    let collision = json!({"mcp":{"docs":legacy,"servers":{"docs":next.value()}}}).to_string();
    assert_eq!(
        edit(
            &collision,
            Format::Json,
            "docs",
            Edit::Remove {
                published: next.value()
            }
        ),
        Err(Error::Conflict)
    );
    assert_eq!(
        edit(
            &collision,
            Format::Json,
            "docs",
            Edit::Migrate {
                legacy: &legacy,
                next: &next
            }
        ),
        Err(Error::Conflict)
    );
    let reserved = json!({"mcp":{"servers":legacy}}).to_string();
    assert_eq!(
        edit(&reserved, Format::Json, "other", Edit::Create(&next)),
        Err(Error::Conflict)
    );
}

#[test]
fn v2_rejects_invalid_fields_and_ambiguous_documents() {
    for bad in [
        json!({"type":"local","command":["a"],"enabled":true}),
        json!({"type":"local","command":["a"],"oauth":false}),
        json!({"type":"remote","url":"https://example.com","oauth":{"callback_port":0}}),
        json!({"type":"remote","url":"https://example.com","oauth":{"callback_url":"private"}}),
        json!({"type":"remote","url":"https://example.com","oauth":true}),
        json!({"type":"remote","url":"https://example.com","timeout":{"execution":0}}),
    ] {
        assert!(matches!(Entry::parse(bad), Err(Error::Settings)));
    }
    let next = local();
    for source in [
        r#"{"mcp":{"servers":null}}"#,
        r#"{"mcp":1}"#,
        r#"{"mcp":{},"mcp":{}}"#,
    ] {
        assert!(edit(source, Format::Json, "docs", Edit::Create(&next)).is_err());
    }
}
