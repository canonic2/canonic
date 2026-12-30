//! Cross-provider history selection and separately authorized recovery.
#![cfg(feature = "relay")]

#[path = "context/input.rs"]
mod input;

use canonic_agent_kit::{
    dispatch::{
        Entry, Record, Role, Thread,
        context::{Budget, Instruction, Location, Notes, select, select_instructions},
    },
    relay,
};

fn turn(id: u64, messages: &[(Role, &str)]) -> Record {
    Record {
        id,
        messages: messages
            .iter()
            .map(|(role, text)| Entry {
                role: *role,
                text: (*text).into(),
            })
            .collect(),
        checkpoint: Some("local-only".into()),
    }
}

#[test]
fn search_jumps_to_the_first_authorized_match_without_revisiting_pages() {
    use canonic_agent_kit::dispatch::workspace::search::{Location as Position, Match};
    use std::{borrow::Cow, cell::Cell};

    let thread = Thread::<()>::import(vec![
        turn(4, &[(Role::Activity, "needle"), (Role::User, "needle_id")]),
        turn(6, &[]),
        turn(9, &[(Role::Assistant, "status\r\n👋\tNeedle needle")]),
        turn(12, &[(Role::User, "needle")]),
    ])
    .unwrap();
    let request = Match {
        text: "needle",
        ignore_ascii_case: true,
        whole_word: true,
    };
    let reads = Cell::new(0);
    let mut search = thread
        .search_messages(request, |_, entry| {
            reads.set(reads.get() + 1);
            (entry.role != Role::Activity).then_some(Cow::Borrowed(entry.text.as_str()))
        })
        .unwrap();
    assert!(search.page(0).is_err());
    assert!(search.page(101).is_err());
    assert_eq!(reads.get(), 0);
    let first = search.page(1).unwrap();
    assert_eq!(first.len(), 1);
    let hit = &first[0];
    assert_eq!(hit.message, Location { turn: 9, index: 0 });
    assert_eq!(
        hit.position,
        Position {
            line: 2,
            columns: 3..9
        }
    );
    assert_eq!(reads.get(), 3);
    let read = thread
        .read_message(hit.message, hit.offset, 6, |_, _| true)
        .unwrap();
    assert_eq!(read.text, "Needle");
    assert!(
        thread
            .read_message(hit.message, hit.offset, 6, |_, _| false)
            .is_err()
    );
    let last = search.page(2).unwrap();
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].message.turn, 12);
    assert_eq!(search.page(1).unwrap(), []);
    assert_eq!(reads.get(), 4);
}

#[test]
fn a_rendered_phrase_can_land_on_a_message_without_changing_its_source() {
    use canonic_agent_kit::dispatch::workspace::search::Match;
    use std::borrow::Cow;

    let raw = "see **release** notes";
    let thread = Thread::<()>::import(vec![turn(8, &[(Role::Assistant, raw)])]).unwrap();
    let request = Match {
        text: "release notes",
        ignore_ascii_case: false,
        whole_word: true,
    };
    let mut plain = thread
        .search_messages(request, |_, entry| Some(Cow::Borrowed(&entry.text)))
        .unwrap();
    assert_eq!(plain.page(1).unwrap(), []);
    let mut rendered = thread
        .search_messages(request, |_, entry| {
            Some(Cow::Owned(entry.text.replace("**", "")))
        })
        .unwrap();
    let hits = rendered.page(1).unwrap();
    assert_eq!(hits[0].message, Location { turn: 8, index: 0 });
    assert_eq!(hits[0].position.columns, 4..17);
    assert_eq!(
        thread
            .read_message(hits[0].message, 0, 80, |_, _| true)
            .unwrap()
            .text,
        raw
    );
    assert!(
        thread
            .search_messages(
                Match {
                    text: "",
                    ..request
                },
                |_, _| None
            )
            .is_err()
    );
}

fn room(history: usize) -> Budget {
    Budget {
        available: history + 8,
        request: 8,
        history,
        excerpt_per_message: 6,
        messages: 100,
    }
}

#[test]
fn a_late_automation_cannot_displace_the_original_goal_and_correction_on_refit() {
    let automation = "x".repeat(55_000);
    let goal = "g".repeat(10_000);
    let records = [
        turn(1, &[(Role::User, "agent brief")]),
        turn(2, &[(Role::User, &goal)]),
        turn(3, &[(Role::User, "correction")]),
        turn(4, &[(Role::User, &automation)]),
        turn(5, &[(Role::User, "private")]),
        turn(6, &[(Role::User, "resume")]),
    ];
    let mut seen = Vec::new();
    let selection = select_instructions(
        &records,
        None,
        room(100_000),
        |location, _| {
            seen.push(location.turn);
            match location.turn {
                1 | 4 => Some(Instruction::Automated),
                2 | 3 => Some(Instruction::User),
                5 => None,
                _ => Some(Instruction::History),
            }
        },
        |location| {
            assert_ne!(location.turn, 5);
            Ok(Notes::default())
        },
    )
    .expect("prepare");
    assert_eq!(seen, [1, 2, 3, 4, 5, 6]);
    assert_eq!(selection.omitted_count(), 0);
    let smaller = selection
        .refit(room(10_010))
        .expect("only goal and correction");
    let turns: Vec<_> = smaller
        .passages()
        .iter()
        .map(|item| item.location.turn)
        .collect();
    assert_eq!(turns, [2, 3]);
    assert_eq!(smaller.omitted_count(), 3);
    assert_eq!(
        smaller
            .omitted()
            .iter()
            .map(|item| item.turn)
            .collect::<Vec<_>>(),
        [6, 4, 1]
    );
    let tiny = smaller.refit(room(10)).expect("last instruction only");
    assert_eq!(tiny.passages()[0].entry.text, "correction");
    let enlarged = tiny.refit(room(100_000)).expect("no redisclosure");
    assert_eq!(enlarged.passages().len(), 1);
    assert_eq!(enlarged.omitted_count(), 4);
}

#[test]
fn both_automated_endpoints_survive_when_the_thread_has_no_typed_prompt() {
    let mut records = vec![
        turn(1, &[(Role::User, "task")]),
        turn(2, &[(Role::User, "check")]),
    ];
    records.extend((3..203).map(|n| turn(n, &[(Role::Assistant, "reply")])));
    let selected = select_instructions(
        &records,
        None,
        Budget {
            messages: 3,
            ..room(500)
        },
        |_, _| Some(Instruction::Automated),
        |_| Ok(Notes::default()),
    )
    .expect("history");
    let turns: Vec<_> = selected
        .passages()
        .iter()
        .map(|item| item.location.turn)
        .collect();
    assert_eq!(turns, [1, 2, 202]);
    assert_eq!(selected.omitted_count(), 199);
    assert_eq!(selected.omitted().len(), 100);
}

#[test]
fn user_priority_uses_sender_metadata_and_keeps_a_brief_beside_a_short_reply() {
    for automated in [1, 2] {
        let records = [
            turn(1, &[(Role::User, "first")]),
            turn(2, &[(Role::User, "second")]),
            turn(3, &[(Role::User, "/compact")]),
        ];
        let mut annotations = Vec::new();
        let selected = select_instructions(
            &records,
            None,
            room(11),
            |location, _| {
                Some(if location.turn == automated {
                    Instruction::Automated
                } else if location.turn == 3 {
                    Instruction::History
                } else {
                    Instruction::User
                })
            },
            |location| {
                annotations.push(location.turn);
                Ok(Notes::default())
            },
        )
        .expect("select instructions");
        assert_eq!(annotations, [2, 1]);
        let one = selected
            .refit(Budget {
                messages: 1,
                ..room(11)
            })
            .expect("narrower");
        assert_eq!(one.passages()[0].location.turn, 3 - automated);
        assert_eq!(one.omitted_count(), 2);
    }
}

#[test]
fn a_pending_partial_reply_does_not_erase_a_typed_instruction_or_run_activity_first() {
    let records = [turn(
        1,
        &[
            (Role::Activity, "job"),
            (Role::User, "ask"),
            (Role::Assistant, "old"),
        ],
    )];
    let partial = turn(2, &[(Role::Assistant, "new")]);
    let mut reviewed = Vec::new();
    let selected = select_instructions(
        &records,
        Some(&partial),
        room(8),
        |location, _| {
            assert!(!reviewed.contains(&location));
            reviewed.push(location);
            Some(Instruction::User)
        },
        |_| {
            Ok(Notes {
                comments: "ok",
                excerpts: "secret",
            })
        },
    )
    .expect("history");
    assert_eq!(reviewed.len(), 4);
    assert_eq!(selected.passages()[0].entry.text, "ask");
    assert_eq!(selected.passages()[0].notes.comments, "ok");
    assert!(selected.passages()[0].excerpts_shortened);
    assert_eq!(selected.passages()[1].entry.text, "new");
    assert_eq!(selected.omitted_count(), 2);
}

#[test]
fn codex_history_only_encodes_authorized_rendered_material_within_the_wire_budget() {
    use canonic_agent_kit::codex::history::{Injection, Message};
    use serde_json::json;
    let history = [turn(
        1,
        &[
            (Role::User, "hi"),
            (Role::Assistant, "private"),
            (Role::Assistant, "reply 🌱"),
        ],
    )];
    let chosen = select(
        &history,
        None,
        room(100),
        |_, entry| entry.text != "private",
        |_| {
            Ok(Notes {
                comments: "note",
                excerpts: "",
            })
        },
    )
    .unwrap();
    let encode = |budget| {
        Injection::from_selection(&chosen, Some("approved".into()), budget, |p| {
            assert_ne!(p.entry.text, "private");
            Ok(match p.entry.role {
                Role::User => Some(Message::User(format!(
                    "{}\n{}",
                    p.entry.text, p.notes.comments
                ))),
                Role::Assistant => Some(Message::Assistant(p.entry.text.clone())),
                _ => None,
            })
        })
    };
    let batch = encode(4096).unwrap();
    assert_eq!(
        batch.items(),
        &[
            json!({"type":"message","role":"user","content":[{"type":"input_text","text":"approved"}]}),
            json!({"type":"message","role":"user","content":[{"type":"input_text","text":"hi\nnote"}]}),
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"reply 🌱"}]}),
        ]
    );
    let bytes = serde_json::to_vec(batch.items()).unwrap().len();
    assert_eq!(batch.encoded_bytes(), bytes);
    assert!(encode(bytes).is_ok());
    assert!(encode(bytes - 1).is_err());
    assert!(Injection::from_selection(&chosen, None, 128, |_| Ok(None)).is_err());
    assert!(Injection::native(vec![json!({"role":"user"})], 128).is_err());
}

#[test]
fn a_fork_carries_admitted_comments_before_captures_and_activity() {
    let source = Thread::<()>::import(vec![
        turn(1, &[(Role::User, "goal"), (Role::Activity, "log")]),
        turn(3, &[(Role::User, "private")]),
        turn(5, &[(Role::User, "edit"), (Role::Assistant, "ok")]),
    ])
    .unwrap();
    let fork = source.fork(5).unwrap();
    let partial = turn(9, &[(Role::Assistant, "half")]);
    let mut lookups = vec![];
    let prepared = select(
        fork.history(),
        Some(&partial),
        room(100),
        |location, _| location.turn != 3,
        |location| {
            lookups.push(location.turn);
            Ok(if location.turn == 5 {
                Notes {
                    comments: "wider",
                    excerpts: "💡abc",
                }
            } else {
                Notes::default()
            })
        },
    )
    .unwrap();
    assert_eq!(lookups, [5, 1]);
    assert_eq!(prepared.omitted_count(), 0);
    assert_eq!(prepared.passages()[2].notes.excerpts, "💡ab");
    assert!(prepared.passages()[2].excerpts_shortened);

    let small = prepared.refit(room(24)).unwrap();
    let retained: Vec<_> = small
        .passages()
        .iter()
        .map(|p| p.entry.text.as_str())
        .collect();
    assert_eq!(retained, ["goal", "edit", "ok", "half"]);
    assert_eq!(small.omitted(), &[Location { turn: 1, index: 1 }]);
    assert_eq!(small.passages()[1].notes.comments, "wider");
    assert_eq!(small.passages()[1].notes.excerpts, "💡a");
    assert_eq!(small.remaining(), 0);

    let tiny = prepared.refit(room(16)).unwrap();
    assert!(tiny.passages()[1].comments_omitted);
    assert_eq!(tiny.passages()[1].notes.comments, "");
    assert_eq!(tiny.passages()[1].notes.excerpts, "");
    assert_eq!(tiny.passages()[1].entry.text, "edit");
    let larger = tiny.refit(room(100)).unwrap();
    assert_eq!(larger.omitted_count(), 1);
    assert!(larger.passages()[1].comments_omitted);
    assert_eq!(larger.passages()[1].notes.excerpts, "");
    assert_eq!(
        source.history()[0].checkpoint.as_deref(),
        Some("local-only")
    );
}

#[test]
fn lookup_is_lazy_and_excluded_items_have_no_recovery_pointer() {
    let history = [
        turn(1, &[(Role::User, "goal")]),
        turn(2, &[(Role::User, "longer than available")]),
        turn(3, &[(Role::User, "ask"), (Role::Assistant, "private")]),
    ];
    let chosen = select(
        &history,
        None,
        room(7),
        |_, entry| entry.role == Role::User,
        |location| {
            assert_ne!(location.turn, 2);
            Ok(Notes::default())
        },
    )
    .unwrap();
    assert_eq!(chosen.omitted_count(), 1);
    assert_eq!(chosen.omitted(), &[Location { turn: 2, index: 0 }]);
    assert_eq!(chosen.passages()[1].entry.text, "ask");
    assert!(
        chosen
            .refit(Budget {
                request: 16,
                ..room(7)
            })
            .is_err()
    );
    assert!(
        select(
            &history,
            Some(&history[1]),
            room(7),
            |_, _| true,
            |_| panic!()
        )
        .is_err()
    );
    assert!(
        select(
            &history,
            None,
            room(7),
            |_, _| true,
            |_| Err(relay::Error {
                code: "unavailable".into(),
                message: "annotation storage unavailable".into(),
            })
        )
        .is_err()
    );
}

#[test]
fn messages_use_byte_cursors_and_every_fragment_needs_permission() {
    let mut thread = Thread::<()>::import(vec![
        turn(1, &[(Role::User, "goal")]),
        turn(2, &[(Role::User, "more"), (Role::Assistant, "abc🌱d")]),
    ])
    .unwrap();
    let location = Location { turn: 2, index: 1 };
    let first = thread.read_message(location, 0, 4, |_, _| true).unwrap();
    assert_eq!((first.text, first.next_offset), ("abc", Some(3)));
    assert!(thread.read_message(location, 3, 5, |_, _| false).is_err());
    assert!(thread.read_message(location, 4, 5, |_, _| true).is_err());
    assert!(thread.read_message(location, 3, 3, |_, _| true).is_err());
    let last = thread.read_message(location, 3, 5, |_, _| true).unwrap();
    assert_eq!((last.text, last.next_offset), ("🌱d", None));
    thread.rewind(1).unwrap();
    assert!(thread.read_message(location, 0, 4, |_, _| true).is_err());
}

#[test]
fn recent_recovery_references_stay_bounded_over_long_histories() {
    let history: Vec<_> = (1..=2_000)
        .map(|id| turn(id, &[(Role::User, "a")]))
        .collect();
    let mut loads = 0;
    let chosen = select(
        &history,
        None,
        room(2),
        |_, _| true,
        |_| {
            loads += 1;
            Ok(Notes::default())
        },
    )
    .unwrap();
    assert_eq!(loads, 2);
    assert_eq!(chosen.passages()[0].location.turn, 1);
    assert_eq!(chosen.passages()[1].location.turn, 2_000);
    assert_eq!(chosen.omitted_count(), 1_998);
    assert_eq!(chosen.omitted().len(), 100);
    assert_eq!(chosen.omitted()[0].turn, 1_999);
    let smaller = chosen.refit(room(1)).unwrap();
    assert_eq!(smaller.omitted_count(), 1_999);
    assert_eq!(smaller.omitted()[0].turn, 2_000);
}
