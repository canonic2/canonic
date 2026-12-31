//! Shared private storage-state input bounds and cookie selectors.
pub const MAX_BYTES: usize = 1024 * 1024;
mod files;
pub use files::read_private;
pub mod cookies {
    use serde_json::{Value, json};
    /// The pinned `cookies(urls)` selector, shared with HTTP contexts.
    pub fn urls_schema() -> Value {
        json!({"anyOf":[{"type":"string","maxLength":4096},{"type":"array","maxItems":128,"items":{"type":"string","maxLength":4096}}]})
    }
}
