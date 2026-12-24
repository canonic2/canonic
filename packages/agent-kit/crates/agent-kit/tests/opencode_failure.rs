#![cfg(feature = "opencode")]

use canonic_agent_kit::opencode::api::session::failure::{
    Cause, Diagnostic, Origin, Provider, Trace, retry_after_ms,
};
use serde_json::json;

#[test]
fn raw_retry_headers_distinguish_zero_invalid_delays_and_http_dates() {
    let now = 784_111_775_100;
    let future = "Sun, 06 Nov 1994 08:49:37 GMT";
    for (millis, delay, expected) in [
        (Some(" -1 "), Some("1.0001"), Some(1001)),
        (Some("0"), Some("60"), Some(0)),
        (Some("NaN"), Some(future), Some(1900)),
        (Some("Infinity"), Some(" .01 "), Some(10)),
        (Some("2.3"), Some("5"), Some(3)),
        (None, Some("-5"), None),
        (Some("-12"), None, None),
        (None, Some("bad date"), None),
    ] {
        assert_eq!(retry_after_ms(millis, delay, now), expected);
    }
    assert_eq!(retry_after_ms(None, Some(future), now + 3000), Some(0));
    let mut error = json!({"_tag":"RateLimit","message":"limited","retryAfterMs":0,
        "http":{"status":429,"headers":{"retry-after-ms":"-1","retry-after":"60"}}});
    let hint = |reason: &serde_json::Value| {
        Provider::resolve_at(reason, now)
            .unwrap()
            .diagnostic
            .retry_after_ms
    };
    assert_eq!(hint(&error), Some(60_000));
    error["http"]["headers"] = json!({"retry-after":"-5"});
    assert_eq!(hint(&error), None);
    error["http"]["headers"] = json!({});
    assert_eq!(hint(&error), Some(0));
}

#[test]
fn a_machine_failure_wins_through_file_platform_and_process_wrappers() {
    let message = "delivery unconfirmed";
    let machine = Cause::Machine(message);
    let process = Cause::Process {
        message: "process",
        source: Some(&machine),
    };
    let platform = Cause::Platform {
        message: "transport",
        source: Some(&process),
    };
    let file = Cause::File {
        message: "write failed",
        source: Some(&platform),
    };
    let failure = Diagnostic::tool("file", Some(&file));
    assert_eq!(failure.category, "tool.execution");
    assert_eq!(failure.message, message);
    let local = Cause::File {
        message: "missing parent",
        source: None,
    };
    assert_eq!(
        Diagnostic::tool("write", Some(&local)).message,
        "write: missing parent"
    );
    let empty = Cause::File {
        message: "",
        source: None,
    };
    assert_eq!(
        Diagnostic::tool("write", Some(&empty))
            .with_note("review")
            .message,
        "review\n\nwrite"
    );
}

#[test]
fn resolving_private_details_does_not_publish_them() {
    let original = json!({"_tag":"RateLimit","http":{"status":429},"retryAfterMs":10,
        "message":"private text","body":"private body"});
    let provider = Provider::resolve(&original).unwrap();
    let wrapped = Diagnostic::tool("call", Some(&Cause::Resolved(&provider.diagnostic)));
    assert_eq!(wrapped.message, "private text");
    assert_eq!(wrapped.body.as_deref(), Some("private body"));
    assert_eq!(
        wrapped.render("busy", None),
        json!({"type":"provider.rate-limit","message":"busy","status":429,"retryAfterMs":10})
    );
    let empty = Diagnostic::new(Origin::Permission, "");
    let fallback = Diagnostic::tool("call", Some(&Cause::Resolved(&empty)));
    assert_eq!(fallback.message, "call");
    assert_eq!(fallback.category, "tool.execution");
    assert!(Trace::classify(&json!({"_tag":"Incomplete","finish":{"reason":"future"}})).is_none());
}

#[test]
fn provider_context_separates_subscription_budget_and_request_errors() {
    let category = |body: &str, status: u16| {
        let error =
            json!({"_tag":"Authentication","http":{"status":status},"message":"auth","body":body});
        Provider::resolve(&error)
            .expect("authentication")
            .diagnostic
            .category
    };
    let valid = r#"{"metadata":{"workspace":"wrk_team","reason":"paused"}}"#;
    assert_eq!(category(valid, 403), "provider.go-access");
    assert_eq!(category(valid, 401), "provider.auth");
    assert_eq!(
        category(
            r#"{"metadata":{"workspace":"other","reason":"paused"}}"#,
            403
        ),
        "provider.auth"
    );
    assert_eq!(
        category(
            r#"{"metadata":{"workspace":"org_a","reason":"other"}}"#,
            403
        ),
        "provider.auth"
    );
    for (finish, expected) in [
        ("length", "output-limit"),
        ("content-filter", "provider.content-filter"),
        ("error", "provider.unknown"),
        ("tool-calls", "provider.invalid-output"),
    ] {
        let route =
            Trace::classify(&json!({"_tag":"Incomplete","finish":{"reason":finish}})).unwrap();
        assert_eq!(route.category, expected);
    }
}
