//! Local control service composition; endpoint ownership, transport and QA workflows stay separate.
use canonic_driver_kit_host::endpoint;
mod reads;
mod requests;
mod server;
use canonic_driver_kit_host::local as transport;

pub(super) use server::serve;
pub(crate) use server::serve_with_owner;
pub(crate) use transport::{read, request, write};

#[cfg(test)]
mod tests;
