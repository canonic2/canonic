//! Exercises provisioning identity, recovery, manifest verification and Slack HTTP.

use super::*;
use super::{
    slack::Slack,
    state::{Checkpoint, Phase},
    workflow::provision,
};
use assert_fs::TempDir;
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::TcpListener,
    thread,
};

fn plan() -> Plan {
    Plan {
        name: "Acme Slack MCP".to_owned(),
        key: "slack-acme".to_owned(),
        preset: Preset::ReadSearch,
        clients: vec![Client::Claude],
        callback_url: "http://localhost:3119/callback".to_owned(),
        callback_port: 3119,
    }
}

fn token() -> Token {
    Token::parse(Zeroizing::new("SECRET_TEST_TOKEN".to_owned())).unwrap()
}

#[derive(Default)]
struct FakeProvider {
    creates: usize,
    updates: usize,
    manifest: Value,
    uncertain: bool,
}

impl Provider for FakeProvider {
    fn validate(&mut self, _: &Token, _: &Value) -> Result<(), ProviderError> {
        Ok(())
    }
    fn create(&mut self, _: &Token, manifest: &Value) -> Result<Created, ProviderError> {
        self.creates += 1;
        if self.uncertain {
            return Err(ProviderError::Uncertain);
        }
        self.manifest = manifest.clone();
        Ok(Created {
            app_id: "A123ACME".to_owned(),
            client_id: Some("123.456".to_owned()),
        })
    }
    fn export(&mut self, _: &Token, _: &str) -> Result<Value, ProviderError> {
        Ok(self.manifest.clone())
    }
    fn update(&mut self, _: &Token, id: &str, manifest: &Value) -> Result<(), ProviderError> {
        assert_eq!(id, "A123ACME");
        self.updates += 1;
        self.manifest = manifest.clone();
        Ok(())
    }
}

#[test]
fn creation_is_checkpointed_and_resume_does_not_create_a_second_app() {
    let root = TempDir::new().unwrap();
    let mut provider = FakeProvider::default();
    let mut state = Checkpoint::new(plan());
    provision(&mut provider, &token(), &mut state, Some(root.path())).unwrap();
    let mut resumed = Checkpoint::load(root.path(), "slack-acme")
        .unwrap()
        .unwrap();
    provision(&mut provider, &token(), &mut resumed, Some(root.path())).unwrap();
    assert_eq!(provider.creates, 1);
    assert_eq!(resumed.app_id.as_deref(), Some("A123ACME"));
    let bytes = std::fs::read(root.path().join(".hub/local/apps/slack-acme.json")).unwrap();
    assert!(!String::from_utf8(bytes).unwrap().contains("SECRET"));
}

#[test]
fn resume_publishes_a_created_app_after_local_drift_without_recreating_it() {
    use super::{preparation::prepare_with, workflow::finish_publication};
    use crate::integrations::agent_config::{
        layout::{Root, Scope},
        publication::{
            Environment,
            state::{Receipts, save_receipts},
        },
    };
    use std::fs;
    let root = TempDir::new().unwrap();
    fs::create_dir(root.path().join(".hub")).unwrap();
    fs::write(root.path().join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let sources = Root::new(root.path().canonicalize().unwrap(), Scope::Project);
    save_receipts(
        &sources,
        &Receipts {
            schema_version: 1,
            next_sequence: 1,
            agents: vec!["claude".into()],
            ..Receipts::default()
        },
    )
    .unwrap();
    let request = Request {
        project: Some(root.path().to_owned()),
        server_key: Some("slack-acme".into()),
        name: Some("Acme Slack".into()),
        ..Request::default()
    };
    let environment = || {
        Ok(Environment {
            lock_dir: root.path().canonicalize().unwrap().join("locks"),
            agent_homes: BTreeMap::new(),
            auth_settings: None,
            installed_hub: None,
        })
    };
    let prepared = prepare_with(&request, false, false, environment).unwrap();
    let mut state = prepared.state;
    let target = prepared.target.unwrap();
    let mut provider = FakeProvider::default();
    let lease = target.project.lease().unwrap();
    provision(&mut provider, &token(), &mut state, Some(root.path())).unwrap();
    let native = root.path().join(".mcp.json");
    let independent_edit = r#"{"mcpServers":{"slack-acme":{"command":"other"}}}"#;
    fs::write(&native, independent_edit).unwrap();
    assert!(finish_publication(&target, &mut state, &lease).is_err());
    assert_eq!(fs::read_to_string(&native).unwrap(), independent_edit);
    assert!(!root.path().join(".hub/mcp/slack-acme.yml").exists());
    drop(lease);
    fs::remove_file(&native).unwrap();

    let resumed = prepare_with(&request, true, false, environment).unwrap();
    assert_eq!(resumed.report["app_id"], "A123ACME");
    assert_eq!(resumed.report["operation"], "verify_or_repair");
    assert_eq!(
        resumed.report["redirects"]["callback"],
        state.plan.callback_url
    );
    let mut state = resumed.state;
    let target = resumed.target.unwrap();
    let lease = target.project.lease().unwrap();
    provision(&mut provider, &token(), &mut state, Some(root.path())).unwrap();
    finish_publication(&target, &mut state, &lease).unwrap();
    let checkpoint = Checkpoint::load(root.path(), "slack-acme")
        .unwrap()
        .unwrap();
    assert_eq!(provider.creates, 1);
    assert_eq!(checkpoint.phase, Phase::Configured);
    assert_eq!(checkpoint.app_id.as_deref(), Some("A123ACME"));
    let native: Value = serde_json::from_slice(&fs::read(&native).unwrap()).unwrap();
    assert_eq!(
        native["mcpServers"]["slack-acme"]["oauth"]["clientId"],
        "123.456"
    );
}

#[test]
fn app_only_provisioning_creates_and_verifies_without_a_checkpoint() {
    let mut provider = FakeProvider::default();
    let mut state = Checkpoint::new(plan());
    provision(&mut provider, &token(), &mut state, None).unwrap();
    assert_eq!(provider.creates, 1);
    assert_eq!(state.phase, Phase::Created);
    assert_eq!(state.client_id.as_deref(), Some("123.456"));
    assert!(slack::verify(&state.plan, &provider.manifest));
}

#[test]
fn app_only_prints_claude_code_configuration_for_the_server_key() {
    assert_eq!(
        super::workflow::configuration(&plan(), "123.456").unwrap(),
        json!({"mcpServers":{"slack-acme":{"type":"http","url":"https://mcp.slack.com/mcp","oauth":{"clientId":"123.456","callbackUrl":"http://localhost:3119/callback","callbackPort":3119}}}})
    );
}

#[test]
fn disabled_app_repair_and_rename_preserve_app_identity_and_unknown_fields() {
    let root = TempDir::new().unwrap();
    let mut state = Checkpoint::new(plan());
    state.app_id = Some("A123ACME".to_owned());
    state.client_id = Some("123.456".to_owned());
    let mut actual = slack::manifest(&state.plan);
    actual["settings"]["is_mcp_enabled"] = json!(false);
    actual["settings"]["org_deploy_enabled"] = json!(true);
    actual["display_information"]["name"] = json!("Old name");
    let mut provider = FakeProvider {
        manifest: actual,
        ..FakeProvider::default()
    };
    provision(&mut provider, &token(), &mut state, Some(root.path())).unwrap();
    assert_eq!(provider.creates, 0);
    assert_eq!(provider.updates, 1);
    assert_eq!(provider.manifest["settings"]["org_deploy_enabled"], true);
    assert!(slack::verify(&state.plan, &provider.manifest));
}

#[test]
fn manifest_registers_callbacks_for_common_agents_at_the_project_port() {
    let manifest = slack::manifest(&plan());
    let urls: Vec<_> = manifest["oauth_config"]["redirect_urls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|url| url.as_str().unwrap())
        .collect();
    for expected in [
        "http://localhost:3119/callback",
        "http://127.0.0.1:3119/callback",
        "https://claude.ai/api/mcp/auth_callback",
        "http://localhost:8787/callback",
        "http://127.0.0.1:33418/",
        "https://vscode.dev/redirect",
        "http://localhost:7777/oauth/callback",
    ] {
        assert!(urls.contains(&expected), "missing {expected}");
    }
    assert!(urls.iter().all(|url| url.starts_with("https://")
        || url.starts_with("http://localhost:")
        || url.starts_with("http://127.0.0.1:")));
}

#[test]
fn repair_adds_agent_callbacks_and_keeps_registered_redirects() {
    let root = TempDir::new().unwrap();
    let mut state = Checkpoint::new(plan());
    state.app_id = Some("A123ACME".to_owned());
    state.client_id = Some("123.456".to_owned());
    let mut actual = slack::manifest(&state.plan);
    actual["oauth_config"]["redirect_urls"] = json!([
        "http://127.0.0.1:3119/callback/abc",
        "https://example.com/oauth"
    ]);
    let mut provider = FakeProvider {
        manifest: actual,
        ..FakeProvider::default()
    };
    provision(&mut provider, &token(), &mut state, Some(root.path())).unwrap();
    assert_eq!(provider.updates, 1);
    let urls = &provider.manifest["oauth_config"]["redirect_urls"];
    assert!(
        urls.as_array()
            .unwrap()
            .contains(&json!("https://example.com/oauth"))
    );
    assert!(slack::verify(&state.plan, &provider.manifest));

    provision(&mut provider, &token(), &mut state, Some(root.path())).unwrap();
    assert_eq!(
        provider.updates, 1,
        "a manifest with extra redirects needs no update"
    );
}

#[test]
fn uncertain_create_retains_intent_and_reconciliation_blocks_recreation() {
    let root = TempDir::new().unwrap();
    let mut state = Checkpoint::new(plan());
    let mut provider = FakeProvider {
        uncertain: true,
        ..FakeProvider::default()
    };
    assert!(provision(&mut provider, &token(), &mut state, Some(root.path())).is_err());
    let mut state = Checkpoint::load(root.path(), "slack-acme")
        .unwrap()
        .unwrap();
    assert_eq!(state.phase, Phase::Creating);
    assert!(state.app_id.is_none());
    assert!(provision(&mut provider, &token(), &mut state, Some(root.path())).is_err());
    assert_eq!(provider.creates, 1);
}

#[test]
fn plans_reject_unsafe_keys_unsupported_clients_and_invalid_callbacks() {
    let mut value = plan();
    value.key = "../outside".to_owned();
    assert!(value.validate().is_err());
    value = plan();
    value.clients = vec![Client::Codex];
    assert!(value.validate().is_err());
    value = plan();
    value.callback_url = "https://example.com/callback".to_owned();
    assert!(value.validate().is_err());
    assert!(Token::parse(Zeroizing::new("one\ntwo".to_owned())).is_err());
    assert!(Token::parse(Zeroizing::new("  ".to_owned())).is_err());
    assert!(suggested_name(&"a".repeat(100)).chars().count() <= 35);
}

#[test]
fn verification_rejects_extra_scopes_and_missing_mcp_enablement() {
    let plan = plan();
    let mut manifest = slack::manifest(&plan);
    manifest["settings"]
        .as_object_mut()
        .unwrap()
        .remove("is_mcp_enabled");
    assert!(!slack::verify(&plan, &manifest));
    manifest = slack::manifest(&plan);
    manifest["oauth_config"]["scopes"]["user"]
        .as_array_mut()
        .unwrap()
        .push(json!("chat:write"));
    assert!(!slack::verify(&plan, &manifest));
}

fn http(response: Value) -> (Slack, thread::JoinHandle<(String, Value)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut buffer = Vec::new();
        let mut byte = [0];
        while !buffer.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            buffer.push(byte[0]);
        }
        let header = String::from_utf8(buffer).unwrap();
        let length: usize = header
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length: ")
                    .map(str::to_owned)
            })
            .unwrap()
            .parse()
            .unwrap();
        let mut body = vec![0; length];
        stream.read_exact(&mut body).unwrap();
        let payload = response.to_string();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len()).unwrap();
        (header, serde_json::from_slice(&body).unwrap())
    });
    (Slack::fixture(endpoint), worker)
}

#[test]
fn slack_http_encodes_manifest_as_a_string_and_retains_only_public_identity() {
    let (mut provider, worker) = http(
        json!({"ok":true,"app_id":"A123ACME","credentials":{"client_id":"123.456","client_secret":"RESPONSE_SECRET"}}),
    );
    let created = provider
        .create(&token(), &slack::manifest(&plan()))
        .unwrap();
    assert_eq!(created.app_id, "A123ACME");
    assert_eq!(created.client_id.as_deref(), Some("123.456"));
    let (headers, body) = worker.join().unwrap();
    assert!(headers.starts_with("POST /apps.manifest.create "));
    assert!(
        headers
            .to_lowercase()
            .contains("authorization: bearer secret_test_token")
    );
    let manifest: Value = serde_json::from_str(body["manifest"].as_str().unwrap()).unwrap();
    assert_eq!(manifest["settings"]["is_mcp_enabled"], true);
    assert_eq!(
        manifest["oauth_config"]["redirect_urls"][0],
        "http://localhost:3119/callback"
    );
}

#[test]
fn slack_rejection_redacts_response_secrets_and_reports_safe_field_paths() {
    let (mut provider, worker) = http(
        json!({"ok":false,"error":"invalid_manifest","credentials":{"client_secret":"RESPONSE_SECRET"},"errors":[{"pointer":"/oauth_config/scopes/user","message":"SECRET_TEST_TOKEN"}]}),
    );
    let error = provider
        .validate(&token(), &slack::manifest(&plan()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("/oauth_config/scopes/user"));
    assert!(!error.contains("SECRET"));
    worker.join().unwrap();
}
