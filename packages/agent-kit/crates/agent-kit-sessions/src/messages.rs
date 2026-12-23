//! Strict Messages request subset, bounded provider replies and native turn conversion.
//! The caller chooses the model, output ceiling and transport.
mod encode;
mod request;
mod response;
pub use encode::Reply;
pub use request::{prepare_model, prepare_value};
pub use response::{Decoder, MAX_BODY, SAFE_ERROR};
use serde::Deserialize;

pub const PATH: &str = "/v1/messages";
pub const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";
pub const VERSION: &str = "2023-06-01";

/// Validated request and the client's requested response format.
pub struct Prepared {
    pub json: Vec<u8>,
    /// The validated output limit requested for this turn.
    pub max_tokens: u32,
    pub streaming: bool,
    pub thinking_block_binding: bool,
}

/// Counts returned by the provider. A missing count is distinct from zero.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct Usage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
}

impl Usage {
    pub(super) fn observe(&mut self, usage: &serde_json::Value) {
        // Deltas report cumulative counts. An omitted field preserves the previous value.
        let count = |name: &str, prior| usage[name].as_u64().or(prior);
        self.input = count("input_tokens", self.input);
        self.output = count("output_tokens", self.output);
        self.cache_read = count("cache_read_input_tokens", self.cache_read);
        self.cache_write = count("cache_creation_input_tokens", self.cache_write);
    }
}

impl Prepared {
    /// Response media type for the chosen delivery mode.
    #[must_use]
    pub const fn media_type(&self) -> &'static str {
        if self.streaming {
            "text/event-stream"
        } else {
            "application/json"
        }
    }
}
