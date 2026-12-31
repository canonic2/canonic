//! Portable browser request, page and input contracts, independent of runtime engines.
#![forbid(unsafe_code)]
use canonic_driver_kit_selectors::{browser_reference, locator};

pub mod browser;
pub mod input;
pub mod page;
