//! Schema-shaped Codex metadata establishes exact steering and lookup IDs.

use super::*;

fn host(replies: Vec<Value>) -> CodexHost {
    CodexHost {
        rpc: super::super::proxy::test_proxy(replies.into_iter().map(Ok).collect()),
        home: "/tmp".into(),
        user_agent: "fixture".into(),
        service: "acme".into(),
    }
}

#[test]
fn archive_uses_one_explicit_request_and_does_not_require_relay_features() {
    let mut host = host(vec![json!({"id":1,"result":{}})]);
    let reply = host
        .request(Request::Archive {
            thread_id: "selected".into(),
        })
        .unwrap();
    assert!(matches!(reply, Reply::Archived));
}

#[test]
fn active_and_waiting_inspection_reads_the_exact_current_turn() {
    for (flags, expected) in [
        (json!([]), Status::Working),
        (json!(["waitingOnApproval"]), Status::WaitingApproval),
        (json!(["waitingOnUserInput"]), Status::WaitingUser),
    ] {
        let mut host = host(vec![
            json!({"id":1,"result":{"thread":{"id":"thread","cwd":"/tmp","status":{"type":"active","activeFlags":flags}}}}),
            json!({"id":2,"result":{"data":[{"id":"active-turn","status":"inProgress","items":[],"itemsView":"notLoaded"}],"nextCursor":null}}),
        ]);
        let Reply::Observation(proof) = host
            .request(Request::Inspect {
                thread_id: "thread".into(),
            })
            .unwrap()
        else {
            panic!("observation");
        };
        assert_eq!(proof.status, expected);
        assert_eq!(proof.turn_id.as_deref(), Some("active-turn"));
    }
}

#[test]
fn idle_or_completed_turn_metadata_never_supplies_a_steering_id() {
    for status in ["idle", "active"] {
        let mut replies = vec![
            json!({"id":1,"result":{"thread":{"id":"thread","cwd":"/tmp","status":{"type":status}}}}),
        ];
        if status == "active" {
            replies.push(json!({"id":2,"result":{"data":[{"id":"old-turn","status":"completed","items":[]}]}}));
        }
        let mut host = host(replies);
        let Reply::Observation(proof) = host
            .request(Request::Inspect {
                thread_id: "thread".into(),
            })
            .unwrap()
        else {
            panic!("observation");
        };
        assert_eq!(proof.turn_id, None);
    }
}

#[test]
fn receipt_lookup_requires_the_saved_turn_id_and_keeps_bounded_absence_uncertain() {
    for id in ["saved-turn", "another-turn"] {
        let mut host = host(vec![
            json!({"id":1,"result":{"data":[{"id":id,"status":"completed","items":[],"itemsView":"notLoaded"}],"nextCursor":"older"}}),
        ]);
        let Reply::TurnFound {
            thread_id,
            turn_id,
            found,
        } = host
            .request(Request::LookupTurn {
                thread_id: "thread".into(),
                turn_id: "saved-turn".into(),
            })
            .unwrap()
        else {
            panic!("lookup");
        };
        assert_eq!(thread_id, "thread");
        assert_eq!(turn_id, "saved-turn");
        assert_eq!(found, id == "saved-turn");
    }
}
