//! Checkouts: the ordinary Git and optional Gate providers, revised checkout
//! preparation attempts and copied checkout paths.
pub(crate) mod base;
pub(crate) mod copy;
pub(crate) mod gate;
pub(crate) mod git;
pub(crate) mod hooks;
pub(crate) mod preparation;
