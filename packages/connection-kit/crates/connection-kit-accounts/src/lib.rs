//! Bind named accounts and authorize HTTP and MCP operations at dispatch.

mod account;
mod api;
pub use api::{Api, ApiRequest};
mod request;

pub use account::{Access, Account, Authentication, Connections, Error, Method, Operation};
pub use request::{Grant, Response};
