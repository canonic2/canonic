//! Bind named accounts and authorize HTTP and MCP operations at dispatch.

mod account;
mod request;

pub use account::{Access, Account, Authentication, Connections, Error, Method, Operation};
pub use request::{Grant, Response};
