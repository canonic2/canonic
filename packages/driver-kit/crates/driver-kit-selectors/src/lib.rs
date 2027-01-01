//! Shared element descriptions and their frame-scoped locators.
#![forbid(unsafe_code)]
pub mod browser_reference;
pub mod element;
pub mod locator;
mod selector;

pub use element::{Element, Selector};
pub use locator::Locator;
