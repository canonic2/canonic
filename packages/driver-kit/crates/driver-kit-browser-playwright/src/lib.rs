//! Supervised Playwright sessions for Firefox and WebKit.
#[cfg(test)]
use canonic_driver_kit_browser_runtime::http_fixtures;
pub use canonic_driver_kit_browser_runtime::{
    artifacts, control, error, hex, lease, media, pagination, process, schema, tls,
};
pub mod browser;
