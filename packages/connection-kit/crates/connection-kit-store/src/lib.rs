//! Token storage in the operating system's credential store, and an in-process
//! store for tests. Secrets live in zeroizing buffers and never reach a file.

use serde::{Deserialize, Serialize};
#[cfg(feature = "native")]
use std::sync::Arc;
use std::{collections::HashMap, sync::Mutex};
use zeroize::{Zeroize, Zeroizing};

#[cfg(all(feature = "native", target_os = "macos"))]
mod macos;
#[cfg(all(
    feature = "native",
    any(test, feature = "test-support"),
    target_os = "macos"
))]
pub mod native_macos;
#[cfg(all(feature = "native", target_os = "linux"))]
mod secret_service;

#[cfg(all(
    feature = "native",
    any(test, all(feature = "test-support", target_os = "macos"))
))]
const SERVICE: &str = "acme-connection-kit-test";
/// The most bytes one of the [`Entries`] may hold on every platform.
// keyring stores Windows passwords as UTF-16: 1,000 UTF-8 bytes need at most
// 2,000 UTF-16 bytes, below Credential Manager's 2,560-byte blob limit.
// Apply the same bound everywhere so token sets remain portable.
pub const ENTRY_BYTES: usize = 1_000;
#[cfg(any(feature = "native", test))]
const CHUNK: usize = ENTRY_BYTES;
// Preserve the wire prefix for existing multipart credentials.
#[cfg(any(feature = "native", test))]
const CHUNK_PREFIX: &str = "hub-chunks:";

/// One session's secrets: its token set and a registered client's secret.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub client_secret: Option<String>,
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Secret(<redacted>)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
        self.client_secret.zeroize();
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// No credential store exists, as on a host without a Secret Service provider.
    #[error("no usable credential store: {0}")]
    Unavailable(String),
    /// The store exists but is locked until the user unlocks it.
    #[error("the credential store is locked")]
    Locked,
    #[error("credential store failure: {0}")]
    Failed(String),
}

pub trait CredentialStore: Send + Sync {
    /// # Errors
    /// Reports a locked or unavailable store or a malformed stored secret.
    /// A missing item returns `Ok(None)`.
    fn read(&self, id: &str) -> Result<Option<Secret>, StoreError>;
    /// # Errors
    /// Returns a store error if the credential cannot be encoded or saved.
    fn write(&self, id: &str, secret: &Secret) -> Result<(), StoreError>;
    /// # Errors
    /// Returns a store error if the credential cannot be removed.
    fn delete(&self, id: &str) -> Result<(), StoreError>;
}

/// Open the native credential store under a caller-owned service name.
/// The store never falls back to files or memory. Keep the service name
/// stable across releases. Use opaque IDs without dot-number suffixes.
#[cfg(feature = "native")]
#[must_use]
pub fn system(service: &'static str) -> Arc<dyn CredentialStore> {
    #[cfg(all(feature = "native", target_os = "macos"))]
    return Arc::new(System(service));
    #[cfg(not(target_os = "macos"))]
    Arc::new(Chunked(System(service)))
}

/// Open the same native store for single named values, such as a password the
/// user typed. Use a service name that no [`system`] store uses.
#[cfg(feature = "native")]
#[must_use]
pub fn entries(service: &'static str) -> Arc<dyn Entries> {
    Arc::new(System(service))
}

fn encode(secret: &Secret) -> Result<Zeroizing<String>, StoreError> {
    serde_json::to_string(secret)
        .map(Zeroizing::new)
        .map_err(|error| StoreError::Failed(error.to_string()))
}

fn decode(text: &str) -> Result<Secret, StoreError> {
    serde_json::from_str(text).map_err(|_| StoreError::Failed("unreadable stored token set".into()))
}

/// Split an encoded secret into store entries: the head names how many parts follow.
#[cfg(any(feature = "native", test))]
fn split(text: &str) -> Vec<Zeroizing<String>> {
    if text.len() <= CHUNK && !text.starts_with(CHUNK_PREFIX) {
        return vec![Zeroizing::new(text.to_owned())];
    }
    let mut rest = text;
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let mut end = rest.len().min(CHUNK);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        parts.push(Zeroizing::new(rest[..end].to_owned()));
        rest = &rest[end..];
    }
    let mut entries = vec![Zeroizing::new(format!("{CHUNK_PREFIX}{}", parts.len()))];
    entries.extend(parts);
    entries
}

#[cfg(any(feature = "native", test))]
fn part_name(id: &str, index: usize) -> String {
    if index == 0 {
        id.to_owned()
    } else {
        format!("{id}.{index}")
    }
}

/// Named values in a credential store, each kept as one entry of at most
/// [`ENTRY_BYTES`]. Use a [`CredentialStore`] for OAuth sessions.
pub trait Entries: Send + Sync {
    /// Read an entry. An absent entry returns `Ok(None)`.
    /// # Errors
    /// Reports a locked or unavailable store or a value that is not text.
    fn get(&self, name: &str) -> Result<Option<Zeroizing<String>>, StoreError>;
    /// Whether an entry exists, without reading its value where the system
    /// allows that.
    /// # Errors
    /// Reports a locked or unavailable store.
    fn contains(&self, name: &str) -> Result<bool, StoreError> {
        Ok(self.get(name)?.is_some())
    }
    /// Save a value, replacing an earlier one.
    /// # Errors
    /// Reports a locked or unavailable store or a value it cannot hold.
    fn set(&self, name: &str, value: &str) -> Result<(), StoreError>;
    /// Remove an entry. An absent entry is not an error.
    /// # Errors
    /// Reports a locked or unavailable store.
    fn remove(&self, name: &str) -> Result<(), StoreError>;
}

/// The operating system's credential store: the default user keychain on macOS,
/// Credential Manager on Windows and the Secret Service elsewhere.
#[cfg(feature = "native")]
struct System(&'static str);

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[cfg(feature = "native")]
impl System {
    fn entry(&self, name: &str) -> Result<keyring::Entry, StoreError> {
        keyring::Entry::new(self.0, name).map_err(map_error)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[cfg(feature = "native")]
impl Entries for System {
    fn get(&self, name: &str) -> Result<Option<Zeroizing<String>>, StoreError> {
        match self.entry(name)?.get_password() {
            Ok(value) => Ok(Some(Zeroizing::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(map_error(error)),
        }
    }

    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        self.entry(name)?.set_password(value).map_err(map_error)
    }

    fn remove(&self, name: &str) -> Result<(), StoreError> {
        match self.entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(map_error(error)),
        }
    }
}

#[cfg(not(target_os = "linux"))]
#[cfg(feature = "native")]
fn map_error(error: keyring::Error) -> StoreError {
    match error {
        keyring::Error::NoStorageAccess(cause) => {
            let text = cause.to_string();
            if text.to_ascii_lowercase().contains("lock") {
                StoreError::Locked
            } else {
                StoreError::Unavailable(text)
            }
        }
        keyring::Error::PlatformFailure(cause) => StoreError::Failed(cause.to_string()),
        other => StoreError::Failed(other.to_string()),
    }
}

/// Token sets kept as one entry, or as a head entry naming how many parts
/// follow when the set exceeds [`CHUNK`].
#[cfg(any(feature = "native", test))]
struct Chunked<E>(E);

#[cfg(any(feature = "native", test))]
impl<E: Entries> Chunked<E> {
    /// Remove the parts numbered `first` and above, whatever the head says,
    /// so parts left by a longer earlier set are found too. Removal runs from
    /// the highest part down: if it fails, the parts left still start at
    /// `first` with no gap, and the next sweep finds them all.
    fn sweep(&self, id: &str, first: usize) -> Result<(), StoreError> {
        let mut end = first;
        while self.0.contains(&part_name(id, end))? {
            end += 1;
        }
        for index in (first..end).rev() {
            self.0.remove(&part_name(id, index))?;
        }
        Ok(())
    }
}

#[cfg(any(feature = "native", test))]
impl<E: Entries> CredentialStore for Chunked<E> {
    fn read(&self, id: &str) -> Result<Option<Secret>, StoreError> {
        let Some(head) = self.0.get(id)? else {
            return Ok(None);
        };
        let Some(count) = head.strip_prefix(CHUNK_PREFIX) else {
            return decode(&head).map(Some);
        };
        let count: usize = count
            .parse()
            .map_err(|_| StoreError::Failed("unreadable stored token set".into()))?;
        let mut text = Zeroizing::new(String::new());
        for index in 1..=count {
            let part = self
                .0
                .get(&part_name(id, index))?
                .ok_or_else(|| StoreError::Failed("incomplete stored token set".into()))?;
            text.push_str(&part);
        }
        decode(&text).map(Some)
    }

    fn write(&self, id: &str, secret: &Secret) -> Result<(), StoreError> {
        let encoded = encode(secret)?;
        let entries = split(&encoded);
        // Unpublish a multipart set before replacing any parts. Leaving its old
        // head visible can decode a mixture of old and new tokens after failure.
        // Session transaction intent protects recovery even if a native store
        // applies a write but loses its acknowledgement.
        if entries.len() > 1 {
            self.0.remove(id)?;
        }
        // Parts first, head last: a reader never sees a head without its parts.
        for (index, entry) in entries.iter().enumerate().skip(1) {
            self.0.set(&part_name(id, index), entry)?;
        }
        self.0.set(id, &entries[0])?;
        // Parts of a longer earlier set are no longer named by the head.
        self.sweep(id, entries.len())
    }

    fn delete(&self, id: &str) -> Result<(), StoreError> {
        // Head first: a reader sees no set rather than one with missing parts.
        self.0.remove(id)?;
        self.sweep(id, 1)
    }
}

/// An in-process store for tests, with switchable failures.
#[derive(Default)]
pub struct Memory {
    entries: Mutex<HashMap<String, Zeroizing<String>>>,
    failures: Mutex<Failures>,
}

#[derive(Default, Clone, Copy)]
pub struct Failures {
    pub locked: bool,
    pub fail_writes: bool,
    pub unavailable: bool,
}

impl Memory {
    pub fn set_failures(&self, failures: Failures) {
        *self
            .failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = failures;
    }

    fn check(&self, writing: bool) -> Result<(), StoreError> {
        let failures = *self
            .failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if failures.unavailable {
            return Err(StoreError::Unavailable(
                "no credential store on this host".into(),
            ));
        }
        if failures.locked {
            return Err(StoreError::Locked);
        }
        if writing && failures.fail_writes {
            return Err(StoreError::Failed("write refused".into()));
        }
        Ok(())
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, Zeroizing<String>>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn is_empty(&self) -> bool {
        self.entries().is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries().len()
    }
}

impl Entries for Memory {
    fn get(&self, name: &str) -> Result<Option<Zeroizing<String>>, StoreError> {
        self.check(false)?;
        Ok(self.entries().get(name).cloned())
    }

    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        self.check(true)?;
        self.entries()
            .insert(name.to_owned(), Zeroizing::new(value.to_owned()));
        Ok(())
    }

    fn remove(&self, name: &str) -> Result<(), StoreError> {
        self.check(true)?;
        self.entries().remove(name);
        Ok(())
    }
}

impl CredentialStore for Memory {
    fn read(&self, id: &str) -> Result<Option<Secret>, StoreError> {
        self.check(false)?;
        self.entries().get(id).map(|text| decode(text)).transpose()
    }

    fn write(&self, id: &str, secret: &Secret) -> Result<(), StoreError> {
        self.check(true)?;
        let encoded = encode(secret)?;
        self.entries().insert(id.to_owned(), encoded);
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<(), StoreError> {
        self.check(true)?;
        self.entries().remove(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn secret(size: usize) -> Secret {
        Secret {
            access_token: "a".repeat(size),
            refresh_token: Some("acme-refresh".into()),
            client_secret: None,
        }
    }

    #[cfg(all(feature = "native", not(target_os = "macos")))]
    #[test]
    #[ignore = "writes only uniquely named fixture credentials to the native OS store"]
    fn native_credential_store_round_trips_replaces_and_deletes_chunks() {
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = Chunked(System(SERVICE)).delete(&self.0);
            }
        }
        let mut nonce = [0_u8; 16];
        getrandom::fill(&mut nonce).unwrap();
        let id = format!("acme-store-fixture-{:x}", u128::from_be_bytes(nonce));
        let _cleanup = Cleanup(id.clone());
        let store = Chunked(System(SERVICE));
        assert_eq!(store.read(&id).unwrap(), None);
        store.write(&id, &secret(6_000)).unwrap();
        assert_eq!(
            Chunked(System(SERVICE)).read(&id).unwrap(),
            Some(secret(6_000))
        );
        store.write(&id, &secret(10)).unwrap();
        assert_eq!(store.read(&id).unwrap(), Some(secret(10)));
        assert!(System(SERVICE).get(&part_name(&id, 1)).unwrap().is_none());
        store.delete(&id).unwrap();
        assert_eq!(store.read(&id).unwrap(), None);
        store.delete(&id).unwrap();
    }

    #[test]
    fn long_token_sets_split_into_parts_that_rejoin() {
        let encoded = encode(&secret(5_000)).unwrap();
        let entries = split(&encoded);
        assert_eq!(
            entries[0].as_str(),
            format!("{CHUNK_PREFIX}{}", entries.len() - 1)
        );
        assert!(entries.iter().all(|entry| entry.len() <= CHUNK));
        let joined: String = entries[1..].iter().map(|entry| entry.as_str()).collect();
        assert_eq!(decode(&joined).unwrap(), secret(5_000));
        assert_eq!(split(&encode(&secret(10)).unwrap()).len(), 1);
    }

    #[test]
    fn unicode_token_sets_keep_character_boundaries_and_windows_blob_limits() {
        let secret = Secret {
            access_token: "é😀".repeat(1_000),
            refresh_token: None,
            client_secret: None,
        };
        let encoded = encode(&secret).unwrap();
        let entries = split(&encoded);
        assert!(
            entries
                .iter()
                .all(|part| part.encode_utf16().count() * 2 <= 2_560)
        );
        let joined: String = entries[1..].iter().map(|part| part.as_str()).collect();
        assert_eq!(decode(&joined).unwrap(), secret);
    }

    #[test]
    fn memory_store_round_trips_and_reports_failures() {
        let store = Memory::default();
        store.write("acme", &secret(10)).unwrap();
        assert_eq!(store.read("acme").unwrap(), Some(secret(10)));
        store.set_failures(Failures {
            fail_writes: true,
            ..Failures::default()
        });
        assert!(matches!(
            store.write("acme", &secret(11)),
            Err(StoreError::Failed(_))
        ));
        assert_eq!(store.read("acme").unwrap(), Some(secret(10)));
        store.set_failures(Failures {
            locked: true,
            ..Failures::default()
        });
        assert!(matches!(store.read("acme"), Err(StoreError::Locked)));
        store.set_failures(Failures::default());
        store.delete("acme").unwrap();
        assert_eq!(store.read("acme").unwrap(), None);
    }

    #[test]
    fn memory_entries_replace_and_remove_exact_values() {
        let store = Memory::default();
        store.set("acme.password", " first\n$").unwrap();
        store.set("acme.password", " second\n$").unwrap();
        assert_eq!(
            store.get("acme.password").unwrap().as_deref().unwrap(),
            " second\n$"
        );
        store.remove("acme.password").unwrap();
        store.remove("acme.password").unwrap();
        assert!(!store.contains("acme.password").unwrap());
    }

    /// Raw entries in a map; removing `refuse` fails, as a store error would.
    #[derive(Default)]
    struct Map {
        entries: Mutex<HashMap<String, Zeroizing<String>>>,
        refuse: Mutex<Option<String>>,
        fail_set: Mutex<Option<(String, bool)>>,
    }

    impl Map {
        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = self.entries.lock().unwrap().keys().cloned().collect();
            names.sort();
            names
        }
    }

    impl Entries for Map {
        fn get(&self, name: &str) -> Result<Option<Zeroizing<String>>, StoreError> {
            Ok(self.entries.lock().unwrap().get(name).cloned())
        }

        fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
            let fault = self.fail_set.lock().unwrap().clone();
            if fault
                .as_ref()
                .is_some_and(|(target, after)| target == name && !after)
            {
                return Err(StoreError::Failed("set refused before effect".into()));
            }
            self.entries
                .lock()
                .unwrap()
                .insert(name.to_owned(), Zeroizing::new(value.to_owned()));
            if fault
                .as_ref()
                .is_some_and(|(target, after)| target == name && *after)
            {
                return Err(StoreError::Failed("set reply lost after effect".into()));
            }
            Ok(())
        }

        fn remove(&self, name: &str) -> Result<(), StoreError> {
            if self.refuse.lock().unwrap().as_deref() == Some(name) {
                return Err(StoreError::Failed("remove refused".into()));
            }
            self.entries.lock().unwrap().remove(name);
            Ok(())
        }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_shorter_token_set_leaves_no_parts_of_the_longer_one() {
        let store = Chunked(Map::default());
        store.write("acme", &secret(CHUNK * 2 + CHUNK / 2)).unwrap();
        assert_eq!(
            store.0.names(),
            names(&["acme", "acme.1", "acme.2", "acme.3"])
        );
        store.write("acme", &secret(CHUNK + CHUNK / 2)).unwrap();
        assert_eq!(store.0.names(), names(&["acme", "acme.1", "acme.2"]));
        assert_eq!(store.read("acme").unwrap(), Some(secret(CHUNK + CHUNK / 2)));
        store.write("acme", &secret(10)).unwrap();
        assert_eq!(store.0.names(), names(&["acme"]));
        assert_eq!(store.read("acme").unwrap(), Some(secret(10)));
        store.delete("acme").unwrap();
        assert_eq!(store.0.names(), names(&[]));
    }

    #[test]
    fn deleting_removes_parts_the_head_no_longer_names() {
        // A single-entry head beside parts left by an earlier, longer set.
        let store = Chunked(Map::default());
        store.write("acme", &secret(5_000)).unwrap();
        store.0.set("acme", &encode(&secret(10)).unwrap()).unwrap();
        store.delete("acme").unwrap();
        assert_eq!(store.0.names(), names(&[]));
    }

    #[test]
    fn interrupted_chunk_replacement_never_decodes_a_mixture_of_old_and_new_tokens() {
        let old = secret(5_000);
        let mut new = old.clone();
        new.access_token = "b".repeat(5_000);
        let count = split(&encode(&new).unwrap()).len();
        for index in 0..count {
            for after in [false, true] {
                let store = Chunked(Map::default());
                store.write("acme", &old).unwrap();
                *store.0.fail_set.lock().unwrap() = Some((part_name("acme", index), after));
                assert!(store.write("acme", &new).is_err());
                if let Ok(Some(actual)) = store.read("acme") {
                    assert!(
                        actual == old || actual == new,
                        "mixed token set at part {index}, after={after}"
                    );
                }
                *store.0.fail_set.lock().unwrap() = None;
                store.delete("acme").unwrap();
                assert_eq!(store.0.names(), [] as [String; 0]);
                store.write("acme", &new).unwrap();
                assert_eq!(store.read("acme").unwrap(), Some(new.clone()));
            }
        }
    }

    #[test]
    fn a_failed_removal_leaves_parts_the_next_delete_finds() {
        let store = Chunked(Map::default());
        store.write("acme", &secret(5_000)).unwrap();
        *store.0.refuse.lock().unwrap() = Some("acme.2".into());
        assert!(store.delete("acme").is_err());
        assert_eq!(store.read("acme").unwrap(), None);
        assert_eq!(store.0.names(), names(&["acme.1", "acme.2"]));
        *store.0.refuse.lock().unwrap() = None;
        store.delete("acme").unwrap();
        assert_eq!(store.0.names(), names(&[]));
    }

    #[test]
    fn debug_output_never_shows_tokens() {
        assert_eq!(format!("{:?}", secret(10)), "Secret(<redacted>)");
    }
}
