//! Bounded offline diagnostic decoding, projection and comparison.
use crate::error::Result;
use serde_json::Value;
pub mod assertions;
pub mod dart;
pub mod decode;
pub mod frameworks;
pub mod investigation;
pub mod memory;
pub mod model;
pub mod native_trace;
pub mod network_data;
pub mod observability;
pub mod performance;
pub mod query;
pub mod reproduction;
pub mod runtime_checks;
pub mod scenario;
pub mod services;
pub mod state;
pub mod test_results;
pub fn apple_json(bytes: &[u8]) -> Result<Value> {
    decode::bounded_json(bytes, model::MAX_RAW)
}
/// Largest VM Service reply a Dart capture receives. The collector reduces large replies
/// before retaining them: a small Debug Flutter app's allocation profile was about 5 MB
/// (782,000 tokens) and one second of its CPU samples about 17 MB.
pub const MAX_VM_REPLY: usize = 32 * 1024 * 1024;
/// One VM Service reply within [`MAX_VM_REPLY`], with a proportional token budget.
pub fn vm_service_json(bytes: &[u8]) -> Result<Value> {
    decode::bounded_json_tokens(bytes, MAX_VM_REPLY, 8_000_000)
}
