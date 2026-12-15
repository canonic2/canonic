//! Execution ownership and native effects without workspace registry authority.
//! Hub admits requests and persists returned state before carrying out effects.
//! Graph state and native observations share frozen execution inputs.
pub mod graph;
pub mod process;
