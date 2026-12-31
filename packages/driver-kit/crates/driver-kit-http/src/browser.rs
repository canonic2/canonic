//! HTTP protocol data and transport below browser session orchestration.
pub mod artifacts;
mod context_proxy;
pub mod diagnostics;
pub mod har;
pub mod http;
pub mod network;
pub mod routing;
#[cfg(test)]
#[path = "../tests/fixtures/browser_http_socks.rs"]
mod socks_fixture;
pub mod storage;
pub use canonic_driver_kit_browser_wire::browser::{DRIVER_VERSION, objects, schema};
pub mod session {
    pub use canonic_driver_kit_browser_wire::browser::error::Error;
}
pub mod contract {
    pub use super::context_proxy::ContextProxy;
    pub use canonic_driver_kit_host::browser_reference::Reference;
}
