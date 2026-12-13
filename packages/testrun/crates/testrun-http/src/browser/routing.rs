//! Bounded shared HTTP request changes and ordered header fields.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
mod overrides;
pub use overrides::Overrides;
pub const MAX_INLINE_BODY: usize = 65536;
pub fn headers_schema() -> Value {
    json!({"type":"array","maxItems":64,"default":[],"items":{"type":"object","properties":{"name":{"type":"string","minLength":1,"maxLength":256},"value":{"type":"string","maxLength":8192}},"required":["name","value"],"additionalProperties":false}})
}
/// The pinned WebKit delegate accepts a header dictionary. Combine fields
/// before that lossy conversion; Set-Cookie uses its upstream newline convention.
pub fn dictionary_headers(headers: Vec<Header>) -> Vec<Header> {
    let mut result: Vec<Header> = Vec::new();
    let mut positions = std::collections::BTreeMap::new();
    for header in headers {
        if let Some(index) = positions.get(&header.name).copied() {
            let previous: &mut Header = &mut result[index];
            previous.value.push_str(if header.name == "set-cookie" {
                "\n"
            } else {
                ", "
            });
            previous.value.push_str(&header.value);
        } else {
            positions.insert(header.name.clone(), result.len());
            result.push(header);
        }
    }
    result
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub name: String,
    pub value: String,
}
