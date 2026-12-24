//! Minimal routing fixtures for service clients. Use the catalog example
//! against a trusted server schema for full request and response constraints.
use serde_json::{Value, json};

pub(super) type Route = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    bool,
    u16,
);

pub(super) fn schema(routes: &[Route]) -> Value {
    let mut root = json!({"paths":{"/location":{"get":{"operationId":"location.get"}}}});
    for &(id, method, path, query, body, status) in routes {
        let mut params = Vec::new();
        for segment in path.split('/') {
            if let Some(key) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                params.push(
                    json!({"name":key,"in":"path","required":true,"schema":{"type":"string"}}),
                );
            }
        }
        for name in query.split_whitespace() {
            let kind = if name == "location" {
                "object"
            } else {
                "string"
            };
            params.push(json!({"name":name,"in":"query","schema":{"type":kind}}));
        }
        let reply = if status == 204 {
            json!({})
        } else {
            json!({"content":{"application/json":{"schema":{}}}})
        };
        let mut item =
            json!({"operationId":id,"parameters":params,"responses":{(status.to_string()):reply}});
        if body {
            item["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{"type":"object"}}}});
        }
        root["paths"][path][method] = item;
    }
    root
}
