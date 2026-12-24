//! Client-side policy checks never replace authorization by the host.
#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::t3::policy::{Capability, Client, Mode, Summary};
use serde_json::json;

#[test]
fn limits_restrict_the_driver_mode_and_transport_independently() {
    let policy = Summary::read(&json!({
        "organization":"Acme", "supportUrl":"https://example.com/help",
        "lockedSettings":[],
        "limits":{
            "maxRuntimeMode":"auto-accept-edits", "clients":["desktop","local-browser"],
            "connect":true, "webhookTasks":false, "telemetry":false,
            "mcpGateway":false, "linkedEnvironments":true,
            "providers":{"allowedDrivers":["codex","acme-driver"]},
            "updates":{"mode":"auto", "allowNightly":false}
        }
    }))
    .expect("managed response");
    assert_eq!(policy.organization(), "Acme");
    assert_eq!(policy.support_url(), Some("https://example.com/help"));
    assert!(policy.permits_client(Client::LocalBrowser));
    assert!(!policy.permits_client(Client::Remote));
    assert!(!policy.permits(Capability::Connect));
    assert!(policy.permits(Capability::LinkedEnvironments));
    assert!(policy.permits(Capability::PreviewTunnel));
    assert!(!policy.permits(Capability::McpGateway));
    assert!(!policy.permits(Capability::Telemetry));
    assert!(!policy.permits(Capability::WebhookTasks));
    assert!(policy.permits_update(false));
    assert!(!policy.permits_update(true));
    assert!(policy.permits_driver("acme-driver"));
    assert!(!policy.permits_text_generators());
    assert!(!policy.permits_driver("pi"));
    assert!(!policy.permits_mode(Mode::Auto));
    assert_eq!(
        policy.suggest(
            Mode::FullAccess,
            &[Mode::Auto, Mode::ApprovalRequired, Mode::AutoAcceptEdits]
        ),
        Some(Mode::AutoAcceptEdits)
    );
    assert_eq!(
        policy.suggest(Mode::Auto, &[Mode::FullAccess, Mode::Auto]),
        None
    );
    assert_eq!(
        policy.suggest(Mode::ApprovalRequired, &[Mode::AutoAcceptEdits]),
        None
    );
}

#[test]
fn locks_cover_replacement_and_descendants_without_matching_sibling_names() {
    let policy = Summary::read(&json!({
        "organization":"Acme",
        "lockedSettings":["providerInstances.team","storageCleanup.worktree"],
        "limits":{"providers":{"lockedInstanceFields":{
            "codex":["environment","config.binaryPath"],
            "acme":["environment.ROUTE"]
        }}, "updates":{"mode":"off"}}
    }))
    .expect("managed paths");
    assert!(policy.locked("storageCleanup"));
    assert!(policy.locked("storageCleanup.worktree.days"));
    assert!(!policy.locked("storageCleanup.worktrees"));
    assert!(policy.instance_locked("acme", "team", "config"));
    assert!(!policy.instance_locked("acme", "teams", "config"));
    assert!(policy.instance_locked("acme", "other", "environment"));
    assert!(policy.instance_locked("acme", "other", "environment.ROUTE"));
    assert!(!policy.instance_locked("acme", "other", "environment.ROUTE_ID"));
    assert!(policy.instance_locked("codex", "dev", "environment.ROUTE_ID"));
    assert!(policy.instance_locked("codex", "dev", "config"));
    assert!(!policy.instance_locked("codex", "dev", "config.launchArgs"));
    assert!(policy.permits_driver("acme"));
    assert!(policy.permits_text_generators());
    assert!(policy.permits_mode(Mode::FullAccess));
    assert!(!policy.permits_update(false));
}

#[test]
fn unknown_or_malformed_restrictions_are_not_an_unmanaged_host() {
    for limits in [
        json!({"linkedEnvironments":null}),
        json!({"clients":[]}),
        json!({"clients":["remote","other"]}),
        json!({"maxRuntimeMode":null}),
        json!({"maxRuntimeMode":"unreviewed"}),
        json!({"providers":{"allowedDrivers":null}}),
        json!({"providers":{"allowedDrivers":[]}}),
        json!({"providers":{"lockedInstanceFields":{"acme":["config..launchArgs"]}}}),
        json!({"providers":{"instances":{}}}),
        json!({"providers":[]}),
        json!({"updates":{"mode":"auto","feedUrl":"private"}}),
        json!({"future":false}),
        json!(null),
    ] {
        let Err(error) = Summary::read(&json!({
            "organization":"private", "lockedSettings":[], "limits":limits
        })) else {
            panic!("unexpected permission for {limits}")
        };
        assert!(!error.to_string().contains("private"));
    }
    assert!(Summary::read(&json!({"organization":"Acme"})).is_err());
    assert!(Summary::read(&json!({"organization":"Acme","lockedSettings":[""]})).is_err());
}
