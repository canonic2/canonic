//! Checkouts: the ordinary Git and optional Gate providers, revised checkout
//! preparation attempts and copied checkout paths.
//! Manager transactions, hooks and recovery stay here; native effects belong
//! to `canonic_hub_checkout`.
pub(crate) mod base;
pub(crate) use canonic_hub_checkout::{copy, gate, git};
pub(crate) mod copy_coordination;
mod gate_coordination;
mod git_coordination;
pub(crate) mod hooks;
pub(crate) mod preparation;
pub(crate) mod reference;
