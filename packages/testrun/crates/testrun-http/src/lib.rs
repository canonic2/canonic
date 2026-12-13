//! Bounded host HTTP contexts, requests, response evidence and transport ownership.
pub use canonic_testrun_foundation::{artifacts, hex, pagination, tls};
pub use canonic_testrun_native as native;
pub mod browser;
#[cfg(test)]
#[allow(
    dead_code,
    reason = "Each capability uses a subset of the shared HTTP peer fixtures"
)]
#[path = "../tests/fixtures/browser_http.rs"]
mod http_fixtures;
