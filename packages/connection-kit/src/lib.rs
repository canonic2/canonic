//! Host-owned accounts, scoped requests, OAuth and native credential storage.
//!
//! A host chooses the account and grants specific operations for each local
//! alias. A caller can then supply the alias, operation and input data. Only
//! the trusted transport receives the credential.

mod account;
pub mod oauth;
mod request;
pub mod store;

pub use account::{Access, Account, Authentication, Connections, Error, Method, Operation};
pub use request::{Grant, Response};
