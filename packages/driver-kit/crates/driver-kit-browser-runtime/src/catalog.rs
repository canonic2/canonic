//! Standalone browser schemas. Composition with device tools happens at the host boundary.
use serde_json::Value;

pub fn tools() -> &'static [Value] {
    static TOOLS: std::sync::LazyLock<Vec<Value>> =
        std::sync::LazyLock::new(crate::browser::api::browser_tools);
    &TOOLS
}

pub fn tool_named(name: &str) -> Option<&'static Value> {
    tools().iter().find(|tool| tool["name"] == name)
}
