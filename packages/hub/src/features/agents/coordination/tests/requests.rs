//! Capability preflight, status-sensitive sends and exact receipt reconciliation.

use super::*;

#[test]
fn unsupported_effects_refuse_before_starting_a_thread() {
    for capability in ["start", "turn_start", "inspect"] {
        let fixture = Fixture::new();
        let mut peer = Peer::new(&fixture.workspace);
        peer.info.capabilities.get_mut(capability).unwrap().status = "unsupported";
        let error = fixture
            .engine
            .agent_run(
                &fixture.workspace,
                "agent_start",
                &fixture.start(true),
                "codex",
                &mut peer,
            )
            .unwrap_err();
        assert_eq!(error.code, "agent_capability");
        assert_eq!(peer.requests, Vec::<&str>::new());
        assert!(fixture.document().agent_operations.is_empty());
        assert!(fixture.document().agents.is_empty());
    }
}

#[test]
fn messages_require_turn_start_for_idle_and_turn_message_for_working_or_waiting_turns() {
    for status in [
        Status::Idle,
        Status::Working,
        Status::WaitingUser,
        Status::WaitingApproval,
    ] {
        for (supported, exact) in [(true, true), (false, true), (true, false)] {
            let fixture = Fixture::new();
            let mut peer = Peer::new(&fixture.workspace);
            fixture.run("agent_start", &fixture.start(false), &mut peer);
            peer.requests.clear();
            peer.status = status;
            // An idle thread's historical turn must never become steering input.
            peer.active_turn = exact.then(|| "active-turn".into());
            let (required, other) = if status.active() {
                ("turn_message", "turn_start")
            } else {
                ("turn_start", "turn_message")
            };
            peer.info.capabilities.get_mut(other).unwrap().status = "unsupported";
            if !supported {
                peer.info.capabilities.get_mut(required).unwrap().status = "unsupported";
            }
            let result = fixture.engine.agent_run(
                &fixture.workspace,
                "agent_message",
                &fixture.message(),
                "codex",
                &mut peer,
            );
            if !supported {
                // Neither turn capability: refused before anything is recorded.
                assert_eq!(result.unwrap_err().code, "agent_capability");
                assert_eq!(peer.requests, Vec::<&str>::new());
                continue;
            }
            let result = settled(result);
            if !status.active() || exact {
                assert_eq!(result["operation"]["phase"], "succeeded");
                let delivery = if status.active() {
                    "steered"
                } else {
                    "started"
                };
                assert_eq!(result["operation"]["delivery"], delivery);
                assert_eq!(result["outcome"], delivery);
                assert_eq!(
                    peer.sent_turn.as_deref(),
                    status.active().then_some("active-turn")
                );
                assert_eq!(peer.requests, ["inspect", "send"]);
            } else {
                assert_eq!(result["operation"]["phase"], "failed");
                assert_eq!(result["error"], "agent_busy");
                assert_eq!(peer.requests, ["inspect"]);
            }
        }
    }
}

#[test]
fn reconciliation_verifies_saved_receipts_and_cancels_only_unsent_followups() {
    for (prompt, fail_turn) in [(false, false), (true, false), (true, true)] {
        let fixture = Fixture::new();
        let mut peer = Peer::new(&fixture.workspace);
        if fail_turn {
            let engine = Arc::clone(&fixture.engine);
            peer.on_send = Some(Box::new(move || {
                *lock(&engine.crash).unwrap() = Some("agent_receipt_error_once".into());
            }));
        } else {
            *lock(&fixture.engine.crash).unwrap() = Some("agent_receipt_error_once".into());
        }
        let result = fixture.run("agent_start", &fixture.start(prompt), &mut peer);
        assert_eq!(result["operation"]["phase"], "outcome_unknown");
        let operation = result["operation"]["id"].as_str().unwrap();
        peer.requests.clear();
        if fail_turn {
            peer.lookup_found = false;
            let unknown = fixture
                .engine
                .reconcile_with_backend(&fixture.workspace, operation, &mut peer)
                .unwrap();
            assert_eq!(unknown["reconciled"], false);
            assert_eq!(unknown["operation"]["phase"], "outcome_unknown");
            peer.lookup_found = true;
            peer.requests.clear();
        }
        let revision = fixture.document().revision;
        let settled = fixture
            .engine
            .reconcile_with_backend(&fixture.workspace, operation, &mut peer)
            .unwrap();
        assert_eq!(settled["reconciled"], true);
        assert_eq!(
            settled["operation"]["phase"],
            if prompt && !fail_turn {
                "cancelled"
            } else {
                "succeeded"
            }
        );
        assert_eq!(settled["operation"]["thread_id"], "exact-thread");
        assert_eq!(
            peer.requests,
            if fail_turn {
                vec!["inspect", "lookup"]
            } else {
                vec!["inspect"]
            }
        );
        let doc = fixture.document();
        assert_eq!(
            doc.revision, revision,
            "reconciliation never revises the task"
        );
        let agent = settled["operation"]["agent_id"].as_str().unwrap();
        assert_eq!(doc.agents[agent].verification, Verification::Verified);
        assert_eq!(doc.agents[agent].state, State::Active);
        assert!(state::blocked(&doc, agent).is_none());
    }
}

#[test]
fn reconciliation_rejects_a_different_host_or_workspace() {
    for mismatch in ["host", "workspace"] {
        let fixture = Fixture::new();
        let mut peer = Peer::new(&fixture.workspace);
        *lock(&fixture.engine.crash).unwrap() = Some("agent_receipt_error_once".into());
        let result = fixture.run("agent_start", &fixture.start(false), &mut peer);
        let before = fixture.document();
        let expected = if mismatch == "host" {
            peer.info.id = "another-host".into();
            "agent_unverified"
        } else {
            peer.workspace = fixture
                .workspace
                .checkout
                .path
                .parent()
                .unwrap()
                .to_path_buf();
            "agent_workspace"
        };
        let error = fixture
            .engine
            .reconcile_with_backend(
                &fixture.workspace,
                result["operation"]["id"].as_str().unwrap(),
                &mut peer,
            )
            .unwrap_err();
        assert_eq!(error.code, expected);
        assert_eq!(fixture.document(), before);
    }
}

#[test]
fn reconciliation_without_a_thread_receipt_remains_unknown_and_sends_nothing() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    peer.lose_reply = true;
    let result = fixture.run("agent_start", &fixture.start(false), &mut peer);
    peer.requests.clear();
    let before = fixture.document();
    let result = fixture
        .engine
        .reconcile_with_backend(
            &fixture.workspace,
            result["operation"]["id"].as_str().unwrap(),
            &mut peer,
        )
        .unwrap();
    assert_eq!(result["reconciled"], false);
    assert_eq!(result["operation"]["phase"], "outcome_unknown");
    assert_eq!(fixture.document(), before);
    assert_eq!(peer.requests, Vec::<&str>::new());
    // operation show reports the same without contacting any host.
    let shown = fixture
        .engine
        .agent_operation(result["operation"]["id"].as_str().unwrap(), true)
        .unwrap()
        .unwrap();
    assert_eq!(shown["reconciled"], false);
    assert_eq!(fixture.document(), before);
}
