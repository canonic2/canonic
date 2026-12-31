use super::{Diagnostic, Value};

/// Identify the structured Anthropic contract and tier spending caps
/// in a bounded provider error body. Do not infer quota from free text.
#[must_use]
pub fn spend_limit(body: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    let error = &value["error"];
    [
        &error["details"]["error_code"],
        &error["code"],
        &error["type"],
        &value["code"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .any(|code| {
        code.eq_ignore_ascii_case("contract_spend_limit_reached")
            || code.eq_ignore_ascii_case("enforced_spend_limit_reached")
    })
}

/// Legacy event and span fields, before account-specific remapping.
#[derive(Clone, Copy, serde::Serialize)]
pub struct Trace {
    pub tag: &'static str,
    pub kind: &'static str,
    #[serde(rename = "type")]
    pub category: &'static str,
}

pub struct Provider {
    pub trace: Trace,
    pub diagnostic: Diagnostic,
}

impl Trace {
    /// Classify a private SDK reason. Unknown tags retain no implicit
    /// retry or routing behavior.
    #[must_use]
    pub fn classify(reason: &Value) -> Option<Self> {
        let invalid = "provider.invalid-request";
        let output = "provider.invalid-output";
        let transport = "provider.transport";
        let (tag, kind, category) = match reason["_tag"].as_str()? {
            "RateLimit" | "Provider" if reason["body"].as_str().is_some_and(spend_limit) => {
                ("QuotaExceeded", "quota-exceeded", "provider.quota")
            }
            "RateLimit" => ("RateLimit", "rate-limit", "provider.rate-limit"),
            "QuotaExceeded" => ("QuotaExceeded", "quota-exceeded", "provider.quota"),
            "ContextOverflow" => ("InvalidRequest", "context-overflow", invalid),
            "PayloadTooLarge" => ("InvalidRequest", "payload-too-large", invalid),
            "MediaLimit" => ("InvalidRequest", "media-limit", invalid),
            "InvalidReasoning" => ("InvalidRequest", "invalid-reasoning", invalid),
            "InvalidRequest" => ("InvalidRequest", "invalid-request", invalid),
            "Authentication" => ("Authentication", "auth", "provider.auth"),
            "ContentFilter" => ("ContentPolicy", "content-filter", "provider.content-filter"),
            "Provider" => match reason["problem"].as_str()? {
                "internal" => ("ProviderInternal", "provider", "provider.internal"),
                "unknown" => ("UnknownProvider", "provider", "provider.unknown"),
                "incomplete-stream" => ("InvalidProviderOutput", "provider", output),
                _ => return None,
            },
            "InvalidOutput" => ("InvalidProviderOutput", "invalid-output", output),
            "Timeout" if reason["scope"] == "poll" => ("Timeout", "timeout", "provider.timeout"),
            "Timeout" => ("Transport", "timeout", transport),
            "Network" => ("Transport", "network", transport),
            "Unsupported" => (
                "UnsupportedOperation",
                "unsupported",
                "provider.unsupported-operation",
            ),
            "ProviderConfiguration" => {
                ("ProviderConfiguration", "provider-configuration", "unknown")
            }
            "Incomplete" => {
                let category = match reason["finish"]["reason"].as_str()? {
                    "length" => "output-limit",
                    "content-filter" => "provider.content-filter",
                    "error" => "provider.unknown",
                    "stop" | "unknown" | "tool-calls" => output,
                    _ => return None,
                };
                ("Incomplete", "incomplete", category)
            }
            "JobIncomplete" => ("JobIncomplete", "job-incomplete", invalid),
            _ => return None,
        };
        Some(Self {
            tag,
            kind,
            category,
        })
    }
}

fn access(body: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    let meta = &value["metadata"];
    matches!(
        meta["reason"].as_str(),
        Some("none" | "paused" | "lapsed" | "upcoming" | "ended")
    ) && meta["workspace"].as_str().is_some_and(|id| {
        id.split_once('_').is_some_and(|(prefix, key)| {
            matches!(prefix, "org" | "wrk")
                && !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
    })
}

fn model_budget(value: &Value) -> bool {
    match value {
        Value::Array(rows) => rows.iter().any(model_budget),
        Value::Object(fields) => {
            fields.get("coverage").is_some_and(|s| s == "models")
                || fields.values().any(model_budget)
        }
        _ => false,
    }
}

fn category(trace: Trace, status: Option<u16>, body: &str) -> &'static str {
    if body.contains("subscription_sharing_usage_limit_exceeded") {
        return "provider.chatgpt-limit";
    }
    if body.contains("subscription_sharing_workplace_individual_usage_limit_exceeded") {
        return "provider.chatgpt-workspace-limit";
    }
    if trace.kind == "auth" && status == Some(403) && access(body) {
        return "provider.go-access";
    }
    if trace.kind == "quota-exceeded" {
        if body.contains("FreeLimitGoActiveError") {
            return "provider.go-active";
        }
        if body.contains("FreeUsageLimitError") {
            return "provider.free-limit";
        }
        if body.contains("BudgetLimitError") {
            if serde_json::from_str(body).as_ref().is_ok_and(model_budget) {
                return "provider.model-budget-limit";
            }
            return "provider.budget-limit";
        }
        if body.contains("GoUsageLimitError") {
            return "provider.go-limit";
        }
    }
    trace.category
}

impl Provider {
    /// Supply a bounded, native AI error reason. The body is untrusted.
    /// Use classification only for presentation. Always decide whether
    /// to disclose it or retry an operation in the host.
    #[must_use]
    pub fn resolve(reason: &Value) -> Option<Self> {
        let trace = Trace::classify(reason)?;
        let status = reason["http"]["status"]
            .as_u64()
            .filter(|code| (100..=599).contains(code))
            .and_then(|n| n.try_into().ok());
        let body = reason["body"].as_str();
        let diagnostic = Diagnostic {
            category: category(trace, status, body.unwrap_or_default()),
            message: reason["message"].as_str()?.to_owned(),
            retry_after_ms: reason["retryAfterMs"].as_u64(),
            status,
            body: body.map(str::to_owned),
        };
        Some(Self { trace, diagnostic })
    }
}
