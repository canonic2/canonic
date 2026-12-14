//! Browser engines, sessions and owned browser capabilities. Product catalog/manager composition stays above this crate.
pub use canonic_testrun_control::control;
pub use canonic_testrun_foundation::{artifacts, error, hex, lease, pagination, schema, tls};
pub use canonic_testrun_host::process;
pub use canonic_testrun_media::media;
pub use canonic_testrun_native as native;
pub mod browser;
mod catalog;
#[cfg(test)]
#[allow(
    dead_code,
    reason = "Each capability uses a subset of the shared HTTP peer fixtures"
)]
#[path = "../../testrun-http/tests/fixtures/browser_http.rs"]
mod http_fixtures;
