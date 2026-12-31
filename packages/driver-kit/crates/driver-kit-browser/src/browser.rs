//! Supervise Chrome and Playwright sessions behind one named connection API.
pub use canonic_driver_kit_browser_cdp::browser::cdp;
pub use canonic_driver_kit_browser_playwright::browser::session;
pub use canonic_driver_kit_browser_runtime::browser::{
    DRIVER_VERSION, activity, audits, authentication, automation_debugger, clipboard, clock,
    connection, contract, credentials, debugging, developer_tools, diagnostic_arguments,
    diagnostics, directory, dispatcher, driver, evaluation, events, evidence, extensions, frames,
    framework, heap, http, input, keyboard, lifecycle, network, objects, page, performance,
    preparation, preview, profiling, pwa, recording, schema, settings, storage, surface, tracing,
    transfer, transport, webmcp_debug,
};
use canonic_driver_kit_browser_runtime::browser::{attachment, processes, profiles};
#[cfg(feature = "acceptance-browser-public")]
#[doc(hidden)]
pub use preparation::checkpoint_artifacts;

pub mod api {
    //! Shared verb dispatch for callers composing mobile and browser tools.
    pub use canonic_driver_kit_browser_runtime::browser::api::*;
    pub use canonic_driver_kit_device_tools::catalog::validate_mobile;
}
mod owned;
pub mod runtime;

#[cfg(all(test, feature = "acceptance-browser-lifecycle"))]
mod journeys_native;
#[cfg(all(test, feature = "acceptance-browser-lifecycle"))]
use canonic_driver_kit_browser_runtime::browser::{routing, socket_routes, values};
