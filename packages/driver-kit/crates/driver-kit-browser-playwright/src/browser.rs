//! Supervised Playwright sessions for Firefox and WebKit.
use canonic_driver_kit_browser_runtime::browser::*;
pub mod session;
#[cfg(test)]
#[path = "../tests/fixtures/browser_http_socks.rs"]
pub mod socks_fixture;
