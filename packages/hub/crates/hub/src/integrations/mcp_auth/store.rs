//! Select the account store for the manager or its isolated test fixture.
#[cfg(test)]
pub(crate) use canonic_connection_kit::store::Failures;
#[cfg(test)]
pub(crate) use canonic_connection_kit::store::Memory;
#[cfg(all(test, target_os = "macos"))]
pub(super) use canonic_connection_kit::store::native_macos;
pub(crate) use canonic_connection_kit::store::{CredentialStore, Secret, StoreError};
use std::sync::Arc;

#[cfg(debug_assertions)]
mod fixture;

const SERVICE: &str = "canonic-hub-mcp-auth";

pub(crate) fn select(kind: Option<&str>) -> Arc<dyn CredentialStore> {
    if cfg!(debug_assertions) && kind == Some("memory") {
        return Arc::new(canonic_connection_kit::store::Memory::default());
    }
    #[cfg(debug_assertions)]
    if let Some(nonce) = kind.and_then(|kind| kind.strip_prefix("fixture:")) {
        return Arc::new(fixture::Store {
            nonce: nonce.into(),
        });
    }
    canonic_connection_kit::store::system(SERVICE)
}
