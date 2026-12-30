//! T3 terminal streams on a bound transport. Server identities and frames
//! are synthetic. Exercise the public renderer and input boundaries.
#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::t3::terminal::{
    Change, Draw, Feed, Input, Launch, SnapshotReplies, Status, Subscription, Worktree,
};
use serde_json::{Value, json};

fn feed() -> Feed {
    Feed::new("thread", "term-7", 8192, 4096).expect("valid identifiers")
}

fn snapshot(generation: &str, seq: u64, history: &str) -> Value {
    json!({"type":"snapshot","snapshot":{
        "threadId":"thread","terminalId":"term-7","cwd":"/project","worktreePath":null,"pid":12,
        "status":"running","exitCode":null,"exitSignal":null,"updatedAt":"now","label":"build",
        "supportsConditionalWrites":true,"history":history,"sequence":seq,"sessionGeneration":generation,
        "cols":100,"rows":20
    }})
}

fn event(name: &str, seq: u64) -> Value {
    json!({"type":name,"threadId":"thread","terminalId":"term-7","sequence":seq})
}

fn output(seq: u64, text: &str) -> Value {
    let mut frame = event("output", seq);
    frame["data"] = json!(text);
    frame
}

fn receive(feed: &mut Feed, sub: &Subscription, frame: &Value) -> Change {
    feed.receive(sub, frame.to_string().as_bytes())
        .expect("accepted")
}

fn running() -> (Feed, Subscription) {
    let mut feed = feed();
    let stream = feed.observe(false);
    assert!(
        matches!(receive(&mut feed,&stream,&snapshot("first",7,"abc")), Change::Replace(s) if s=="abc")
    );
    (feed, stream)
}

#[test]
fn reconnect_binds_the_renderer_and_cursor_and_supersedes_the_old_stream() {
    let (mut feed, old) = running();
    assert!(matches!(receive(&mut feed,&old,&output(8,"d")), Change::Append(s) if s=="d"));
    let mut lost = feed.write(Input::Text("x")).unwrap();
    let sub = feed.observe(true);
    assert_eq!(sub.rpc().0, "terminal.observe");
    assert_eq!(sub.rpc().1["afterSequence"], 8);
    assert_eq!(sub.rpc().1["sessionGeneration"], "first");
    assert_eq!(sub.rpc().1["maxHistoryBytes"], 4096);
    assert!(feed.view().is_none());
    let mut delta = snapshot("first", 11, "ef");
    delta["snapshot"]["incremental"] = json!(true);
    assert!(matches!(receive(&mut feed,&sub,&delta),Change::Append(s) if s=="ef"));
    assert!(lost.prepare(&feed).is_err());
    assert!(feed.receive(&old, b"bad").is_err());
    let mut event = event("activity", 12);
    event["hasRunningSubprocess"] = json!(true);
    event["label"] = json!("test");
    event["rows"] = json!(30);
    assert!(matches!(receive(&mut feed, &sub, &event), Change::Activity));
    let view = feed.view().unwrap();
    assert_eq!(view.has_running_subprocess, Some(true));
    assert_eq!((view.cols, view.rows), (Some(100), Some(30)));
    assert_eq!(view.label, "test");
    let current = feed.observe(true);
    assert!(
        matches!(receive(&mut feed,&current,&snapshot("other",1,"new")), Change::Replace(s) if s=="new")
    );
    feed.disconnect();
    let full = feed.observe(false);
    assert!(full.rpc().1.get("afterSequence").is_none());
}

#[test]
fn stale_delta_gap_wrong_target_and_oversize_force_a_fresh_snapshot() {
    for bad in ["pid", "generation", "cursor", "no progress"] {
        let (mut feed, _) = running();
        let sub = feed.observe(true);
        let mut delta = snapshot("first", 8, "more");
        delta["snapshot"]["incremental"] = json!(true);
        match bad {
            "pid" => delta["snapshot"]["pid"] = json!(13),
            "generation" => delta["snapshot"]["sessionGeneration"] = json!("next"),
            "cursor" => delta["snapshot"]["sequence"] = json!(1),
            _ => delta["snapshot"]["sequence"] = json!(7),
        }
        assert!(feed.receive(&sub, delta.to_string().as_bytes()).is_err());
        assert!(feed.observe(true).rpc().1.get("afterSequence").is_none());
    }
    let mut foreign = output(8, "private text");
    foreign["threadId"] = json!("other");
    for frame in [
        foreign,
        output(9, "skip"),
        output(8, &"x".repeat(8192)),
        snapshot("repeat", 0, ""),
    ] {
        let (mut feed, sub) = running();
        let Err(err) = feed.receive(&sub, frame.to_string().as_bytes()) else {
            panic!("invalid stream")
        };
        assert!(!err.to_string().contains("private text"));
        assert!(feed.view().is_none());
        assert!(feed.write(Input::Text("x")).is_err());
        assert!(feed.observe(true).rpc().1.get("afterSequence").is_none());
    }
}

#[test]
fn writes_are_tied_to_one_running_process_and_clears_rotate_ownership() {
    let (mut feed, sub) = running();
    let mut old = feed.write(Input::Text("first")).unwrap();
    let mut restart = event("restarted", 8);
    restart["snapshot"] = snapshot("second", 1, "new")["snapshot"].take();
    receive(&mut feed, &sub, &restart);
    let mut next = feed.write(Input::Text("second")).unwrap();
    assert!(old.prepare(&feed).is_err());
    let data = next.prepare(&feed).unwrap();
    assert_eq!(
        data.params(),
        &json!({"threadId":"thread","terminalId":"term-7","expectedPid":12,"data":"second"})
    );
    let mut cleared = event("cleared", 2);
    cleared["pendingControlSequence"] = json!("\x1b[");
    assert!(matches!(receive(&mut feed,&sub,&cleared),Change::Replace(s) if s=="\x1b["));
    assert!(next.delivered(&mut feed, &data).is_err());
    let mut write = feed.write(Input::Reply("abc")).unwrap();
    let reply = write.prepare(&feed).unwrap();
    assert_eq!(reply.params()["reply"], true);
    assert!(write.delivered(&mut feed, &reply).unwrap());
    let next = feed.observe(true);
    assert!(next.rpc().1.get("afterSequence").is_none());
    receive(&mut feed, &next, &snapshot("third", 10, ""));
    let mut end = event("exited", 11);
    end["exitCode"] = json!(2);
    end["exitSignal"] = Value::Null;
    receive(&mut feed, &next, &end);
    assert_eq!(feed.view().unwrap().status, Status::Exited);
    assert_eq!(feed.view().unwrap().exit_code, Some(2));
    assert!(feed.write(Input::Text("ignored")).is_err());
    receive(&mut feed, &next, &event("closed", 12));
    assert!(feed.view().is_none());
}

#[test]
fn multipart_paste_does_not_split_a_surrogate_or_replay_a_pending_fragment() {
    let (mut feed, _) = running();
    let payload = format!("{}🌊{}", "a".repeat(65529), "b".repeat(65535));
    let mut paste = feed.write(Input::Paste(&payload)).unwrap();
    assert!(feed.write(Input::Text("x")).is_err());
    let first = paste.prepare(&feed).unwrap();
    assert_eq!(first.params()["bracketedPaste"], "start");
    assert_eq!(first.params()["data"].as_str().unwrap().len(), 65535);
    assert!(paste.prepare(&feed).is_err());
    assert!(paste.abort(&feed).is_err());
    assert!(!paste.delivered(&mut feed, &first).unwrap());
    assert!(paste.delivered(&mut feed, &first).is_err());
    let mid = paste.prepare(&feed).unwrap();
    assert_eq!(mid.params()["bracketedPaste"], "continue");
    assert!(mid.params()["data"].as_str().unwrap().starts_with('🌊'));
    assert_eq!(
        mid.params()["data"]
            .as_str()
            .unwrap()
            .encode_utf16()
            .count(),
        65536
    );
    assert!(paste.delivered(&mut feed, &first).is_err());
    assert!(!paste.delivered(&mut feed, &mid).unwrap());
    let last = paste.prepare(&feed).unwrap();
    assert_eq!(last.params()["bracketedPaste"], "end");
    let joined = [&first, &mid, &last]
        .into_iter()
        .map(|p| p.params()["data"].as_str().expect("data").to_owned())
        .collect::<String>();
    assert_eq!(joined, format!("\x1b[200~{payload}\x1b[201~"));
    assert!(paste.delivered(&mut feed, &last).unwrap());
    assert!(paste.prepare(&feed).is_err());
}

#[test]
fn binary_data_and_aborts_are_explicit_and_cannot_cross_feeds() {
    let (mut feed, _) = running();
    let (other, _) = running();
    let mut binary = feed.write(Input::Binary(&[0, 255])).unwrap();
    assert!(binary.prepare(&other).is_err());
    let frame = binary.prepare(&feed).unwrap();
    assert_eq!(frame.params()["binary"], true);
    assert_eq!(frame.params()["data"], "\0ÿ");
    assert!(binary.delivered(&mut feed, &frame).unwrap());
    let data = "z".repeat(65537);
    for (input, field, end) in [
        (Input::Text(&data), "plainWrite", ""),
        (Input::Paste(&data), "bracketedPaste", "\x1b[201~"),
    ] {
        let mut transfer = feed.write(input).unwrap();
        assert!(transfer.abort(&feed).is_err());
        let start = transfer.prepare(&feed).unwrap();
        assert_eq!(start.params()[field], "start");
        assert!(!transfer.delivered(&mut feed, &start).unwrap());
        let abort = transfer.abort(&feed).unwrap();
        assert_eq!(abort.params()[field], "abort");
        assert_eq!(abort.params()["data"], end);
        assert!(transfer.delivered(&mut feed, &abort).unwrap());
    }
}

#[test]
fn retained_escape_continuations_never_become_visible_command_text() {
    for (state, first, second, expected) in [
        (6, "secret", " title\x07done", "done"),
        (3, "3", "1mred", "red"),
        (4, "hidden\x1b", "\\next", "next"),
        (5, "hidden\x1b", "[2Jnext", "\x1b[2Jnext"),
        (2, "!", "0visible", "visible"),
        (1, "", "[1mfoo", "\x1b[1mfoo"),
        (3, "", "\t1mbar", "\tbar"),
        (3, "", "\u{85}next", "\x1bEnext"),
    ] {
        let mut feed = feed();
        let sub = feed.observe(false);
        let mut start = snapshot("first", 0, "");
        start["snapshot"]["historySequenceState"] = json!(state);
        receive(&mut feed, &sub, &start);
        assert!(
            matches!(receive(&mut feed,&sub,&output(1,first)),Change::Append(s) if s.is_empty())
        );
        let sub = feed.observe(true);
        let mut delta = snapshot("first", 2, second);
        delta["snapshot"]["incremental"] = json!(true);
        let Change::Append(actual) = receive(&mut feed, &sub, &delta) else {
            panic!("expected incremental output")
        };
        assert_eq!(actual, expected);
    }
}

#[cfg(all(unix, feature = "runtime"))]
#[test]
fn reattaching_the_emulator_never_repeats_a_position_report_but_answers_new_queries_once() {
    use std::num::NonZeroU16;

    struct CursorReports(Vec<String>);

    impl vt100::Callbacks for CursorReports {
        fn unhandled_csi(
            &mut self,
            screen: &mut vt100::Screen,
            first: Option<u8>,
            second: Option<u8>,
            params: &[&[u16]],
            code: char,
        ) {
            if first.is_none() && second.is_none() && params == [&[6_u16][..]] && code == 'n' {
                let (row, column) = screen.cursor_position();
                self.0.push(format!("\x1b[{};{}R", row + 1, column + 1));
            }
        }
    }
    let emulator = || {
        vt100::Parser::new_with_callbacks(
            NonZeroU16::new(5).unwrap(),
            NonZeroU16::new(40).unwrap(),
            0,
            CursorReports(Vec::new()),
        )
    };
    let mut screen = emulator();
    let mut reports = 0;
    let mut draw = |pass: Draw<'_>| {
        let input = match pass {
            Draw::Rebuild { history, truncated } => {
                assert!(!truncated);
                screen = emulator();
                history
            }
            Draw::Fresh(text) => text,
        };
        screen.process(input.as_bytes());
        let replies = std::mem::take(&mut screen.callbacks_mut().0);
        reports += replies.len();
        replies
    };
    let mut feed = feed();
    feed.enable_playback(SnapshotReplies::Discard).unwrap();
    let stream = feed.observe(false);
    receive(&mut feed, &stream, &snapshot("one", 1, "abc\x1b[6n"));
    receive(&mut feed, &stream, &output(2, "def\x1b[6n"));
    let mut replies = feed.present(false, &mut draw).unwrap();
    assert_eq!(replies.len(), 1);
    let reply = &mut replies[0];
    assert_eq!(reply.text(), "\x1b[1;7R");
    let mut write = reply.write(&mut feed).unwrap();
    let fragment = write.prepare(&feed).unwrap();
    assert_eq!(fragment.params()["reply"], true);
    assert_eq!(fragment.params()["data"], "\x1b[1;7R");
    assert!(write.delivered(&mut feed, &fragment).unwrap());
    assert!(reply.write(&mut feed).is_err());
    for _ in 0..3 {
        assert!(feed.present(true, &mut draw).unwrap().is_empty());
    }
    receive(&mut feed, &stream, &output(3, "\x1b["));
    assert!(feed.present(false, &mut draw).unwrap().is_empty());
    receive(&mut feed, &stream, &output(4, "6n"));
    let live = feed.present(true, &mut draw).unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].text(), "\x1b[1;7R");
    assert!(feed.present(false, &mut draw).unwrap().is_empty());
    // Two initial queries, two per rebuild, then two old and one new.
    assert_eq!(reports, 11);
}

#[test]
fn replays_and_replies_are_scoped_to_one_active_terminal_generation() {
    let mut subject = feed();
    subject.enable_playback(SnapshotReplies::Discard).unwrap();
    let stream = subject.observe(false);
    receive(&mut subject, &stream, &snapshot("one", 0, "old"));
    receive(&mut subject, &stream, &output(1, "live"));
    let mut pending = subject
        .present(false, |_| vec!["position".into()])
        .unwrap()
        .pop()
        .unwrap();
    let (mut foreign, _) = running();
    assert!(pending.write(&mut foreign).is_err());
    let next = subject.observe(true);
    assert!(pending.write(&mut subject).is_err());
    let mut delta = snapshot("one", 2, "previous");
    delta["snapshot"]["incremental"] = json!(true);
    receive(&mut subject, &next, &delta);
    assert!(
        subject
            .present(false, |pass| {
                assert!(matches!(
                    pass,
                    Draw::Rebuild {
                        history: "oldliveprevious",
                        ..
                    }
                ));
                vec!["old position".into()]
            })
            .unwrap()
            .is_empty()
    );
    assert!(pending.write(&mut subject).is_err());
    receive(&mut subject, &next, &output(3, "later"));
    let mut late = subject
        .present(false, |_| vec!["late".into()])
        .unwrap()
        .pop()
        .unwrap();
    let mut clear = event("cleared", 4);
    clear["pendingControlSequence"] = json!("reset");
    receive(&mut subject, &next, &clear);
    assert!(late.write(&mut subject).is_err());
    assert!(
        subject
            .present(false, |pass| {
                assert!(matches!(
                    pass,
                    Draw::Rebuild {
                        history: "reset",
                        ..
                    }
                ));
                Vec::new()
            })
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_detached_view_with_a_full_backlog_recovers_silently_and_preserves_final_text() {
    let mut feed = Feed::new("thread", "term-7", 1024, 8).unwrap();
    feed.enable_playback(SnapshotReplies::Discard).unwrap();
    let stream = feed.observe(false);
    receive(&mut feed, &stream, &snapshot("one", 0, "start"));
    for seq in 1..=2 {
        receive(&mut feed, &stream, &output(seq, &"a".repeat(600)));
    }
    let mut restored = false;
    assert!(
        feed.present(false, |pass| {
            restored = matches!(
                pass,
                Draw::Rebuild {
                    history: "aaaaaaaa",
                    truncated: true
                }
            );
            vec!["no".into()]
        })
        .unwrap()
        .is_empty()
    );
    assert!(restored);
    receive(&mut feed, &stream, &output(3, "last"));
    receive(&mut feed, &stream, &event("exited", 4));
    assert!(
        feed.present(false, |pass| {
            assert!(matches!(
                pass,
                Draw::Rebuild {
                    history: "aaaalast",
                    truncated: true
                }
            ));
            vec!["after exit".into()]
        })
        .unwrap()
        .is_empty()
    );
    feed.disconnect();
    assert!(feed.present(true, |_| panic!("disconnected")).is_err());
}

#[test]
fn a_server_can_supply_missed_queries_once_in_a_replacement_or_delta() {
    let mut feed = feed();
    feed.enable_playback(SnapshotReplies::Unanswered).unwrap();
    let stream = feed.observe(false);
    receive(&mut feed, &stream, &snapshot("first", 1, "new\x1b[6n"));
    let report = |data: Draw<'_>| {
        let text = match data {
            Draw::Fresh(text) | Draw::Rebuild { history: text, .. } => text,
        };
        text.matches("\x1b[6n")
            .map(|_| "\x1b[1;4R".to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(feed.present(false, report).unwrap().len(), 1);
    receive(&mut feed, &stream, &output(2, "missed\x1b[6n"));
    let resumed = feed.observe(true);
    let mut delta = snapshot("first", 3, "\x1b[6n");
    delta["snapshot"]["incremental"] = json!(true);
    receive(&mut feed, &resumed, &delta);
    let mut rebuilt = false;
    let proposals = feed
        .present(false, |pass| {
            if let Draw::Rebuild { history, .. } = &pass {
                assert_eq!(*history, "new\x1b[6nmissed\x1b[6n");
                rebuilt = true;
            }
            report(pass)
        })
        .unwrap();
    assert!(rebuilt);
    assert_eq!(proposals.len(), 1);
    assert!(feed.present(true, report).unwrap().is_empty());
    let mut clear = event("cleared", 4);
    clear["pendingControlSequence"] = json!("\x1b[6n");
    receive(&mut feed, &resumed, &clear);
    assert!(feed.present(false, report).unwrap().is_empty());
}

#[test]
fn opening_is_explicit_and_legacy_peers_never_receive_conditional_input() {
    let mut feed = feed();
    let mut launch = Launch::default();
    assert!(feed.open(&launch).is_err());
    launch.cwd = Some("/work");
    launch.worktree = Some(Worktree::Clear);
    launch.env = Some([("9BAD", "x")].into());
    assert!(feed.open(&launch).is_err());
    launch.env = Some([("SAFE_NAME", "value")].into());
    launch.stop_on_settle = Some(true);
    let open = feed.open(&launch).unwrap();
    assert_eq!(open["env"]["SAFE_NAME"], "value");
    assert_eq!(open.get("worktreePath"), Some(&Value::Null));
    let sub = feed.attach(&launch, true, false, false).unwrap();
    assert_eq!(sub.rpc().0, "terminal.attach");
    assert_eq!(sub.rpc().1["restartIfNotRunning"], false);
    assert_eq!(sub.rpc().1["resume"], true);
    let mut legacy = snapshot("a", 1, "lines");
    for field in ["sequence", "sessionGeneration", "supportsConditionalWrites"] {
        legacy["snapshot"].as_object_mut().unwrap().remove(field);
    }
    receive(&mut feed, &sub, &legacy);
    assert!(feed.write(Input::Text("x")).is_err());
    assert!(feed.resize(1001, 500).is_err());
    assert_eq!(feed.resize(1000, 500).unwrap()["cols"], 1000);
    assert_eq!(feed.clear()["terminalId"], "term-7");
    assert!(feed.view().is_none());
    assert_eq!(
        feed.close(false),
        json!({"threadId":"thread","terminalId":"term-7","deleteHistory":false})
    );
}

#[cfg(all(unix, feature = "runtime"))]
#[test]
fn a_renderer_keeps_partial_redraws_across_a_delta_and_replaces_them_on_fallback() {
    use canonic_agent_kit::terminal::display::Display;
    use std::num::NonZeroU16;

    let rows = NonZeroU16::new(2);
    let cols = NonZeroU16::new(20);
    let mut screen = Display::new(rows, cols, 0);
    let mut feed = feed();
    let first = feed.observe(false);
    let Change::Replace(initial) = receive(&mut feed, &first, &snapshot("a", 1, "old\r\x1b["))
    else {
        panic!("initial")
    };
    screen.process(initial.as_bytes());
    let resume = feed.observe(true);
    let mut delta = snapshot("a", 2, "2K\x1b[2mghost\x1b[0m");
    delta["snapshot"]["incremental"] = json!(true);
    let Change::Append(diff) = receive(&mut feed, &resume, &delta) else {
        panic!("delta")
    };
    screen.process(diff.as_bytes());
    assert_eq!(screen.rendered().text, "ghost\n\n");
    assert_eq!(screen.rendered().bright, "\n\n");
    let fresh = feed.observe(true);
    let Change::Replace(new) = receive(&mut feed, &fresh, &snapshot("b", 0, "ok")) else {
        panic!("replacement")
    };
    screen.restart(rows, cols);
    screen.process(new.as_bytes());
    assert_eq!(screen.screen(), "ok\n");
}
