//! Bounded host HTTP contexts, requests, response evidence and transport ownership.
pub use canonic_driver_kit_host::{artifacts, hex, pagination, tls};
pub mod browser;
pub use browser::http::{Contexts, Fetch, Options, Reply};
#[cfg(test)]
#[allow(
    dead_code,
    reason = "Each capability uses a subset of the shared HTTP peer fixtures"
)]
#[path = "../tests/fixtures/browser_http.rs"]
mod http_fixtures;
