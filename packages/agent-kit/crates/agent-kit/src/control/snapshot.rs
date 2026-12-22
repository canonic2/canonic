//! Read-only interactive Codex evidence. The native proxy selects its profile's
//! existing control socket; no thread is started, resumed or subscribed here.

use super::{Error, Proxy, Result};
use crate::usage::Tokens;
fn model_id(value: Option<&str>) -> Option<String> {
    value
        .filter(|s| crate::usage::model_label(s))
        .map(str::to_owned)
}
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub struct Snapshot {
    pub cwd: PathBuf,
    pub tokens: Tokens,
    pub model: Option<String>,
    pub items: Vec<Value>,
    pub by_model: BTreeMap<String, Tokens>,
    pub producer: Option<String>,
}

/// Read the selected thread and optionally its recent history.
///
/// # Errors
/// Returns an error if the app-server cannot supply a matching thread snapshot.
pub fn observe(session: &str, history: bool, client: &str, version: &str) -> Result<Snapshot> {
    let mut command = Command::new("codex");
    command.args(["app-server", "proxy"]);
    let mut rpc = Proxy::spawn_probe(&mut command)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let initialized = rpc.call_probe(
        "initialize",
        json!({"clientInfo":{"name":client,"version":version}}),
        deadline,
        &|| false,
    )?;
    if !initialized["codexHome"]
        .as_str()
        .is_some_and(|home| Path::new(home).is_absolute())
    {
        return Err(unverified());
    }
    // Requests are safe after initialize; this notification does not attach a thread.
    rpc.notify_probe("initialized", json!({}), deadline, &|| false)?;
    let mut call = |method, params| rpc.call_probe(method, params, deadline, &|| false);
    let thread = call(
        "thread/read",
        json!({"threadId":session,"includeTurns":false}),
    )?;
    let cwd = directory(&thread, session)?;
    let usage = call("account/usage/read", json!({"threadId":session})).unwrap_or_default();
    let groups = usage_groups(&usage, session);
    let (tokens, model) = counters(groups);
    let mut by_model = BTreeMap::new();
    if let Some(groups) = groups {
        let mut grouped = BTreeMap::<String, Vec<&Value>>::new();
        for group in groups {
            if let Some(model) = model_id(group["model"].as_str()) {
                grouped.entry(model).or_default().push(group);
            }
        }
        for (model, groups) in grouped {
            by_model.insert(model, sum_tokens(&groups.into_iter()));
        }
    }
    let items = history
        .then(|| {
            call(
                "thread/items/list",
                json!({"threadId":session,"limit":32,"sortDirection":"desc"}),
            )
        })
        .and_then(Result::ok)
        .and_then(|items| {
            items["data"]
                .as_array()
                .filter(|rows| rows.len() <= 32)
                .cloned()
        })
        .unwrap_or_default();
    Ok(Snapshot {
        cwd,
        tokens,
        model,
        items,
        by_model,
        producer: initialized["userAgent"]
            .as_str()
            .and_then(|label| label.split_whitespace().next())
            .and_then(|label| model_id(Some(label))),
    })
}

fn directory(value: &Value, expected: &str) -> Result<PathBuf> {
    let thread = &value["thread"];
    if thread["id"].as_str() != Some(expected) {
        return Err(unverified());
    }
    thread["cwd"]
        .as_str()
        .map(PathBuf::from)
        .filter(|cwd| cwd.is_absolute())
        .ok_or_else(unverified)
}

fn usage_groups<'a>(value: &'a Value, expected: &str) -> Option<&'a [Value]> {
    let usage = &value["threadUsage"];
    usage["groups"]
        .as_array()
        .filter(|groups| {
            usage["threadId"].as_str() == Some(expected) && (1..=128).contains(&groups.len())
        })
        .map(Vec::as_slice)
}

fn sum_tokens<'a>(groups: &(impl Iterator<Item = &'a Value> + Clone)) -> Tokens {
    let sum = |field| {
        groups.clone().try_fold(0u64, |total, group| {
            total.checked_add(group[field].as_u64()?)
        })
    };
    Tokens {
        input: sum("inputTokens"),
        output: sum("outputTokens"),
        cache_read_input: sum("cachedInputTokens"),
        ..Tokens::default()
    }
}

fn counters(groups: Option<&[Value]>) -> (Tokens, Option<String>) {
    let Some(groups) = groups else {
        return (Tokens::default(), None);
    };
    let tokens = sum_tokens(&groups.iter());
    let first = model_id(groups[0]["model"].as_str());
    let model = first.filter(|model| {
        groups
            .iter()
            .all(|group| group["model"].as_str() == Some(model))
    });
    (tokens, model)
}

fn unverified() -> Error {
    Error::new(
        "trace_native_identity",
        "Codex omitted matching thread identity or workspace evidence",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_usage_is_thread_bound_partial_and_never_invents_missing_counters() {
        let usage = json!({"threadUsage":{"threadId":"thread","groups":[{"model":"codex-model","inputTokens":8,"cachedInputTokens":2,"outputTokens":3},{"model":"codex-model","inputTokens":4,"cachedInputTokens":1,"outputTokens":5}]}});
        let (tokens, model) = counters(usage_groups(&usage, "thread"));
        assert_eq!(tokens.input, Some(12));
        assert_eq!(tokens.output, Some(8));
        assert_eq!(tokens.cache_read_input, Some(3));
        assert_eq!(tokens.reasoning_output, None);
        assert_eq!(model.as_deref(), Some("codex-model"));
        assert_eq!(counters(usage_groups(&usage, "other")).0, Tokens::default());
        let mut missing = usage.clone();
        missing["threadUsage"]["groups"][0]["inputTokens"] = Value::Null;
        assert_eq!(counters(usage_groups(&missing, "thread")).0.input, None);
        missing["threadUsage"]["groups"][1]["model"] = json!("another-model");
        assert_eq!(counters(usage_groups(&missing, "thread")).1, None);
        assert!(directory(&json!({"thread":{"id":"other","cwd":"/tmp"}}), "thread").is_err());
    }
}
