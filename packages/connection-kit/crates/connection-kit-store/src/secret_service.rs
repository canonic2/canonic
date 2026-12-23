//! Keyring-compatible entries without an unbounded interactive unlock prompt.
use super::{Entries, HashMap, StoreError, System, Zeroizing};
use dbus_secret_service::{Collection, EncryptionType, Error, Item, SecretService};

fn error(error: Error) -> StoreError {
    match error {
        Error::Locked | Error::Prompt => StoreError::Locked,
        Error::Dbus(ref cause) if cause.name() == Some("org.freedesktop.Secret.Error.IsLocked") => {
            StoreError::Locked
        }
        Error::Unavailable | Error::NoResult => {
            StoreError::Unavailable("no usable Secret Service collection in this session".into())
        }
        other => StoreError::Failed(other.to_string()),
    }
}

fn connect() -> Result<SecretService, StoreError> {
    // Zero prevents unlock/create/delete prompts from appearing or waiting for
    // a desktop response. Ordinary D-Bus calls retain the library's timeout.
    SecretService::connect_with_max_prompt_timeout(EncryptionType::Dh, 0).map_err(error)
}

fn collection(service: &SecretService) -> Result<Collection<'_>, StoreError> {
    let collection = service.get_default_collection().map_err(error)?;
    if collection.is_locked().map_err(error)? {
        return Err(StoreError::Locked);
    }
    Ok(collection)
}

fn item<'a>(
    service: &'a SecretService,
    namespace: &str,
    name: &str,
) -> Result<Option<Item<'a>>, StoreError> {
    let search = service
        .search_items(HashMap::from([
            ("service", namespace),
            ("username", name),
            ("target", "default"),
        ]))
        .map_err(error)?;
    let count = search.unlocked.len() + search.locked.len();
    if count > 1 {
        return Err(StoreError::Failed("ambiguous credential entries".into()));
    }
    if !search.locked.is_empty() {
        return Err(StoreError::Locked);
    }
    if let Some(item) = search.unlocked.into_iter().next() {
        return Ok(Some(item));
    }
    // Match keyring's legacy fallback only in the default collection. Older
    // credentials without a target attribute remain readable without migration.
    let default = collection(service)?;
    let mut legacy = default
        .search_items(HashMap::from([("service", namespace), ("username", name)]))
        .map_err(error)?;
    if legacy.len() > 1 {
        return Err(StoreError::Failed(
            "ambiguous legacy credential entries".into(),
        ));
    }
    if legacy
        .first()
        .is_some_and(|item| item.is_locked().unwrap_or(true))
    {
        return Err(StoreError::Locked);
    }
    Ok(legacy
        .pop()
        .map(|item| Item::new(service, item.path.clone())))
}

impl Entries for System {
    fn get(&self, name: &str) -> Result<Option<Zeroizing<String>>, StoreError> {
        let service = connect()?;
        let Some(item) = item(&service, self.0, name)? else {
            return Ok(None);
        };
        let bytes = Zeroizing::new(item.get_secret().map_err(error)?);
        std::str::from_utf8(&bytes)
            .map(|text| Some(Zeroizing::new(text.to_owned())))
            .map_err(|_| StoreError::Failed("unreadable stored token set".into()))
    }
    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        let service = connect()?;
        if let Some(item) = item(&service, self.0, name)? {
            return item
                .set_secret(value.as_bytes(), "text/plain")
                .map_err(error);
        }
        let credential = keyring::secret_service::SsCredential::new_with_target(None, self.0, name)
            .map_err(|_| StoreError::Failed("invalid credential name".into()))?;
        collection(&service)?
            .create_item(
                &credential.label,
                credential
                    .attributes
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect(),
                value.as_bytes(),
                true,
                "text/plain",
            )
            .map_err(error)?;
        Ok(())
    }
    fn remove(&self, name: &str) -> Result<(), StoreError> {
        let service = connect()?;
        if let Some(item) = item(&service, self.0, name)? {
            item.delete().map_err(error)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::SERVICE;
    use super::*;

    #[test]
    #[ignore = "requires the fixture-owned private Secret Service"]
    fn native_secret_service_keeps_keyring_entry_compatibility() {
        struct Cleanup(keyring::Entry);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = self.0.delete_credential();
            }
        }
        assert_eq!(
            std::env::var("CONNECTION_KIT_TEST_OWNED_SECRET_SERVICE").as_deref(),
            Ok("1")
        );
        let control = std::path::PathBuf::from(std::env::var_os("GNOME_KEYRING_CONTROL").unwrap());
        assert!(
            control
                .parent()
                .unwrap()
                .join(".connection-kit-native-provider")
                .is_file()
        );
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).unwrap();
        let name = format!("fixture-{:x}", u128::from_be_bytes(nonce));
        let old = keyring::Entry::new(SERVICE, &name).unwrap();
        let cleanup = Cleanup(old);
        cleanup.0.set_password("fixture-old-value").unwrap();
        assert_eq!(
            System(SERVICE)
                .get(&name)
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("fixture-old-value")
        );
        System(SERVICE).set(&name, "fixture-new-value").unwrap();
        assert_eq!(cleanup.0.get_password().unwrap(), "fixture-new-value");
        System(SERVICE).remove(&name).unwrap();
        assert!(matches!(
            cleanup.0.get_password(),
            Err(keyring::Error::NoEntry)
        ));
    }
}
