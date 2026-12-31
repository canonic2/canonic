//! Native request parameters shared by the socket, relay and account client.
use serde_json::{Value, json};

pub const READ: &str = "thread/read";
pub const TURNS: &str = "thread/turns/list";
pub const ARCHIVE: &str = "thread/archive";

#[must_use]
pub fn target(thread: &str) -> Value {
    json!({"threadId":thread})
}

#[must_use]
pub fn read(thread: &str, include_turns: bool) -> Value {
    json!({"threadId":thread,"includeTurns":include_turns})
}

#[must_use]
pub fn turns(thread: &str, limit: usize, view: &str) -> Value {
    json!({"threadId":thread,"limit":limit,"sortDirection":"desc","itemsView":view})
}
