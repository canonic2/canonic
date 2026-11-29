//! Actual first-rollout protocol and durable-record compatibility, using a historical debug build.
use super::*;

#[test]
#[ignore = "requires an unmodified historical debug binary through scripts/check-auth-historical.mjs"]
fn auth_handover_historical_reader_refuses_protocol_changes_and_downgrades_without_effects() {
    let old = PathBuf::from(std::env::var_os("HUB_TEST_AUTH_HISTORICAL").unwrap());
    assert_eq!(version(&old), "0.37.0");
    let mut h = Harness::new();
    h.executable = old.clone();
    h.headers();
    let (_, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    let mut stream = Stream::open(&h, &tokens.access, &session);
    let source = identity(&h);
    assert_eq!(source.protocol, 1);
    h.executable = hub_command();
    let began = Instant::now();
    let refused = h.hub_command(&["mcp", "auth", "headers"]);
    assert!(!refused.status.success());
    assert_eq!(refused.stdout, [] as [u8; 0]);
    assert!(began.elapsed() < Duration::from_secs(10));
    assert_eq!(identity(&h).manager_id, source.manager_id);
    assert!(!h.user_dir().join("run/auth-history.json").exists());
    h.mcp.notify("historical source remains useful");
    assert!(stream.next().contains("historical source remains useful"));
    assert_eq!(
        h.echo(&tokens.access, &session, "first rollout refusal")
            .status,
        200
    );
    h.executable = old.clone();
    h.headers();
    h.stop_manager().unwrap();
    drop(stream);
    let record = fs::read_dir(h.user_dir().join("state/mcp-auth"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .unwrap();
    let prior: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert_eq!(prior["schema_version"], 1);
    // The historical memory store intentionally dies with its owner. The new
    // reader must recognize the record and require login, never fabricate tokens.
    h.executable = hub_command();
    h.headers();
    let current = identity(&h);
    let list = h.hub_command(&["mcp", "auth", "list", "--json"]);
    assert!(list.status.success());
    assert_eq!(
        command_result(&list.stdout)["items"][0]["state"],
        "needs_login"
    );
    let migrated: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert_eq!(migrated["schema_version"], 2);
    h.executable = old.clone();
    let refused = h.hub_command(&["mcp", "auth", "headers"]);
    assert!(!refused.status.success());
    assert_eq!(identity(&h).manager_id, current.manager_id);
    h.executable = hub_command();
    h.stop_manager().unwrap();
    let bytes = fs::read(&record).unwrap();
    h.executable = old;
    let inspected = h.hub_command(&["mcp", "auth", "list", "--json"]);
    assert!(inspected.status.success());
    let stderr = String::from_utf8_lossy(&inspected.stderr);
    let inspected = command_result(&inspected.stdout);
    assert_eq!(inspected["sessions"], json!([]));
    assert!(stderr.contains("Unsupported session record schema"));
    assert_eq!(fs::read(&record).unwrap(), bytes);
    assert_eq!(h.auth.authorize_count(), 1);
    assert_eq!(h.auth.refresh_count(), 0);
    assert_eq!(h.mcp.initializations(), 1);
    assert_eq!(h.auth.reused_refresh_tokens(), 0);
}
