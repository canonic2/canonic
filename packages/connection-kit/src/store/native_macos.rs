//! Exercise the production adapter against an explicit disposable keychain.
use super::{Arc, Chunked, CredentialStore, SERVICE, macos};
use security_framework::os::macos::keychain::{
    CreateOptions, KeychainUserInteractionLock, SecKeychain,
};

pub struct Control {
    chain: SecKeychain,
    path: std::path::PathBuf,
    directory: Option<tempfile::TempDir>,
    _interaction: KeychainUserInteractionLock,
}
const PASSWORD: &str = "fixture-only-keychain-password";
impl Control {
    /// # Panics
    /// Panics if the system tool cannot lock the fixture keychain.
    pub fn lock(&self) {
        assert!(
            std::process::Command::new("/usr/bin/security")
                .arg("lock-keychain")
                .arg(&self.path)
                .output()
                .expect("lock the isolated fixture keychain")
                .status
                .success()
        );
    }
    /// # Panics
    /// Panics if the fixture password cannot unlock the keychain.
    pub fn unlock(&self) {
        self.chain
            .clone()
            .unlock(Some(PASSWORD))
            .expect("unlock the isolated fixture keychain");
    }
}
impl Drop for Control {
    fn drop(&mut self) {
        let deleted = std::process::Command::new("/usr/bin/security")
            .arg("delete-keychain")
            .arg(&self.path)
            .output()
            .is_ok_and(|output| output.status.success());
        if !deleted {
            if let Some(directory) = self.directory.take() {
                eprintln!(
                    "Preserved owned keychain fixture after cleanup failure: {}",
                    directory.keep().display()
                );
            }
            assert!(
                std::thread::panicking(),
                "Could not delete the owned fixture keychain"
            );
        }
    }
}

/// # Panics
/// Panics if the temporary directory or keychain cannot be created,
/// or if user interaction cannot be checked and disabled.
#[must_use]
pub fn fixture() -> (Arc<dyn CredentialStore>, Control) {
    let directory = tempfile::Builder::new()
        .prefix("acme-keychain-")
        .tempdir()
        .expect("create the isolated keychain directory");
    let path = directory.path().join("fixture.keychain-db");
    assert!(SecKeychain::user_interaction_allowed().expect("read keychain interaction setting"));
    let interaction =
        SecKeychain::disable_user_interaction().expect("disable fixture keychain interaction");
    let chain = CreateOptions::new()
        .password(PASSWORD)
        .prompt_user(false)
        .create(&path)
        .expect("create the isolated fixture keychain");
    let store = Arc::new(Chunked(macos::Keychain(chain.clone(), SERVICE)));
    (
        store,
        Control {
            chain,
            path,
            directory: Some(directory),
            _interaction: interaction,
        },
    )
}

#[cfg(test)]
#[test]
#[ignore = "creates and deletes only explicit disposable native keychains"]
fn native_keychain_recovers_headless_fragment_collisions() {
    use super::{Entries, part_name, tests};
    use security_framework_sys::base::errSecDuplicateItem;

    let (store, control) = fixture();
    let entries = macos::Keychain(control.chain.clone(), SERVICE);
    let id = "fixture-session";
    let invalid_utf8 = &[0xff];
    let replacement = tests::secret(3_000);
    let seed = || {
        for index in 1..=8 {
            control
                .chain
                .add_generic_password(SERVICE, &part_name(id, index), invalid_utf8)
                .unwrap();
        }
    };
    control
        .chain
        .add_generic_password(SERVICE, "fixture-session-extra.1", invalid_utf8)
        .unwrap();
    control
        .chain
        .add_generic_password("fixture-other-service", "fixture-session.1", invalid_utf8)
        .unwrap();

    seed();
    assert!(store.read(id).unwrap().is_none());
    assert!(entries.get("fixture-session.1").is_err());
    assert!(entries.contains("fixture-session.1").unwrap());
    assert_eq!(
        control
            .chain
            .add_generic_password(SERVICE, "fixture-session.1", b"fixture")
            .unwrap_err()
            .code(),
        errSecDuplicateItem
    );
    store.write(id, &replacement).unwrap();
    assert_eq!(store.read(id).unwrap(), Some(replacement.clone()));
    assert!(!entries.contains("fixture-session.8").unwrap());
    let short = tests::secret(10);
    store.write(id, &short).unwrap();
    assert_eq!(store.read(id).unwrap(), Some(short));
    assert!(!entries.contains("fixture-session.1").unwrap());
    store.delete(id).unwrap();

    seed();
    store.delete(id).unwrap();
    for index in 0..=8 {
        assert!(!entries.contains(&part_name(id, index)).unwrap());
    }
    assert!(entries.contains("fixture-session-extra.1").unwrap());
    assert!(
        control
            .chain
            .find_generic_password("fixture-other-service", "fixture-session.1")
            .is_ok()
    );
    store.write(id, &replacement).unwrap();
    assert_eq!(store.read(id).unwrap(), Some(replacement));
}
