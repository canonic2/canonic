//! Reconciliation against native Codex rollout shapes, including delayed
//! snapshots, resumed counters and new request IDs.
use canonic_agent_kit::usage::{
    Agent, Normalized,
    codex::{Error, Ledger, Request},
};
use serde_json::{Value, json};

fn counts(input: u64, output: u64) -> Value {
    json!({"input_tokens":input,"output_tokens":output})
}

fn record(amount: &Value) -> Value {
    json!({"type":"token_usage_record","payload":{"usage":amount}})
}

fn snapshot(total: &Value, last: &Value) -> Value {
    json!({"type":"event_msg","payload":{"type":"token_count","info":{
        "total_token_usage":total,"last_token_usage":last
    }}})
}

fn measured(batch: &[Request<&str>]) -> u64 {
    batch
        .iter()
        .map(|item| Normalized::from_raw(Agent::CODEX, item.tokens).total)
        .sum()
}

#[test]
fn an_interrupted_request_keeps_its_timestamp_and_model_through_an_unchanged_total() {
    let mut ledger = Ledger::new(4);
    let initial = snapshot(&counts(110, 10), &counts(110, 10));
    let start = ledger.observe(&initial, 10, "original").unwrap();
    let first = record(&counts(150, 10));
    assert!(ledger.observe(&first, 20, "original").unwrap().is_empty());
    let context = json!({"type":"turn_context"});
    let empty = json!({"type":"event_msg","payload":{"type":"token_count","info":{}}});
    for row in [&context, &empty, &initial] {
        assert!(ledger.observe(row, 30, "resumed").unwrap().is_empty());
    }
    assert_eq!(ledger.pending(), 1);
    ledger
        .observe(&record(&counts(200, 30)), 40, "resumed")
        .unwrap();
    let later = snapshot(&counts(460, 50), &counts(200, 30));
    let confirmed = ledger.observe(&later, 50, "other").unwrap();
    assert_eq!(measured(&start) + measured(&confirmed), 510);
    assert_eq!(
        confirmed
            .iter()
            .map(|r| (r.key, r.at_ms))
            .collect::<Vec<_>>(),
        [("original", 20), ("resumed", 40)]
    );
    assert_eq!(ledger.pending(), 0);
    assert_eq!(ledger.omitted(), 0);
    assert!(ledger.observe(&later, 60, "other").unwrap().is_empty());
}

#[test]
fn replay_of_the_first_snapshot_does_not_consume_a_later_request() {
    let mut ledger = Ledger::new(3);
    let initial = snapshot(&counts(50, 5), &counts(50, 5));
    ledger.observe(&initial, 1, "one").unwrap();
    ledger
        .observe(&snapshot(&counts(100, 10), &counts(50, 5)), 2, "two")
        .unwrap();
    ledger.observe(&record(&counts(20, 7)), 3, "three").unwrap();
    assert!(ledger.observe(&initial, 1, "duplicate").unwrap().is_empty());
    let next = snapshot(&counts(120, 17), &counts(20, 7));
    let batch = ledger.observe(&next, 4, "late").unwrap();
    assert_eq!(batch[0].key, "three");
    assert_eq!(measured(&batch), 27);
    assert_eq!(
        measured(&ledger.observe(&initial, 5, "restart").unwrap()),
        55
    );
}

#[test]
fn identified_records_confirm_earlier_spending_and_suppress_context_snapshots() {
    let mut ledger = Ledger::new(2);
    let mut request = record(&counts(100, 25));
    request["payload"]["response_id"] = json!("first");
    ledger
        .observe(&record(&counts(10, 1)), 1, "interrupted")
        .unwrap();
    assert_eq!(
        measured(&ledger.observe(&request, 2, "current").unwrap()),
        136
    );
    let context = snapshot(&counts(100, 25), &counts(100, 25));
    assert!(ledger.observe(&context, 3, "current").unwrap().is_empty());
    assert!(ledger.observe(&request, 4, "current").unwrap().is_empty());
    request["payload"]["usage"] = counts(201, 8);
    assert_eq!(
        ledger.observe(&request, 5, "changed").unwrap_err(),
        Error::Invalid
    );
    request["payload"]["response_id"] = json!("another");
    assert_eq!(
        measured(&ledger.observe(&request, 6, "current").unwrap()),
        209
    );
    assert_eq!(
        ledger
            .observe(&record(&counts(2, 2)), 7, "overflow")
            .unwrap_err(),
        Error::Limit
    );
}

#[test]
fn mixed_cache_and_reasoning_require_an_exact_bridge() {
    let mut ledger = Ledger::new(2);
    let mut cost = counts(20, 3);
    cost["cached_input_tokens"] = json!(15);
    cost["reasoning_output_tokens"] = json!(2);
    let initial = snapshot(&cost, &cost);
    ledger.observe(&initial, 1, "one").unwrap();
    ledger.observe(&record(&cost), 2, "two").unwrap();
    let mut total = counts(40, 6);
    total["cached_input_tokens"] = json!(29);
    total["reasoning_output_tokens"] = json!(4);
    let gap = snapshot(&total, &cost);
    assert_eq!(ledger.observe(&gap, 3, "three").unwrap_err(), Error::Gap);
    assert_eq!(ledger.pending(), 0);
    assert_eq!(ledger.omitted(), 1);
    assert!(ledger.observe(&gap, 4, "repeat").unwrap().is_empty());
}

#[test]
fn invalid_data_and_capacity_refusals_keep_prior_evidence() {
    let mut ledger = Ledger::new(1);
    ledger.observe(&record(&counts(13, 1)), 1, "first").unwrap();
    for bad in [
        counts(u64::MAX, 1),
        json!({"input_tokens":1,"output_tokens":1,"cached_input_tokens":2}),
        json!({"input_tokens":1,"output_tokens":1,"reasoning_output_tokens":2}),
        json!({"input_tokens":1,"output_tokens":1,"total_tokens":7}),
    ] {
        assert_eq!(
            ledger.observe(&record(&bad), 2, "bad").unwrap_err(),
            Error::Invalid
        );
    }
    assert_eq!(
        ledger
            .observe(&record(&counts(1, 1)), 3, "more")
            .unwrap_err(),
        Error::Limit
    );
    let confirmation = snapshot(&counts(13, 1), &counts(13, 1));
    assert_eq!(
        ledger.observe(&confirmation, 4, "other").unwrap()[0].key,
        "first"
    );
}

#[test]
fn compaction_and_legacy_records_cannot_bill_context_or_a_duplicate() {
    let mut ledger = Ledger::new(1);
    let marker = snapshot(
        &counts(0, 0),
        &json!({"input_tokens":0,"output_tokens":0,"total_tokens":5000}),
    );
    let old = snapshot(&Value::Null, &counts(40, 5));
    assert!(ledger.observe(&marker, 1, "context").unwrap().is_empty());
    assert_eq!(measured(&ledger.observe(&old, 2, "two").unwrap()), 45);
    assert!(ledger.observe(&old, 3, "duplicate").unwrap().is_empty());
    let copy = snapshot(&counts(40, 5), &counts(40, 5));
    assert!(ledger.observe(&copy, 4, "duplicate").unwrap().is_empty());
}
