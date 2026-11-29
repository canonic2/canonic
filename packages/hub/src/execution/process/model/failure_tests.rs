//! Timeout classification and compatibility with retained journal records.

use super::*;
use serde_json::json;

#[test]
fn timeout_classification_preserves_retained_records_without_matching_names() {
    let mut run: Run = serde_json::from_value(json!({
        "id":"node","workspace_id":"workspace","operation_id":"operation","manager_id":"manager",
        "plan_path":"/tmp/acme/plan.json","plan_digest":"plan","inputs_digest":"inputs",
        "environment_digest":"environment","environment_keys":[],"state":"stopped",
        "stop_requested":false,"services":{"timeout-check":{"phase":"failed","guard":null,"report":null}},
        "failure":null,"cleanup_errors":[],"storage":null
    }))
    .unwrap();
    for (message, expected) in [
        ("timeout-check: job_failed", None),
        ("timeout-check: job_timeout", Some(FailureCode::JobTimeout)),
        ("other: job_timeout", None),
        ("timeout-check: job_timeout extra", None),
    ] {
        run.failure = Some(message.into());
        assert_eq!(run.failure_code(), expected, "{message}");
    }
    assert!(
        serde_json::to_value(&run)
            .unwrap()
            .get("failure_code")
            .is_none()
    );
    run.failure_code = Some(FailureCode::JobTimeout);
    run.failure = Some("diagnostic text".into());
    assert_eq!(run.failure_code(), Some(FailureCode::JobTimeout));
}
