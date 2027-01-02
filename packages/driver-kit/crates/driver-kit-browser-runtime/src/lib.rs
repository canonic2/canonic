//! Shared browser lifecycle, request handling and engine capabilities.
pub use canonic_driver_kit_control::control;
pub use canonic_driver_kit_core::motion;
pub use canonic_driver_kit_host::process;
pub use canonic_driver_kit_host::{artifacts, error, hex, lease, pagination, schema, tls};
pub use canonic_driver_kit_media::media;
pub use canonic_driver_kit_native as native;
pub mod browser;

#[cfg(any(test, feature = "http-fixtures"))]
#[path = "../tests/fixtures/browser_http.rs"]
#[doc(hidden)]
pub mod http_fixtures;
