//! Native request parameters shared by the socket, relay and account client.
use serde_json::{Value, json};

pub(crate) const READ: &str = "thread/read";
pub(crate) const TURNS: &str = "thread/turns/list";
pub(crate) const ARCHIVE: &str = "thread/archive";

pub(crate) fn target(thread: &str) -> Value {
    json!({"threadId":thread})
}

pub(crate) fn read(thread: &str, include_turns: bool) -> Value {
    json!({"threadId":thread,"includeTurns":include_turns})
}

pub(crate) fn turns(thread: &str, limit: usize, view: &str) -> Value {
    json!({"threadId":thread,"limit":limit,"sortDirection":"desc","itemsView":view})
}
