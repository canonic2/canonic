//! Raw OS credential values and shared access to provider tokens.

use super::Result;
#[cfg(feature = "native")]
use super::error;
use super::{Resolver, Settings, id};
use serde::{Deserialize, Serialize};
use std::time::Instant;
use zeroize::Zeroizing;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Keychain {
    entry: String,
}

impl Settings for Keychain {
    const ID: &'static str = "keychain";
    const AUTHENTICATION: &'static [&'static str] = &["os_credential_store"];
}

impl Resolver for Keychain {
    fn resolve(&self, host: &dyn super::Host, _: Instant) -> Result<String> {
        token(host, &self.entry).map(|value| value.to_string())
    }
}

pub(super) fn token(host: &dyn super::Host, name: &str) -> Result<Zeroizing<String>> {
    id(name)?;
    host.keychain(name)
}

/// Read a single plain text entry in the caller's native service namespace.
/// # Errors
/// An absent, locked, malformed or inaccessible entry.
#[cfg(feature = "native")]
pub fn system_password(service: &str, name: &str) -> Result<Zeroizing<String>> {
    id(name)?;
    #[cfg(target_os = "macos")]
    {
        use security_framework::item::{ItemClass, ItemSearchOptions, SearchResult};
        let mut search = ItemSearchOptions::new();
        let items = search
            .class(ItemClass::generic_password())
            .service(service)
            .account(name)
            .load_data(true)
            .skip_authenticated_items(true)
            .search()
            .map_err(|cause| match cause.code() {
                -25308 => error("secret_store_locked", "unlock Keychain and grant the application access to the entry"),
                -25300 => error("secret_sign_in_required", "verify the entry exists, unlock Keychain, and grant the application access in Keychain Access"),
                _ => error("secret_provider_unavailable", "OS credential store is unavailable"),
            })?;
        let Some(SearchResult::Data(bytes)) = items.into_iter().next() else {
            return Err(error(
                "secret_provider_unavailable",
                "Keychain returned no usable password",
            ));
        };
        let bytes = Zeroizing::new(bytes);
        std::str::from_utf8(&bytes)
            .map(|value| Zeroizing::new(value.to_owned()))
            .map_err(|_| {
                error(
                    "secret_provider_unavailable",
                    "Keychain password is not UTF-8",
                )
            })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let entry = keyring::Entry::new(service, name).map_err(|cause| store_error(&cause))?;
        read_password(&entry)
    }
}

#[cfg(all(feature = "native", any(not(target_os = "macos"), test)))]
fn read_password(entry: &keyring::Entry) -> Result<Zeroizing<String>> {
    entry
        .get_password()
        .map(Zeroizing::new)
        .map_err(|cause| store_error(&cause))
}

#[cfg(all(feature = "native", any(not(target_os = "macos"), test)))]
fn store_error(cause: &keyring::Error) -> super::Error {
    match cause {
        keyring::Error::NoEntry => error(
            "secret_sign_in_required",
            "required entry is missing from the OS credential store",
        ),
        keyring::Error::NoStorageAccess(_) => {
            error("secret_store_locked", "unlock the OS credential store")
        }
        _ => error(
            "secret_provider_unavailable",
            "OS credential store is unavailable",
        ),
    }
}

#[cfg(all(test, feature = "native"))]
#[test]
fn keychain_reads_raw_values_and_classifies_missing_entries() {
    let entry =
        keyring::Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
    assert_eq!(
        read_password(&entry).expect_err("expected refusal").code,
        "secret_sign_in_required"
    );
    entry.set_password(" fixture\n$").expect("fixture");
    assert_eq!(
        read_password(&entry).expect("fixture").as_str(),
        " fixture\n$"
    );
}
