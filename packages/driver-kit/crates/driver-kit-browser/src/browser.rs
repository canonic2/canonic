//! Browser contracts and supervised native Chrome and Firefox/WebKit lifetimes.
//!
//! Library sessions receive trusted owner incarnations from composition. These
//! Preparation acquires private pinned dependencies, and the public surface
//! composes library sessions inside the shared CLI/MCP named-session owner.
//! Native Chrome owns its CDP connection and process independently of Playwright;
//! its public scope includes lifecycle, navigation and document-scoped reads.

pub mod activity;
pub mod api;
use canonic_driver_kit_http::browser::artifacts;
mod attachment;
#[cfg(feature = "acceptance-browser-public")]
#[doc(hidden)]
pub use preparation::checkpoint_artifacts;
pub mod audits;
pub mod authentication;
pub use canonic_driver_kit_browser_wire::browser::automation_debugger;
mod base_url;
mod bindings;
mod capture;
pub mod cdp;
mod client_certificate_tunnel;
pub mod clock;
pub use canonic_driver_kit_browser_wire::browser::connection;
mod context_proxy;
pub mod contract;
pub mod credentials;
pub mod debugging;
pub mod developer_tools;
mod devices;
pub mod diagnostic_arguments;
pub mod diagnostics;
pub mod directory;
pub use canonic_driver_kit_browser_wire::browser::dispatcher;
pub mod driver;
pub mod evaluation;
pub use canonic_driver_kit_browser_wire::browser::events;
pub mod evidence;
pub mod extensions;
pub use canonic_driver_kit_browser_wire::browser::frames;
pub mod framework;
mod har;
pub mod heap;
pub use canonic_driver_kit_http::browser::http;
mod http_adapter;
pub mod input;
mod investigation;
mod journal;
#[cfg(all(test, feature = "acceptance-browser-lifecycle"))]
mod journeys_native;
pub mod keyboard;
pub mod lifecycle;
pub mod network;
pub use canonic_driver_kit_browser_wire::browser::objects;
mod owned;
pub mod page;
pub mod performance;
pub mod preparation;
pub mod preview;
mod processes;
mod profiles;
pub mod profiling;
pub mod pwa;
mod reading;
pub mod recording;
mod routing;
pub mod runtime;
pub use canonic_driver_kit_browser_wire::browser::schema;
mod scripts;
pub mod session;
pub mod settings;
mod socket_routes;
#[cfg(test)]
#[path = "../tests/fixtures/browser_http_socks.rs"]
pub mod socks_fixture;
pub mod storage;
pub mod surface;
pub mod tracing;
pub mod transfer;
pub use canonic_driver_kit_browser_wire::browser::transport;
mod values;
pub mod webmcp_debug;

/// Integration baseline for the unchanged Playwright driver, not a release bundle.
pub use canonic_driver_kit_browser_wire::browser::DRIVER_VERSION;
pub mod clipboard;
