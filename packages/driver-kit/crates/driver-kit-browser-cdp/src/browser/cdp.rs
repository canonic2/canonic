//! Native CDP transport, resource indexing and retained private Chrome lifetimes.
//!
//! This layer upgrades an admitted stream, validates an exact selected build and
//! tracks owned context/target/frame/world identity independently of Playwright.
//! The session supervisor binds private preparation to shared CLI/MCP ownership.

pub use canonic_driver_kit_browser_wire::browser::cdp::bootstrap;
pub use canonic_driver_kit_browser_wire::browser::cdp::connection;
pub use canonic_driver_kit_browser_wire::browser::cdp::events;
mod process;
pub use canonic_driver_kit_browser_wire::browser::cdp::react_native;
pub use canonic_driver_kit_browser_wire::browser::cdp::resources;
pub use canonic_driver_kit_browser_wire::browser::cdp::schema;
pub use react_native::PROBE as REACT_NATIVE_PROBE;
pub mod session;
pub use canonic_driver_kit_browser_wire::browser::cdp::wire;

pub use bootstrap::{Bootstrap, Identity};
pub use connection::{Connection, Dispatch, Error, Lane, Loss, SettledReply, Status};
pub use events::{Event, EventItem, Events, GapScope};
pub use resources::{Index, Kind, ResourceError, Route};
pub use schema::Error as SchemaError;
pub use wire::RemoteError;
pub fn react_native_endpoint(endpoint: &str) -> bool {
    react_native::endpoint(endpoint)
}

pub use canonic_driver_kit_browser_wire::browser::cdp::{
    CONTROL_RESERVE, MAX_COMMAND_BYTES, MAX_CRITICAL_EVENTS, MAX_EVENT_BYTES, MAX_EVENTS,
    MAX_EVENTS_BYTES, MAX_MESSAGE_BYTES, MAX_PENDING, MAX_RETAINED_BYTES, MAX_RETIRED_CALLS,
};
