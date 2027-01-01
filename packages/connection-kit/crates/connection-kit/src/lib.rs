//! Host-owned accounts, scoped requests, OAuth and native credential storage.
//!
//! A host chooses the account and grants specific operations for each local
//! alias. A caller can then supply the alias, operation and input data. Only
//! the trusted transport receives the credential.

mod account;
#[cfg(feature = "providers")]
pub mod credentials;
#[cfg(feature = "providers")]
pub mod providers;
mod request;

pub use account::{Access, Account, Authentication, Connections, Error, Method, Operation};
pub use canonic_connection_kit_oauth as oauth;
pub use canonic_connection_kit_store as store;
pub use request::{Grant, Response};
