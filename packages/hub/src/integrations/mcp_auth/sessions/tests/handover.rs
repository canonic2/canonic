use super::*;

#[cfg(target_os = "macos")]
#[test]
#[ignore = "creates, locks and deletes only an explicit disposable native keychain"]
fn native_keychain_handover_recovers_from_locked_activation_refresh_and_logout() {
    let (store, control) = super::super::super::store::native_macos::fixture();
    native_locked_roundtrip(&store, || control.lock(), || control.unlock());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the explicitly selected fixture-owned private Secret Service"]
fn native_secret_service_handover_recovers_from_locked_activation_refresh_and_logout() {
    assert_eq!(
        std::env::var("HUB_TEST_OWNED_SECRET_SERVICE").as_deref(),
        Ok("1")
    );
    let control = std::path::PathBuf::from(std::env::var_os("GNOME_KEYRING_CONTROL").unwrap());
    assert!(
        control
            .parent()
            .unwrap()
            .join(".hub-auth-native-provider")
            .is_file()
    );
    let lock = || {
        let service = dbus_secret_service::SecretService::connect_with_max_prompt_timeout(
            dbus_secret_service::EncryptionType::Dh,
            0,
        )
        .unwrap();
        let collection = service.get_default_collection().unwrap();
        collection.lock().unwrap();
        assert!(collection.is_locked().unwrap());
    };
    let unlock = || {
        use std::io::{Read, Write};
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        use std::os::unix::net::UnixStream;
        let path = control.join("control");
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        assert!(metadata.file_type().is_socket());
        assert_eq!(metadata.uid(), nix::unistd::geteuid().as_raw());
        let mut wire = UnixStream::connect(path).unwrap();
        wire.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        wire.set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let peer = nix::sys::socket::getsockopt(&wire, nix::sys::socket::sockopt::PeerCredentials)
            .unwrap();
        assert_eq!(peer.uid(), nix::unistd::geteuid().as_raw());
        assert_eq!(
            peer.pid(),
            std::env::var("HUB_TEST_SECRET_SERVICE_PID")
                .unwrap()
                .parse::<i32>()
                .unwrap()
        );
        assert_eq!(
            std::fs::read_link(format!("/proc/{}/exe", peer.pid())).unwrap(),
            std::path::Path::new("/usr/bin/gnome-keyring-daemon")
        );
        // Fixture-only use of GNOME's native unlock packet (operation 1):
        // https://github.com/GNOME/gnome-keyring/blob/main/daemon/control/gkd-control-client.c
        // The CLI's initialization path does not unlock an already locked daemon.
        let password = b"hub-native-fixture-only-password";
        let length = u32::try_from(password.len()).unwrap();
        let mut packet = Zeroizing::new(Vec::new());
        packet.extend_from_slice(&(12 + length).to_be_bytes());
        packet.extend_from_slice(&1u32.to_be_bytes());
        packet.extend_from_slice(&length.to_be_bytes());
        packet.extend_from_slice(password);
        wire.write_all(&[0]).unwrap(); // Linux peer-credential handshake.
        wire.write_all(&packet).unwrap();
        let mut reply = [0u8; 8];
        wire.read_exact(&mut reply).unwrap();
        assert_eq!(&reply[..4], &8u32.to_be_bytes());
        assert_eq!(&reply[4..], &0u32.to_be_bytes());
        let service = dbus_secret_service::SecretService::connect_with_max_prompt_timeout(
            dbus_secret_service::EncryptionType::Dh,
            0,
        )
        .unwrap();
        let collection = service.get_default_collection().unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        while collection.is_locked().unwrap() {
            assert!(
                Instant::now() < until,
                "Fixture unlock did not unlock its selected collection"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    native_locked_roundtrip(&super::super::super::store::select(None), lock, unlock);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn native_locked_roundtrip(
    store: &Arc<dyn CredentialStore>,
    lock_store: impl Fn(),
    unlock_store: impl Fn(),
) {
    struct Cleanup<'a> {
        store: Arc<dyn CredentialStore>,
        id: String,
        unlock: &'a dyn Fn(),
    }
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let unlocked =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.unlock)())).is_ok();
            let deleted = unlocked && self.store.delete(&self.id).is_ok();
            assert!(
                deleted || std::thread::panicking(),
                "native fixture credential cleanup failed"
            );
        }
    }
    let f = Fixture::new();
    let sessions = || {
        Sessions::new(
            Records::new(f.home.clone()),
            Arc::clone(store),
            Settings::default(),
            Admission::new(),
            super::super::super::authority::Authority::fixture(),
        )
    };
    let source = sessions();
    let key = f.key("native-lock", Some(PROJECT));
    let _cleanup = Cleanup {
        store: Arc::clone(store),
        id: key.id(),
        unlock: &unlock_store,
    };
    f.login(&source, &key);
    let grant = source.issue(&key, "native-lock-client").unwrap();
    let inventory = source.inventory();
    source.authority.prepare().unwrap().fence().unwrap();
    lock_store();
    let successor = sessions();
    assert_eq!(successor.load().unwrap().len(), 1);
    successor.restore(inventory).unwrap();
    assert_eq!(view(&successor, &key).state, State::WaitingForStore);
    assert!(matches!(successor.bearer(&key), Err(Need::Unavailable(_))));
    assert!(matches!(
        successor.authorized_bearer(&key, Some(&grant.access_token), true, true),
        Err(Need::Unavailable(_))
    ));
    unlock_store();
    assert!(store.read(&key.id()).unwrap().is_some());
    successor.reload(&successor.session(&key.id()).unwrap());
    let bearer = successor.bearer(&key).unwrap();
    assert!(successor.authorize(&grant.access_token).is_some());
    lock_store();
    assert_eq!(successor.rejected(&bearer).err(), Some(Need::Login));
    assert!(successor.records.pending(&key.id()).unwrap());
    unlock_store();
    let recovered = sessions();
    recovered.load().unwrap();
    assert!(recovered.authorize(&grant.access_token).is_none());
    assert_eq!(recovered.bearer(&key).err(), Some(Need::Login));
    assert_eq!(f.auth.refresh_count(), 1);
    assert_eq!(f.auth.reused_refresh_tokens(), 0);
    f.login(&recovered, &key);
    lock_store();
    assert!(recovered.logout(&key).is_err());
    assert!(recovered.records.pending(&key.id()).unwrap());
    unlock_store();
    recovered.logout(&key).unwrap();
    assert_eq!(store.read(&key.id()).unwrap(), None);
    assert!(
        Records::new(f.home.clone())
            .load(&key.id())
            .unwrap()
            .is_none()
    );
}

#[test]
fn handover_inventory_refuses_missing_duplicate_foreign_and_unknown_reader_inputs() {
    let f = Fixture::new();
    let source = f.sessions(Settings::default());
    f.login(&source, &f.key("first", Some(PROJECT)));
    f.login(&source, &f.key("second", Some(OTHER)));
    let valid = serde_json::to_value(source.inventory()).unwrap();
    Sessions::validate_inventory(&f.home, &source.inventory()).unwrap();
    for change in ["missing", "duplicate", "foreign", "reader"] {
        let mut input = valid.clone();
        match change {
            "missing" => {
                input["sessions"].as_array_mut().unwrap().pop();
            }
            "duplicate" => {
                input["sessions"][1] = input["sessions"][0].clone();
            }
            "foreign" => {
                input["sessions"][0]["id"] = serde_json::json!("foreign-session");
            }
            "reader" => {
                input["reader"] = serde_json::json!("unknown-reader");
            }
            _ => unreachable!(),
        }
        let decoded = serde_json::from_value::<Inventory>(input);
        assert!(match decoded {
            Err(_) => true,
            Ok(inventory) => Sessions::validate_inventory(&f.home, &inventory).is_err(),
        });
        assert!(source.authority.enter().is_ok());
        assert_eq!(source.count().load(Ordering::SeqCst), 2);
    }
}

#[test]
fn handover_restores_original_retry_and_last_use_deadlines_without_crossing_projects() {
    let f = Fixture::new();
    let source = f.sessions(Settings::default());
    let one = f.login(&source, &f.key("first", Some(PROJECT)));
    let two = f.login(&source, &f.key("second", Some(OTHER)));
    let grant = source.issue(&one, "retained-client").unwrap();
    let now = record::now();
    let session = source.session(&one.id()).unwrap();
    lock(&session.record).last_used = now - 100;
    *lock(&session.retry) = Retry {
        at: now + 600,
        failures: 4,
    };
    let inventory = source.inventory();
    let mut preparation = source.authority.prepare().unwrap();
    preparation.fence().unwrap();
    assert!(source.logout(&one).is_err());
    let successor = f.sessions(Settings::default());
    successor.load().unwrap();
    successor.restore(inventory).unwrap();
    let restored = successor.session(&one.id()).unwrap();
    assert_eq!(lock(&restored.retry).at, now + 600);
    assert_eq!(lock(&restored.retry).failures, 4);
    assert_eq!(lock(&restored.record).last_used, now - 100);
    assert!(successor.authorize(&grant.access_token).is_some());
    successor.logout(&one).unwrap();
    assert!(successor.authorize(&grant.access_token).is_none());
    assert!(successor.bearer(&two).is_ok());
    assert!(source.authority.enter().is_err());
}

#[test]
fn handover_waits_for_logout_revocation_and_never_restores_the_ended_grant() {
    let f = Fixture::new();
    let source = f.sessions(Settings::default());
    let key = f.login(&source, &f.key("logout", Some(PROJECT)));
    let grant = source.issue(&key, "local-client").unwrap();
    let (endpoint, arrived, release) = stalled_token_endpoint();
    {
        let session = source.session(&key.id()).unwrap();
        lock(&session.record)
            .authorization
            .as_mut()
            .unwrap()
            .revocation_endpoint = Some(endpoint);
        // Only one revocation call is needed to hold the transaction barrier.
        lock(&session.secret).as_mut().unwrap().refresh_token = None;
    }
    source.logout(&key).unwrap();
    arrived.recv_timeout(WAIT).unwrap();
    let mut preparation = source.authority.prepare().unwrap();
    assert!(!preparation.ready());
    assert!(preparation.fence().is_err());
    release.send(()).unwrap();
    wait_for("revocation to release writer authority", || {
        preparation.ready()
    });
    preparation.fence().unwrap();
    let successor = f.sessions(Settings::default());
    successor.load().unwrap();
    assert!(successor.authorize(&grant.access_token).is_none());
    assert_eq!(successor.bearer(&key).err(), Some(Need::Login));
    assert_eq!(successor.count().load(Ordering::SeqCst), 0);
    assert!(source.logout(&key).is_err());
}

struct UncertainStore {
    inner: Arc<Memory>,
    lose_write: std::sync::atomic::AtomicBool,
    lose_delete: std::sync::atomic::AtomicBool,
}
impl CredentialStore for UncertainStore {
    fn read(&self, id: &str) -> Result<Option<Secret>, super::super::super::store::StoreError> {
        self.inner.read(id)
    }
    fn write(
        &self,
        id: &str,
        secret: &Secret,
    ) -> Result<(), super::super::super::store::StoreError> {
        self.inner.write(id, secret)?;
        if self.lose_write.swap(false, Ordering::SeqCst) {
            return Err(super::super::super::store::StoreError::Failed(
                "lost write reply".into(),
            ));
        }
        Ok(())
    }
    fn delete(&self, id: &str) -> Result<(), super::super::super::store::StoreError> {
        self.inner.delete(id)?;
        if self.lose_delete.swap(false, Ordering::SeqCst) {
            return Err(super::super::super::store::StoreError::Failed(
                "lost delete reply".into(),
            ));
        }
        Ok(())
    }
}

#[test]
fn handover_cannot_restore_grants_after_uncertain_secret_write_or_delete() {
    for deleting in [false, true] {
        let f = Fixture::new();
        let store = Arc::new(UncertainStore {
            inner: f.store.clone(),
            lose_write: false.into(),
            lose_delete: false.into(),
        });
        let sessions = || {
            Sessions::new(
                Records::new(f.home.clone()),
                store.clone(),
                Settings::default(),
                Admission::new(),
                super::super::super::authority::Authority::fixture(),
            )
        };
        let source = sessions();
        let key = f.login(&source, &f.key("uncertain-store", Some(PROJECT)));
        let grant = source.issue(&key, "local-client").unwrap();
        if deleting {
            store.lose_delete.store(true, Ordering::SeqCst);
            assert!(source.logout(&key).is_err());
        } else {
            let bearer = source.bearer(&key).unwrap();
            store.lose_write.store(true, Ordering::SeqCst);
            assert_eq!(source.rejected(&bearer).err(), Some(Need::Login));
        }
        assert!(source.records.pending(&key.id()).unwrap());
        let mut preparation = source.authority.prepare().unwrap();
        preparation.fence().unwrap();
        let successor = sessions();
        successor.load().unwrap();
        assert!(successor.authorize(&grant.access_token).is_none());
        assert_eq!(
            successor
                .refresh_grant(&grant.refresh_token, "local-client")
                .err(),
            Some(GrantError::InvalidGrant)
        );
        assert_eq!(successor.bearer(&key).err(), Some(Need::Login));
        assert_eq!(f.auth.refresh_count(), usize::from(!deleting));
        assert_eq!(f.auth.reused_refresh_tokens(), 0);
    }
}
