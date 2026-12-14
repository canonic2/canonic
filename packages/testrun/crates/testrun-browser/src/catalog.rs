//! Browser shared verb schemas assembled without the product catalog.
use serde_json::Value;
#[cfg(test)]
pub fn tools() -> Vec<Value> {
    catalog().to_vec()
}
pub fn tool_named(name: &str) -> Option<&'static Value> {
    catalog().iter().find(|tool| tool["name"] == name)
}
fn catalog() -> &'static [Value] {
    static CATALOG: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(|| {
        let mut tools = canonic_testrun_foundation::catalog::managed::tools();
        canonic_testrun_foundation::catalog::held_targets(&mut tools);
        crate::browser::api::extend(&mut tools);
        canonic_testrun_foundation::catalog::declare_pages(&mut tools);
        tools
    });
    &CATALOG
}
