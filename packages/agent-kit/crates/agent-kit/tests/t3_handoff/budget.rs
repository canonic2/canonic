use canonic_agent_kit::dispatch::t3::handoff::budget::{Completed, Occupancy, Request, Selection};

fn plain(text: &str) -> Request<'_> {
    Request {
        text,
        images: 0,
        other_files: 0,
    }
}

#[test]
fn compaction_clears_only_older_occupancy_and_restores_space_for_a_delta() {
    let usage = Occupancy {
        used: 210_000,
        limit: Some(258_400),
        compact_at: Some(194_000),
    };
    let request = plain("continue");
    assert_eq!(request.history_bytes(Some(usage), None, 200_000, 8000), 0);
    let mut last = Completed {
        id: "second",
        text: " /compact ",
        has_attachments: false,
    };
    assert_eq!(usage.after_compaction(&last, Some("second")), usage);
    let cleared = usage.after_compaction(&last, Some("first"));
    assert_eq!(cleared, Occupancy { used: 0, ..usage });
    assert_eq!(usage.after_compaction(&last, None), cleared);
    assert_eq!(
        request.history_bytes(Some(cleared), None, 200_000, 8000),
        32_000
    );
    last.has_attachments = true;
    assert_eq!(usage.after_compaction(&last, None), usage);
    last.has_attachments = false;
    for text in ["/compact with notes", "quote /compact", "/compaction"] {
        last.text = text;
        assert_eq!(usage.after_compaction(&last, None), usage);
    }
}

#[test]
fn measured_occupancy_survives_an_in_place_model_change_but_old_thresholds_do_not() {
    let usage = Occupancy {
        used: 37_321,
        limit: Some(258_400),
        compact_at: Some(32_000),
    };
    assert_eq!(usage.select(Selection::NewSession), None);
    assert_eq!(usage.select(Selection::Unchanged), Some(usage));
    for (reuse_reported, model_limit, expected) in [
        (false, Some(1_000_000), 1_000_000),
        (true, Some(1_000_000), 258_400),
        (false, None, 258_400),
    ] {
        let fresh = usage
            .select(Selection::Changed {
                model_limit,
                reuse_reported,
            })
            .unwrap();
        assert_eq!(fresh.used, usage.used);
        assert_eq!(fresh.limit, Some(expected));
        assert_eq!(fresh.compact_at, None);
    }
}

#[test]
fn an_estimate_reserves_working_space_before_the_history_cap() {
    let request = plain("new task");
    for (window, estimate, bytes) in [
        (8192, 0, 4086),
        (32_768, 0, 16_758),
        (131_072, 50_000, 48_294),
    ] {
        assert_eq!(
            request.history_bytes(None, Some(window), estimate, 64_000),
            bytes
        );
    }
    assert_eq!(request.history_bytes(None, None, 0, u64::MAX), 64_000);
    assert_eq!(request.history_bytes(None, None, 0, 2000), 8000);
    assert_eq!(request.history_bytes(None, None, u64::MAX, 2000), 0);
}

#[test]
fn reserve_the_wire_size_of_the_message_and_its_attachments() {
    let text = "a\n\t\r\u{0000}\u{0008}\u{000c}\\\"☃";
    let request = Request {
        text,
        images: 1,
        other_files: 2,
    };
    let usage = Occupancy {
        used: 8000,
        limit: Some(128_000),
        compact_at: Some(50_000),
    };
    let wire_bytes = serde_json::to_vec(text).unwrap().len();
    assert_eq!(
        request.history_bytes(Some(usage), Some(60_000), 1, 64_000),
        50_000 - 8000 - 16_000 - 16_384 - wire_bytes
    );
    assert_eq!(
        request.history_bytes(Some(usage), Some(24_000), 1, 64_000),
        0
    );
    let huge = Request {
        images: u64::MAX,
        ..request
    };
    assert_eq!(huge.history_bytes(None, None, 0, 64_000), 0);
}
