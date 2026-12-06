//! Desktop test coordinated with the existing SSH logon; no passwords or tokens cross the control files.
use super::*;

fn phase(exchange: &std::path::Path, nonce: &str, expected: &str) {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(bytes) = fs::read(exchange.join("result.json"))
            && let Ok(result) = serde_json::from_slice::<Value>(&bytes)
            && result["nonce"] == nonce
        {
            assert_ne!(result["phase"], "failed", "network-store controller failed");
            if result["phase"] == expected {
                return;
            }
        }
        assert!(
            Instant::now() < until,
            "network-store controller did not reach {expected}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "requires coordinated interactive/SSH native-store acceptance"]
fn auth_handover_native_store_windows_network_session_recovers_without_reauthorizing() {
    let exchange = PathBuf::from(
        std::env::var_os("HUB_TEST_STORE_EXCHANGE").expect("owned controller exchange"),
    );
    assert!(exchange.join(".hub-auth-store-exchange").is_file());
    let mut h = Harness::new();
    h.executable = binaries()[0].clone();
    h.system_store = true;
    h.headers();
    let (_, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    h.stop_manager().unwrap();
    struct Stop<'a>(&'a Harness);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = self.0.stop_manager();
        }
    }
    let _stop = Stop(&h);
    let nonce = format!("network-{}-{}", std::process::id(), free_port());
    fs::write(h.dir.join(".hub-auth-network-fixture"), &nonce).unwrap();
    let request = json!({"phase":"start","nonce":nonce,"home":h.user_dir(),"executable":h.executable.canonicalize().unwrap(),"pid":std::process::id()});
    private(&exchange.join("request.json"), &request);
    phase(&exchange, &nonce, "ready");
    assert_eq!(
        h.echo(&tokens.access, &session, "network logon cannot read vault")
            .status,
        503
    );
    assert_eq!(h.auth.refresh_count(), 0);
    private(
        &exchange.join("request.json"),
        &json!({"phase":"observed","nonce":nonce}),
    );
    phase(&exchange, &nonce, "stopped");
    h.headers();
    assert_eq!(
        h.echo(
            &tokens.access,
            &session,
            "interactive logon recovered vault"
        )
        .status,
        200
    );
    assert_eq!(h.auth.authorize_count(), 1);
    assert_eq!(h.auth.reused_refresh_tokens(), 0);
    assert_eq!(h.mcp.initializations(), 1);
    private(
        &exchange.join("request.json"),
        &json!({"phase":"complete","nonce":nonce}),
    );
}
