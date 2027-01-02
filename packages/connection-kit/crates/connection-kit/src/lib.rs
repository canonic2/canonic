//! Host-owned accounts, scoped requests, OAuth and native credential storage.
//!
//! A host chooses the account and grants specific operations for each local
//! alias. A caller can then supply the alias, operation and input data. Only
//! the trusted transport receives the credential.

pub use canonic_connection_kit_accounts::{
    Access, Account, Authentication, Connections, Error, Grant, Method, Operation, Response,
};
#[cfg(feature = "providers")]
pub use canonic_connection_kit_credentials as credentials;
pub use canonic_connection_kit_oauth as oauth;
#[cfg(feature = "providers")]
pub use canonic_connection_kit_providers as providers;
#[cfg(feature = "setup")]
pub use canonic_connection_kit_setup as setup;
pub use canonic_connection_kit_store as store;
