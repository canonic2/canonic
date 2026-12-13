//! Shared pinned driver messages for owned in-memory fixtures.
use serde_json::{Value, json};
pub fn creates() -> Vec<Value> {
    let mut messages = Vec::new();
    for name in ["chromium", "firefox", "webkit"] {
        messages.push(created(
            name,
            "BrowserType",
            json!({"name":name,"executablePath":"/private/acme/browser"}),
        ));
    }
    messages.push(created("android", "Android", json!({})));
    messages.push(created("electron", "Electron", json!({})));
    messages.push(created(
        "playwright",
        "Playwright",
        json!({
            "chromium":{"guid":"chromium"},"firefox":{"guid":"firefox"},"webkit":{"guid":"webkit"},
            "android":{"guid":"android"},"electron":{"guid":"electron"}
        }),
    ));
    messages
}
pub fn created(guid: &str, kind: &str, initializer: Value) -> Value {
    json!({"guid":"","method":"__create__","params":{"guid":guid,"type":kind,"initializer":initializer}})
}
pub fn method_error(id: impl serde::Serialize) -> Value {
    json!({"id":id,"error":{"error":{"name":"Error","message":"Acme fixture refusal"}},"log":[]})
}
