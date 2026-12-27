//! Exercise the issuer across connection lifetimes and real SQLite transactions.

use super::*;
use std::{fs, path::PathBuf};

struct Directory(PathBuf, SystemTime);

impl Directory {
    fn new() -> Self {
        let id = getrandom::u64().unwrap();
        let path = std::env::temp_dir().join(format!("acme-grants-{id:016x}"));
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
            .create(&path)
            .unwrap();
        #[cfg(not(unix))]
        fs::create_dir(&path).unwrap();
        Self(path, SystemTime::now())
    }

    fn server(&self) -> Harness {
        let mut settings = options();
        settings.client_grants = 2;
        let harness = harness_with(settings, store::sqlite::open(&self.0, 2).unwrap());
        let now = self.1;
        let server = harness.server.with_clock(Arc::new(move || now));
        Harness { server, ..harness }
    }

    fn path(&self) -> PathBuf {
        self.0.join("grants.sqlite3")
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn sign_in_rotation_and_reuse_revocation_survive_reopen() {
    let dir = Directory::new();
    let (reference, cookie) = dir.server().start(&authorization(&[]));
    let (_, fields) = location(&dir.server().decide(&reference, &cookie, "approve"));
    let code = &fields["code"];
    let server = dir.server();
    assert!(
        server
            .store
            .get_pending(&reference, SystemTime::now())
            .unwrap()
            .is_none()
    );
    let first = json_body(&server.exchange(code));
    let old_access = first["access_token"].as_str().unwrap();
    let refresh = first["refresh_token"].as_str().unwrap();
    drop(server);

    let server = dir.server();
    assert!(server.grant(old_access).is_ok());
    let second = json_body(&server.refresh(refresh, None));
    let access = second["access_token"].as_str().unwrap();
    drop(server);
    let contents = fs::read(dir.path()).unwrap();
    for secret in [code.as_str(), old_access, refresh, access, VERIFIER] {
        assert!(
            !contents
                .windows(secret.len())
                .any(|w| w == secret.as_bytes())
        );
    }
    let server = dir.server();
    assert!(server.grant(old_access).is_err());
    assert!(server.grant(access).is_ok());
    assert_eq!(json_body(&server.exchange(code))["error"], "invalid_grant");
    drop(server);
    let server = dir.server();
    assert!(server.grant(access).is_err());
    let retry = server.refresh(second["refresh_token"].as_str().unwrap(), None);
    assert_eq!(json_body(&retry)["error"], "invalid_grant");
}

#[test]
fn a_restarted_issuer_applies_the_current_client_policy_to_new_tokens() {
    let dir = Directory::new();
    let server = dir.server();
    let request = authorization(&[("scope", "acme:read acme:write")]);
    let tokens = json_body(&server.exchange(&server.code(&request)));
    let refresh = tokens["refresh_token"].as_str().unwrap();
    let code = server.code(&request);
    drop(server);

    let mut settings = options();
    settings.clients[0].scopes = vec!["acme:read".to_owned()];
    settings.lifetimes.refresh_grace = Duration::ZERO;
    let server = harness_with(settings, store::sqlite::open(&dir.0, 2).unwrap());
    assert_eq!(json_body(&server.exchange(&code))["error"], "invalid_grant");
    assert_eq!(
        json_body(&server.refresh(refresh, Some("acme:write")))["error"],
        "invalid_scope"
    );
    let renewed = json_body(&server.refresh(refresh, None));
    assert_eq!(renewed["scope"], "acme:read");
    let access = renewed["access_token"].as_str().unwrap();
    assert!(server.grant(access).is_ok());
    assert_eq!(
        json_body(&server.refresh(refresh, Some("acme:write")))["error"],
        "invalid_grant"
    );
    assert!(server.grant(access).is_err());
}

#[test]
fn startup_restores_eviction_order_capacity_and_cross_pool_replay() {
    let dir = Directory::new();
    let issue = |server: &Harness| {
        let token = server.token(
            &[
                ("grant_type", "client_credentials"),
                ("client_id", MACHINE),
                ("client_secret", MACHINE_SECRET),
            ],
            &[],
        );
        json_body(&token)["access_token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let server = dir.server();
    let (one, _) = server.start(&authorization(&[]));
    let (two, _) = server.start(&authorization(&[]));
    let first = issue(&server);
    let second = issue(&server);
    let now = SystemTime::now();
    let record = AssertionRecord {
        digest: wire::digest("assertion"),
        expires_at: now + Duration::from_secs(60),
    };
    assert_eq!(
        server
            .store
            .use_client_assertion(record.clone(), ClientAssertionPool::Configured, now),
        Ok(true)
    );
    drop(server);
    assert!(matches!(open_sqlite(&dir.0, 1), Err(StoreError::Full)));

    let server = dir.server();
    server.start(&authorization(&[]));
    assert!(server.store.get_pending(&one, now).unwrap().is_none());
    assert!(server.store.get_pending(&two, now).unwrap().is_some());
    let third = issue(&server);
    assert_eq!(
        server
            .store
            .use_client_assertion(record.clone(), ClientAssertionPool::Document, now),
        Ok(false)
    );
    assert_eq!(server.store.purge_expired(record.expires_at, 1), Ok(1));
    drop(server);
    let server = dir.server();
    assert!(server.grant(&first).is_err());
    assert!(server.grant(&second).is_ok());
    assert!(server.grant(&third).is_ok());
    assert_eq!(
        server
            .store
            .use_client_assertion(record, ClientAssertionPool::Document, now),
        Ok(true)
    );
}

#[test]
fn pending_replacement_preserves_eviction_order_with_and_without_restart() {
    for reopen in [false, true] {
        let dir = Directory::new();
        let mut server = dir.server();
        let (first, _) = server.start(&authorization(&[]));
        let (second, _) = server.start(&authorization(&[]));
        let pending = server.store.get_pending(&first, dir.1).unwrap().unwrap();
        for _ in 0..10 {
            server.store.put_pending(pending.clone()).unwrap();
        }
        assert!(server.store.inner.queued_references() <= 4);
        assert!(server.store.get_pending(&second, dir.1).unwrap().is_some());
        if reopen {
            drop(server);
            server = dir.server();
        }
        server.start(&authorization(&[]));
        assert!(server.store.get_pending(&first, dir.1).unwrap().is_some());
        assert!(server.store.get_pending(&second, dir.1).unwrap().is_none());
    }
}

#[test]
fn refuses_unmarked_data_and_an_access_record_detached_from_its_family() {
    let dir = Directory::new();
    let server = dir.server();
    let tokens = json_body(&server.exchange(&server.code(&authorization(&[]))));
    let digest = wire::digest(tokens["access_token"].as_str().unwrap());
    let (mut access, _) = server.store.lookup_access(&digest, dir.1).unwrap().unwrap();
    drop(server);
    let marker = dir.0.join("grants.ready");
    fs::remove_file(&marker).unwrap();
    assert!(open_sqlite(&dir.0, 2).is_err());
    fs::File::create_new(marker).unwrap();

    let db = rusqlite::Connection::open(dir.path()).unwrap();
    let original = serde_json::to_vec(&access).unwrap();
    access.family_id = "different".to_owned();
    let changed = serde_json::to_vec(&access).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE grants SET value = ?1 WHERE value = ?2",
            [changed, original]
        )
        .unwrap(),
        1
    );
    drop(db);
    assert!(open_sqlite(&dir.0, 2).is_err());
}

#[test]
fn resumes_blank_first_setup_but_refuses_lost_initialized_state() {
    let dir = Directory::new();
    let mut create = fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut create, 0o600);
    create
        .write(true)
        .create_new(true)
        .open(dir.path())
        .unwrap();
    drop(open_sqlite(&dir.0, 2).unwrap());
    fs::File::create(dir.path()).unwrap();
    assert!(open_sqlite(&dir.0, 2).is_err());
    fs::remove_file(dir.path()).unwrap();
    assert!(open_sqlite(&dir.0, 2).is_err());
    assert!(!dir.path().exists());
}

#[test]
fn incompatible_or_busy_database_never_falls_back_to_empty_state() {
    let dir = Directory::new();
    let store = open_sqlite(&dir.0, 1).unwrap();
    assert!(
        matches!(open_sqlite(&dir.0, 1), Err(StoreError::Unavailable(message)) if message.contains("in use"))
    );
    drop(store);
    let db = rusqlite::Connection::open(dir.path()).unwrap();
    db.execute_batch("PRAGMA user_version = 2").unwrap();
    assert!(open_sqlite(&dir.0, 1).is_err());
    db.execute_batch(
        "PRAGMA user_version = 1;
        INSERT INTO grants(key, value) VALUES (x'00', x'01');",
    )
    .unwrap();
    assert!(open_sqlite(&dir.0, 1).is_err());
}

#[test]
fn failed_transaction_blocks_reads_and_rolls_back_all_records() {
    let dir = Directory::new();
    let server = dir.server();
    let code = server.code(&authorization(&[]));
    let tokens = json_body(&server.exchange(&code));
    let refresh = tokens["refresh_token"].as_str().unwrap();
    let second = json_body(&server.refresh(refresh, None));
    let access = second["access_token"].as_str().unwrap();
    drop(server);
    let db = rusqlite::Connection::open(dir.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse BEFORE DELETE ON grants
        WHEN (SELECT count(*) FROM grants) = 2
        BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
    )
    .unwrap();
    drop(db);
    let server = dir.server();
    assert!(server.grant(access).is_ok());
    let family = server
        .store
        .lookup_access(&wire::digest(access), SystemTime::now())
        .unwrap()
        .unwrap()
        .1;
    assert_eq!(server.exchange(&code).status, 503);
    assert!(matches!(
        server.store.get_family(&family.id, SystemTime::now()),
        Err(StoreError::Unavailable(_))
    ));
    drop(server);
    let mut settings = options();
    settings.lifetimes.refresh_grace = Duration::ZERO;
    let server = harness_with(settings, store::sqlite::open(&dir.0, 2).unwrap());
    assert_eq!(server.refresh(refresh, None).status, 503);
    drop(server);
    let server = dir.server();
    assert!(server.grant(access).is_ok());
    assert!(matches!(
        server
            .store
            .take_code(&wire::digest(&code), PUBLIC, false, SystemTime::now()),
        Ok(CodeTake::Reused(_))
    ));
}

#[cfg(unix)]
#[test]
fn refuses_public_directories_symlinks_and_shared_database_files() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = Directory::new();
    fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(open_sqlite(&dir.0, 1).is_err());
    assert!(!dir.path().exists());
    fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o700)).unwrap();
    drop(open_sqlite(&dir.0, 1).unwrap());
    let other = Directory::new();
    symlink(dir.path(), other.path()).unwrap();
    assert!(open_sqlite(&other.0, 1).is_err());
    fs::hard_link(dir.path(), dir.0.join("copy")).unwrap();
    assert!(open_sqlite(&dir.0, 1).is_err());
}
