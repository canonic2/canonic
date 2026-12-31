//! Exercise the public facade as a consumer, including feature-isolated builds.
use canonic_agent_kit::{Scope, hosts};

#[test]
fn project_is_the_default_registration_scope() {
    let scope: canonic_agent_kit::core::Scope = Scope::default();
    assert_eq!(serde_json::to_string(&scope).unwrap(), r#""project""#);
    let codex = hosts::get("codex").unwrap();
    assert_eq!(
        codex.file(scope).unwrap(),
        codex.file(Scope::Project).unwrap()
    );
}

#[test]
fn registered_codex_file_preserves_unrelated_settings_during_server_edits() {
    use canonic_agent_kit::document;

    let file = hosts::get("codex").unwrap().file(Scope::Project).unwrap();
    let source = "# user preference\nmodel = \"custom\"\n";
    let entry = serde_json::json!({"command": "example"});
    let (before, added) =
        document::edit(source, file.format, file.key, "demo", Some(&entry)).unwrap();
    assert!(before.is_none());
    let (removed, after) = document::edit(&added, file.format, file.key, "demo", None).unwrap();
    assert_eq!(removed.as_ref(), Some(&entry));
    assert!(after.contains(source));
    assert!(!after.contains("demo"));
}

#[cfg(feature = "relay")]
#[test]
fn codex_account_limits_feed_the_quota_report() {
    use canonic_agent_kit::{codex::accounts, usage::quota};

    let observed = accounts::Window {
        used_percent: 25.0,
        window_duration_mins: Some(300),
        resets_at: Some(123),
    };
    let report = quota::Window::from_codex("primary", quota::Kind::Session, observed).unwrap();
    assert_eq!(report.resets_at, Some(123_000));
    assert_eq!(report.duration_minutes, Some(300));
}

#[cfg(feature = "skills")]
#[test]
fn skill_renderers_share_host_identity_and_scope_with_registration() {
    use canonic_agent_kit::skills::{Adapter, destination};
    use std::{collections::BTreeMap, path::Path};

    for adapter in Adapter::ALL {
        let host = hosts::get(adapter.id()).unwrap();
        assert_eq!(adapter.label(), host.name);
        let path = destination(
            adapter,
            Path::new("root"),
            Scope::Project,
            host.id,
            &BTreeMap::new(),
            None,
        )
        .unwrap();
        assert!(path.starts_with("root"));
    }
    assert!(Adapter::get("copilot-vscode").is_err());
}

#[cfg(feature = "lint")]
#[test]
fn lint_host_ids_resolve_to_registered_hosts() {
    use canonic_agent_kit::lint::Host;
    for host in [Host::Agy, Host::Claude, Host::Codex, Host::Gemini] {
        let registered = hosts::get(host.id()).unwrap();
        assert_eq!(Host::parse(registered.id), Some(host));
    }
}

#[cfg(feature = "sessions")]
#[test]
fn session_connections_preserve_native_and_direct_routes() {
    use canonic_agent_kit::sessions::Connection;
    assert_eq!(
        Connection::Anthropic.endpoint().unwrap().host,
        "api.anthropic.com"
    );
    assert!(Connection::Claude.endpoint().is_none());
}
