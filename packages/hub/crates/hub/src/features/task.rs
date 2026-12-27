//! Canonical workspace intent and progress; runtime ownership stays with workspaces.

pub(crate) mod api;
pub(crate) mod filter;
mod graph;
pub(crate) mod import;
pub(crate) mod initial;
pub(crate) mod model;
mod mutation;
pub(crate) mod presentation;
mod preview;
mod query;
mod records;
pub(crate) mod storage;
mod transitions;
mod validation;

#[cfg(test)]
pub(crate) use crate::features::task::mutation::RETAINED_MESSAGES;
#[cfg(unix)]
pub(crate) use crate::features::task::mutation::request_digest;
pub(crate) use crate::features::task::mutation::{
    apply, apply_agent, apply_plugin, digest, external,
};
pub(crate) use crate::features::task::query::exchange;
pub(crate) use crate::features::task::query::{read, summary};
pub(crate) use crate::features::task::records::MESSAGE_TEXT_BYTES;

/// Steps in depth-first sibling order.
pub(crate) fn ordered_steps(doc: &model::Document) -> impl Iterator<Item = &model::Step> {
    graph::ordered(doc).into_iter().map(|id| &doc.steps[&id])
}

pub(crate) mod coordination;
#[cfg(test)]
mod tests;
