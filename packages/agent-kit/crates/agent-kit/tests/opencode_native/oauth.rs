//! Provider adapters under offline confinement.
use super::*;

#[test]
#[ignore = "requires isolated Copilot modules and pinned runtime"]
fn isolated_copilot_catalog_refreshes_auto_and_persistent_variants() {
    exercise("AGENT_KIT_LIVE_COPILOT");
}

#[test]
#[ignore = "requires a disposable host with AGENT_KIT_LIVE_MCP_OAUTH and pinned runtime"]
fn selected_account_refresh_with_official_provider() {
    exercise("AGENT_KIT_LIVE_MCP_OAUTH");
}

#[test]
#[ignore = "requires a disposable host with AGENT_KIT_LIVE_MCP_HTTP and pinned runtime"]
fn isolated_http_negotiation_and_session_expiry() {
    use canonic_agent_kit::opencode::tools::mcp::project_tool;
    use serde_json::json;
    let tool = json!({
        "name":"preview","title":"Preview","description":"Show document",
        "inputSchema":{
            "required":["z","a"], "properties":{
                "10":{"type":"string"},"2":{"type":"string"},
                "𐀀":{"type":"string"},"\u{e000}":{"type":"string"},
                "z":{"enum":["z","a"],"type":"string"},
                "a":{"required":["z","a"],"default":{"required":["z","a"]},"type":"object",
                    "properties":{"z":{"type":"number"},"a":{"type":"integer"}}}
            }, "type":"object", "additionalProperties":false
        },
        "_meta":{"ui":{"visibility":["app"],"resourceUri":"ui://sample/view"},
            "ui/resourceUri":"ui://sample/view","label":"stable"}
    });
    let projected =
        [false, true].map(|resources| project_tool(&tool, resources).unwrap().to_string());
    let input = serde_json::to_vec(&json!({"tool":tool,"projected":projected})).unwrap();
    exercise_input("AGENT_KIT_LIVE_MCP_HTTP", input);
}

#[test]
#[ignore = "requires the pinned OpenCode client and runtime in an isolated project"]
fn isolated_stdio_startup_recovers_late_discovery() {
    exercise_fixture("AGENT_KIT_LIVE_MCP_STARTUP", |project| {
        fs::write(
            project.join("peer.mjs"),
            include_bytes!("../fixtures/opencode-startup.mjs"),
        )
        .unwrap();
        Vec::new()
    });
}

pub(super) fn command(module: &str) -> (tempfile::TempDir, std::process::Command) {
    provider_command(module, Network::Offline)
}

fn provider_command(module: &str, network: Network) -> (tempfile::TempDir, std::process::Command) {
    let home = dirs::home_dir()
        .expect("home")
        .canonicalize()
        .expect("absolute home");
    let selected = |key| {
        let path = PathBuf::from(std::env::var_os(key).expect("explicit test fixture"));
        assert!(path.is_absolute());
        let path = path.canonicalize().expect("fixture path");
        assert!(path.is_file() && !path.starts_with(&home));
        path
    };
    let temp = tempfile::tempdir().expect("private directory");
    let root = temp.path().canonicalize().expect("absolute root");
    assert!(!root.starts_with(&home));
    let project = root.join("project");
    fs::create_dir(&project).expect("private project");
    let mut command = confined(
        &root,
        &project,
        &selected("AGENT_KIT_LIVE_RUNTIME"),
        &home,
        network,
    );
    command.arg(selected(module));
    (temp, command)
}

pub(super) fn launch(module: &str) -> (tempfile::TempDir, NativeProcess) {
    launch_with(module, Network::Offline)
}

pub(super) fn launch_with(module: &str, network: Network) -> (tempfile::TempDir, NativeProcess) {
    let (temp, command) = provider_command(module, network);
    (
        temp,
        NativeProcess::spawn(command.into()).expect("start provider"),
    )
}

fn exercise(module: &str) {
    exercise_input(module, Vec::new());
}

pub(super) fn exercise_input(module: &str, input: Vec<u8>) {
    exercise_fixture(module, |_| input);
}

pub(super) fn exercise_fixture(module: &str, prepare: impl FnOnce(&Path) -> Vec<u8>) {
    exercise_output(module, prepare);
}

pub(super) fn exercise_output(module: &str, prepare: impl FnOnce(&Path) -> Vec<u8>) -> Vec<u8> {
    let (temp, command) = command(module);
    let input = prepare(&temp.path().canonicalize().expect("root").join("project"));
    let (status, output) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            NativeProcess::spawn(command.into())
                .expect("start provider")
                .capture(input, super::prompt::limits())
                .await
                .expect("finish provider")
        });
    let last = std::str::from_utf8(&output)
        .unwrap_or_default()
        .lines()
        .last();
    if !status.success() || last != Some("complete") {
        let stage = failure_stage(last);
        panic!("provider failed at {stage}");
    }
    output
}

fn failure_stage(last: Option<&str>) -> &str {
    match last {
        Some(
            s @ ("refusal"
            | "scope"
            | "early"
            | "concurrent"
            | "issuer"
            | "static"
            | "dynamic"
            | "invalid_client"
            | "unauthorized_client"
            | "invalid_grant"
            | "reuse"
            | "document"
            | "fallback"
            | "unknown"
            | "expired"
            | "missing"
            | "repeat"
            | "rotation"
            | "probe-pinned"
            | "probe-auto"
            | "retry-discovery"
            | "retry-list"
            | "retry-prompt"
            | "retry-call"
            | "retry-steps"
            | "event-connect"
            | "event-headers"
            | "event-response"
            | "event-list"
            | "event-type"
            | "event-check"
            | "event-stream"
            | "event-requests"
            | "startup-slow"
            | "startup-dual"
            | "startup-pinned"
            | "startup-exit"
            | "tool-schema"
            | "tool-view"
            | "legacy-network"
            | "text-args"
            | "text-markdown"
            | "text-config"
            | "claude-version"
            | "claude-events"
            | "claude-inventory"
            | "claude-names"
            | "claude-stream"
            | "claude-replies"
            | "claude-hooks"
            | "claude-prompt"
            | "claude-connection"
            | "claude-history"
            | "claude-resume"
            | "claude-registry"
            | "claude-missing"
            | "claude-keys"
            | "event-unbound"
            | "event-delivery"
            | "event-adapter"
            | "poll-list"
            | "poll-stream"
            | "poll-headers"
            | "poll-again"
            | "poll-verify"
            | "catalog-pending"
            | "catalog-models"
            | "catalog-variants"
            | "catalog-revoked"
            | "late-input"
            | "late-connect"
            | "late-list"
            | "late-register"
            | "late-restore"
            | "late-result"),
        ) => s,
        _ => "child",
    }
}
