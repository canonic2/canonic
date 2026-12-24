//! Process names, hostnames and workspace paths are not identities.
#![cfg(feature = "runtime")]

use canonic_agent_kit::runtime::recovery::{Birth, Inventory, State};
use std::{collections::BTreeSet, num::NonZeroU32};

fn birth(pid: u32, start: u64) -> Birth<u64> {
    Birth {
        pid: NonZeroU32::new(pid).expect("fixture PID"),
        start,
    }
}

#[test]
fn every_owner_is_checked_before_a_provider_even_if_the_server_has_no_children() {
    let current = birth(10, 100);
    let live = birth(11, 200);
    let lost = birth(12, 200);
    let provider = birth(13, 410);
    let mut inventory = Inventory::default();
    inventory.register(lost, [provider, provider]);
    inventory.register(live, []);
    inventory.register(current, []);
    let mut seen = Vec::new();
    let review = inventory
        .inspect(&current, |process| {
            seen.push(*process);
            Ok::<_, ()>(if process == &lost {
                State::Gone
            } else {
                State::Running
            })
        })
        .unwrap();
    assert_eq!(seen, [live, lost, provider]);
    assert!(review.other_owner());
    assert!(review.blocks_shared_cleanup());
    assert!(!review.uncertain());
    assert_eq!(review.candidates(), [provider]);

    // A matching PID with a different birth cannot keep a record alive.
    let now = BTreeSet::from([birth(11, 250), birth(13, 470)]);
    let review = inventory
        .inspect(&current, |process| {
            Ok::<_, ()>(if now.contains(process) {
                State::Running
            } else {
                State::Gone
            })
        })
        .unwrap();
    assert!(!review.blocks_shared_cleanup());
    assert_eq!(review.candidates(), []);
}

#[test]
fn an_active_or_unreadable_claim_protects_the_provider_in_either_receipt_order() {
    let current = birth(10, 100);
    let manager = birth(11, 200);
    let lost = birth(12, 200);
    let provider = birth(13, 410);
    for state in [State::Running, State::Unknown] {
        for owners in [[lost, manager], [manager, lost]] {
            let mut inventory = Inventory::default();
            for owner in owners {
                inventory.register(owner, [provider]);
            }
            let review = inventory
                .inspect(&current, |process| {
                    if *process == lost {
                        Ok(State::Gone)
                    } else if *process == manager {
                        Ok(state)
                    } else {
                        Err("a protected child was probed")
                    }
                })
                .unwrap();
            assert_eq!(review.candidates(), []);
            assert!(review.blocks_shared_cleanup());
            assert_eq!(review.uncertain(), state == State::Unknown);
        }
    }
}

#[test]
fn a_recovery_sweep_never_targets_the_caller_a_supervisor_or_a_current_launch() {
    let current = birth(10, 100);
    let manager = birth(11, 200);
    let lost = birth(12, 200);
    let own = birth(13, 500);
    let orphan = birth(14, 500);
    let mut inventory = Inventory::default();
    inventory.register(current, [own]);
    inventory.register(manager, []);
    inventory.register(lost, [current, birth(10, 90), lost, manager, own, orphan]);
    for state in [State::Running, State::Unknown, State::Gone] {
        let review = inventory
            .inspect(&current, |process| {
                if *process == lost || *process == manager {
                    Ok(State::Gone)
                } else if *process == orphan {
                    Ok(state)
                } else {
                    Err("only the orphan is eligible")
                }
            })
            .unwrap();
        assert_eq!(review.uncertain(), state == State::Unknown);
        assert_eq!(
            review.candidates(),
            if state == State::Running {
                std::slice::from_ref(&orphan)
            } else {
                &[]
            }
        );
    }
}

#[test]
fn a_failed_read_discards_every_earlier_candidate() {
    let current = birth(10, 1);
    let owner = birth(11, 1);
    let unreadable = birth(13, 1);
    let mut inventory = Inventory::default();
    inventory.register(owner, [birth(12, 1), unreadable]);
    let mut probes = 0;
    let failed = inventory.inspect(&current, |process| {
        probes += 1;
        if *process == owner {
            Ok(State::Gone)
        } else if *process == unreadable {
            Err("disconnected")
        } else {
            Ok(State::Running)
        }
    });
    assert_eq!(failed.err(), Some("disconnected"));
    assert_eq!(probes, 3);
}
