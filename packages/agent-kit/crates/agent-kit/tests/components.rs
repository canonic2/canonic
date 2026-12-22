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
