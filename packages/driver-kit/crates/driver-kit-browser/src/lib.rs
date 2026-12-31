//! Browser engines, sessions and owned browser capabilities. Product catalog/manager composition stays above this crate.
pub use canonic_driver_kit_control::control;
pub use canonic_driver_kit_host::process;
pub use canonic_driver_kit_host::{artifacts, error, hex, lease, pagination, schema, tls};
pub use canonic_driver_kit_media::media;
pub use canonic_driver_kit_native as native;
pub mod browser;
mod catalog;
#[cfg(test)]
#[allow(
    dead_code,
    reason = "Each capability uses a subset of the shared HTTP peer fixtures"
)]
#[path = "../tests/fixtures/browser_http.rs"]
mod http_fixtures;
