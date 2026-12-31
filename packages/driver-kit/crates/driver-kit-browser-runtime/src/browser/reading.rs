//! Shared browser-side selector/ARIA adapter; Rust owns routing and byte bounds.
use super::{
    page::{Action, Condition, Locator},
    session::Error,
};
use serde_json::{Value, json};

pub const INITIALIZATION: &str = concat!(
    include_str!("reading/native-timing.js"),
    "\n",
    include_str!("reading/messages.js")
);
pub const GEOMETRY: &str = include_str!("reading/geometry.js");
pub const CONTENT: &str = include_str!("reading/content.js");
pub const EVALUATION: &str = include_str!("reading/evaluation.js");
pub const STORAGE: &str = include_str!("reading/storage.js");

#[cfg(feature = "acceptance-browser-lifecycle")]
pub const SECURE_FIXTURE: &str = include_str!("../../tests/fixtures/browser/secure-aria.html");

pub fn selector(browser: &str) -> String {
    format!(
        "(() => {{return {} ||= (()=>{{const module={{exports:{{}}}};\n{}\nreturn ({}) (module.exports.InjectedScript(),generateAriaTree,ariaNodeElement,renderAriaTreeAsJSON,renderAriaSnapshotAsYaml,{},{},{});}})();}})()",
        CACHED_SELECTOR,
        include_str!("reading/selector.js"),
        include_str!("reading/factory.js"),
        serde_json::json!(browser),
        serde_json::json!(REFERENCES),
        serde_json::json!(canonic_driver_kit_core::locator::ELEMENT_ENGINE)
    )
}

pub const CACHED_SELECTOR: &str = "globalThis[Symbol.for('canonic.testrun.selector.v3')]";

pub fn aria_reader(browser: &str) -> String {
    format!(
        "(element, options) => {{const injected={};const text=injected.testrunAriaSnapshot(element);return JSON.stringify(({})(text,options.maxBytes));}}",
        selector(browser),
        ARIA_BOUND
    )
}

pub const ARIA_BOUND: &str = include_str!("reading/truncate.js");
pub const REFERENCES: &str = include_str!("reading/references.js");
pub const DOM: &str = include_str!("reading/dom.js");

pub fn with_narrowing_hint(mut result: serde_json::Value) -> serde_json::Value {
    if result["narrowingRequired"] == true {
        result["hint"] = serde_json::json!(
            "Retry page_read with a locator such as {\"kind\":\"role\",\"role\":\"main\"}. Choose a smaller section if needed. For article text, use read: readable."
        );
    }
    result
}

/// Record only match evidence from successfully observed documents.
#[derive(Default)]
pub struct LocatorProgress(Option<bool>);

impl LocatorProgress {
    pub fn observe(&mut self, result: &serde_json::Value) {
        if let Some(count) = result["matchCount"].as_u64() {
            self.0 = Some(self.0 == Some(true) || count != 0);
        }
    }

    pub fn timeout(&self, mut error: super::session::Error) -> super::session::Error {
        if error.code == "CONDITION_TIMEOUT"
            && let Some(matched) = self.0
        {
            let partial = error.partial.get_or_insert_with(|| serde_json::json!({}));
            partial["locatorMatched"] = serde_json::Value::Bool(matched);
            if !matched {
                partial["hint"] = serde_json::json!(
                    "No element matched the locator during the wait. Check the locator and frame with page_read using read: count."
                );
            }
        }
        error
    }
}

/// How long a failed operation may spend finding out why its locator failed.
pub const EXPLANATION_TIME: std::time::Duration = std::time::Duration::from_secs(1);

/// The fields that describe how a locator matched, in any failure.
pub const LOCATOR_EVIDENCE: [&str; 6] = [
    "locatorMatched",
    "matchCount",
    "scopeMatchCount",
    "matches",
    "candidates",
    "hint",
];

/// Whether a locator can be the cause of `error`, which nothing explains yet.
pub fn locator_failed(error: &Error) -> bool {
    error
        .partial
        .as_ref()
        .is_none_or(|partial| partial.get("matchCount").is_none())
        && matches!(
            cause(error),
            "AMBIGUOUS_LOCATOR" | "ELEMENT_NOT_FOUND" | "CONDITION_TIMEOUT"
        )
}

/// The query that explains why `locator` failed.
pub fn explanation(locator: &Locator, action: Option<&Action>) -> Option<Value> {
    let (nearby, wanted) = locator.nearby().unzip();
    // The page needs the kind of input, never the text to enter.
    let action = action.map(|action| {
        let action = match action {
            Action::AtSource { action, .. } => action,
            action => action,
        };
        json!({"kind":json!(action)["kind"]})
    });
    Some(json!({
        "read":"explain","selector":locator.selector().ok()?,"scope":locator.scope(),
        "nearby":nearby,"wanted":wanted,"action":action
    }))
}

/// The code of the call that failed, which compound input keeps as evidence.
fn cause(error: &Error) -> &str {
    error
        .partial
        .as_ref()
        .and_then(|partial| partial["cause"].as_str())
        .unwrap_or(error.code)
}

/// Adds what the page reported about the locator to its failure, unless the
/// page changed since and no longer shows what failed.
pub fn explained(mut error: Error, details: Value) -> Error {
    let Some(count) = details["matchCount"].as_u64() else {
        return error;
    };
    let consistent = match cause(&error) {
        "AMBIGUOUS_LOCATOR" => count > 1,
        "CONDITION_TIMEOUT" => true,
        _ => count == 0,
    };
    if consistent
        && let Value::Object(details) = details
        && let Some(partial) = error
            .partial
            .get_or_insert_with(|| json!({}))
            .as_object_mut()
    {
        // The hint of an earlier observation may not fit this one.
        partial.remove("hint");
        partial.extend(details);
    }
    error
}

/// Marks a locator failure that ended an action before it sent any input. The
/// transport evidence of a timed-out readiness read would suggest otherwise.
pub fn before_input(mut error: Error) -> Error {
    if matches!(
        error.code,
        "AMBIGUOUS_LOCATOR" | "ELEMENT_NOT_FOUND" | "CONDITION_TIMEOUT"
    ) && let Some(partial) = error
        .partial
        .get_or_insert_with(|| json!({}))
        .as_object_mut()
    {
        partial.remove("backendFailure");
        partial.insert("dispatchCompleted".into(), json!(false));
        partial.insert("replayed".into(), json!(false));
    }
    error
}

/// The locator to explain when a wait failed. URL conditions describe the page,
/// an unmet count is not a locator to narrow, and a wait for an element to go
/// away has no missing element to find.
pub fn waited_locator<'a>(
    locator: Option<&'a Locator>,
    condition: &Condition,
    error: &Error,
) -> Option<&'a Locator> {
    locator.filter(|_| match condition {
        Condition::Count { .. } | Condition::Url { .. } | Condition::UrlMatch { .. } => false,
        Condition::Hidden {} | Condition::Detached {} => error.code == "AMBIGUOUS_LOCATOR",
        _ => true,
    })
}

pub fn query_function(browser: &str) -> String {
    query_with_selector(&selector(browser))
}

pub fn query_with_selector(injected: &str) -> String {
    format!(
        "options=>{{const injected={injected};return ({}) (injected,{},options,{},{},{});}}",
        include_str!("reading/query.js"),
        DOM,
        ARIA_BOUND,
        include_str!("reading/geometry.js"),
        include_str!("reading/explain.js")
    )
}
