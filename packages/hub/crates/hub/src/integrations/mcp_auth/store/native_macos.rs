//! Test-only native API adapter using an explicit disposable keychain.
use super::*;
use security_framework::os::macos::{
    keychain::{CreateOptions, KeychainUserInteractionLock, SecKeychain},
    passwords::find_generic_password,
};

struct Isolated(SecKeychain);
fn error(error: security_framework::base::Error) -> StoreError {
    map_error(keyring::macos::decode_error(error))
}
impl Entries for Isolated {
    fn get(&self, name: &str) -> Result<Option<Zeroizing<String>>, StoreError> {
        match find_generic_password(Some(std::slice::from_ref(&self.0)), SERVICE, name) {
            Ok((password, _)) => String::from_utf8(password.to_vec())
                .map(Zeroizing::new)
                .map(Some)
                .map_err(|_| StoreError::Failed("invalid fixture credential encoding".into())),
            Err(cause) if cause.code() == -25300 => Ok(None),
            Err(cause) => Err(error(cause)),
        }
    }
    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        self.0
            .set_generic_password(SERVICE, name, value.as_bytes())
            .map_err(error)
    }
    fn remove(&self, name: &str) -> Result<(), StoreError> {
        match find_generic_password(Some(std::slice::from_ref(&self.0)), SERVICE, name) {
            Ok((_, item)) => {
                item.delete();
                Ok(())
            }
            Err(cause) if cause.code() == -25300 => Ok(()),
            Err(cause) => Err(error(cause)),
        }
    }
}

pub(in crate::integrations::mcp_auth) struct Control {
    chain: SecKeychain,
    path: std::path::PathBuf,
    directory: Option<tempfile::TempDir>,
    _interaction: KeychainUserInteractionLock,
}
const PASSWORD: &str = "fixture-only-keychain-password";
impl Control {
    pub(in crate::integrations::mcp_auth) fn lock(&self) {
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
    pub(in crate::integrations::mcp_auth) fn unlock(&self) {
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

pub(in crate::integrations::mcp_auth) fn fixture() -> (Arc<dyn CredentialStore>, Control) {
    let directory = tempfile::Builder::new()
        .prefix("hub-keychain-")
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
    let store = Arc::new(Chunked(Isolated(chain.clone())));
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
