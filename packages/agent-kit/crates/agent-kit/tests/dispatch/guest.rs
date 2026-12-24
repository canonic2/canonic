//! Host-only review, attachment limits and the lifetime of one browser claim.
use super::{Entry, Role, Thread, draft, json, target};
use canonic_agent_kit::dispatch::{
    archive::{Group, Request},
    guest::{Browser, Error, File, Limits, Message},
};
use std::{
    io::{self, Read},
    time::{Duration, Instant},
};

type Conversation = Thread<()>;

fn limits() -> Limits {
    Limits {
        files: 2,
        message_bytes: 5,
        pending_bytes: 8,
        ..Limits::t3(32, 3)
    }
}

fn join(thread: &mut Conversation, now: Instant) -> Browser {
    let link = thread.invite_guest(limits(), now).expect("invite");
    thread.claim_guest(link, now).expect("claim browser")
}

fn message(text: &str, files: &[&str]) -> Message {
    Message {
        text: text.into(),
        files: files
            .iter()
            .map(|s| {
                File::read("notes.txt", "text/plain", s.as_bytes(), 32).expect("private upload")
            })
            .collect(),
    }
}

#[test]
fn review_queues_exact_text_once_and_cannot_reorder_a_prior_draft() {
    let mut thread = Conversation::default();
    let now = Instant::now();
    let browser = join(&mut thread, now);
    thread.queue().push_back(draft("prior"));
    let request = thread
        .submit_guest(browser, message("  guest\ntext", &["abc"]), now)
        .unwrap();
    assert_eq!(thread.queue().len(), 1);
    let (key, pending) = thread.guest_requests(now).next().unwrap();
    assert!(key == request);
    assert_eq!(&*pending.text, "  guest\ntext");
    assert_eq!(&*pending.files[0].bytes, b"abc");
    assert!(thread.approve_guest(request, vec![], now).is_err());
    assert_eq!(thread.guest_status(now).unwrap().pending, 1);
    let attachment = json!({"id":"approved-local"});
    thread
        .approve_guest(request, vec![attachment.clone()], now)
        .unwrap();
    assert!(
        thread
            .approve_guest(request, vec![attachment.clone()], now)
            .is_err()
    );
    assert!(thread.dismiss_guest(request, now).is_err());
    assert_eq!(thread.guest_status(now).unwrap().file_bytes, 0);
    let first = thread.begin(target("selected"), false).unwrap();
    assert_eq!(first.draft.text, "prior");
    thread.finish(first.id, None, None).unwrap();
    let second = thread.begin(target("selected"), false).unwrap();
    assert_eq!(second.draft.text, "  guest\ntext");
    assert_eq!(second.draft.attachments, [attachment]);
    assert!(thread.queue().is_empty());
}

#[test]
fn pause_retains_review_but_replacement_disconnect_and_expiry_retire_every_claim() {
    let mut thread = Conversation::default();
    let now = Instant::now();
    let link = thread.invite_guest(limits(), now).unwrap();
    let browser = thread.claim_guest(link, now).unwrap();
    assert!(thread.claim_guest(link, now).is_err());
    let request = thread
        .submit_guest(browser, message("private", &[]), now)
        .unwrap();
    thread.pause_guest(link, true, now).unwrap();
    assert!(thread.guest_entries(browser, 0, now).is_err());
    assert!(
        thread
            .submit_guest(browser, message("late", &[]), now)
            .is_err()
    );
    assert!(thread.approve_guest(request, vec![], now).is_err());
    thread.pause_guest(link, false, now).unwrap();
    assert_eq!(thread.guest_requests(now).count(), 1);
    let second = join(&mut thread, now);
    assert_eq!(thread.guest_requests(now).count(), 0);
    assert!(thread.guest_entries(browser, 0, now).is_err());
    assert!(!thread.revoke_guest(link));
    let next = thread
        .submit_guest(second, message("new", &[]), now)
        .unwrap();
    assert!(thread.approve_guest(request, vec![], now).is_err());
    let current = thread.guest_status(now).unwrap().link;
    assert!(thread.revoke_guest(current));
    assert!(thread.approve_guest(next, vec![], now).is_err());
    let third = join(&mut thread, now);
    let request = thread
        .submit_guest(third, message("", &["123"]), now)
        .unwrap();
    let expiry = now + Duration::from_hours(24);
    assert!(
        thread
            .guest_entries(
                third,
                0,
                expiry.checked_sub(Duration::from_secs(1)).unwrap()
            )
            .is_ok()
    );
    assert!(
        thread
            .approve_guest(request, vec![json!(1)], expiry)
            .is_err()
    );
    assert!(thread.guest_status(expiry).is_none());
    assert!(thread.guest_entries(third, 0, now).is_err());
    assert!(thread.queue().is_empty());
}

#[test]
fn activity_is_bound_to_one_thread_and_excludes_summaries_other_drafts_and_requests() {
    let mut thread = Conversation::default();
    let now = Instant::now();
    let browser = join(&mut thread, now);
    thread.queue().push_back(draft("hello"));
    let first = thread.begin(target("one"), false).unwrap();
    thread
        .record(
            first.id,
            Entry {
                role: Role::Summary,
                text: "internal".into(),
            },
        )
        .unwrap();
    thread
        .finish(first.id, None, Some("checkpoint".into()))
        .unwrap();
    thread.queue().push_back(draft("next"));
    let second = thread.begin(target("one"), false).unwrap();
    thread
        .record(
            second.id,
            Entry {
                role: Role::Activity,
                text: "output".into(),
            },
        )
        .unwrap();
    thread
        .record(
            second.id,
            Entry {
                role: Role::Assistant,
                text: "partial".into(),
            },
        )
        .unwrap();
    thread.queue().push_back(draft("other"));
    thread
        .submit_guest(browser, message("waiting", &[]), now)
        .unwrap();
    let visible: Vec<_> = thread
        .guest_entries(browser, first.id, now)
        .unwrap()
        .map(|(id, e)| (id, e.text.as_str()))
        .collect();
    assert_eq!(
        visible,
        [
            (first.id, "hello"),
            (second.id, "next"),
            (second.id, "output"),
            (second.id, "partial")
        ]
    );
    assert_eq!(
        thread
            .guest_entries(browser, second.id, now)
            .unwrap()
            .count(),
        3
    );
    let mut fork = thread.fork(first.id).unwrap();
    assert!(fork.guest_entries(browser, 0, now).is_err());
    let other = join(&mut fork, now);
    assert!(
        thread
            .submit_guest(other, message("wrong thread", &[]), now)
            .is_err()
    );
}

#[test]
fn a_restart_or_successful_archive_ends_sharing_and_a_failed_archive_preserves_it() {
    let mut thread = Conversation::default();
    let now = Instant::now();
    let browser = join(&mut thread, now);
    let request = thread
        .submit_guest(browser, message("guest-only", &["data"]), now)
        .unwrap();
    let saved = serde_json::to_string(&thread.snapshot()).unwrap();
    assert!(!saved.contains("guest-only"));
    let (mut restored, _) = Conversation::recover(serde_json::from_str(&saved).unwrap()).unwrap();
    assert!(restored.guest_entries(browser, 0, now).is_err());
    let group = Group::new().unwrap();
    thread.queue().push_back(draft("host"));
    let active = thread.begin(target("one"), false).unwrap();
    assert!(thread.begin_archive(group, Request::Idle, None).is_err());
    thread.finish(active.id, None, None).unwrap();
    assert!(
        thread
            .begin_archive(group, Request::After(active.id), None)
            .is_err()
    );
    assert_eq!(thread.guest_status(now).unwrap().pending, 1);
    let closed = thread.begin_archive(group, Request::Idle, None).unwrap();
    assert!(thread.guest_status(now).is_none());
    assert!(thread.invite_guest(limits(), now).is_err());
    thread.confirm_archive(closed.ticket).unwrap();
    thread.restore_archive(group, None).unwrap();
    assert!(thread.approve_guest(request, vec![json!(1)], now).is_err());
    assert!(thread.guest_status(now).is_none());
}

#[test]
fn guest_files_use_observed_headers_and_safe_display_labels() {
    for (kind, header, expected) in [
        ("IMAGE/JPG; name=other", &b"\xff\xd8\xff"[..], "image/jpeg"),
        ("image/png", b"\x89PNG\r\n\x1a\n", "image/png"),
        ("image/webp", b"RIFFabcdWEBP", "image/webp"),
        ("image/gif", b"GIF89a", "image/gif"),
        ("", b"demo", "application/octet-stream"),
    ] {
        let file = File::read_t3(" \u{202e}a/b\\c\n ", kind, header, 100).unwrap();
        assert_eq!(&*file.name, "_a_b_c_");
        assert_eq!(&*file.media_type, expected);
        assert_eq!(&*file.bytes, header);
    }
    for kind in [
        "image/jpg",
        "image/png",
        "image/webp",
        "image/gif",
        "image/svg+xml",
        "image/heic",
    ] {
        assert!(File::read_t3("test.png", kind, &b"<html>"[..], 100).is_err());
    }
    assert!(File::read_t3("test", "text/plain", io::empty(), 100).is_err());
    let name = format!("{}🍃", "a".repeat(254));
    let file = File::read_t3(&name, "text/plain", &b"x"[..], 1).unwrap();
    assert_eq!(file.name.len(), 254);
    let wide = "界".repeat(255);
    let mut image = File::read_t3(&wide, "image/gif", &b"GIF89a"[..], 10).unwrap();
    assert_eq!(&*image.name, wide);
    image.bytes[0] = 0;
    assert!(Message::t3("edited", Box::new([image])).is_err());
}

#[test]
fn t3_message_and_pending_budgets_apply_at_binary_boundaries() {
    let mut thread = Conversation::default();
    let now = Instant::now();
    let policy = Limits::t3(12_000, 3);
    let link = thread.invite_guest(policy, now).unwrap();
    let browser = thread.claim_guest(link, now).unwrap();
    let file = |size| File::read_t3("sample", "", io::repeat(1).take(size), usize::MAX);
    let limit = 10 * 1024 * 1024;
    assert!(file(limit + 1).is_err());
    let full =
        || Message::t3("", Box::new([file(limit).expect("at the limit")])).expect("file alone");
    let first = thread.submit_guest(browser, full(), now).unwrap();
    thread.submit_guest(browser, full(), now).unwrap();
    let one = Message::t3("", Box::new([file(1).unwrap()])).unwrap();
    assert!(thread.submit_guest(browser, one, now).is_err());
    thread.dismiss_guest(first, now).unwrap();
    let extra = Message::t3("", Box::new([file(1).unwrap()])).unwrap();
    thread.submit_guest(browser, extra, now).unwrap();
    assert_eq!(
        thread.guest_status(now).unwrap().file_bytes,
        10 * 1024 * 1024 + 1
    );
    let text = Message::t3(&format!(" {} ", "界".repeat(4000)), Box::new([])).unwrap();
    assert_eq!(text.text.len(), 12_000);
    assert!(Message::t3(&"🦀".repeat(2001), Box::new([])).is_err());
    let too_many = (0..5).map(|_| file(1).expect("small")).collect();
    assert!(Message::t3("", too_many).is_err());
}

#[test]
fn measure_actual_bytes_before_accepting_a_message_and_recover_capacity_on_dismissal() {
    let mut thread = Conversation::default();
    let now = Instant::now();
    let browser = join(&mut thread, now);
    let mut raw = io::repeat(1).take(100);
    assert!(matches!(
        File::read("upload", "", &mut raw, 5),
        Err(Error::Limit)
    ));
    assert_eq!(raw.limit(), 94);
    assert!(File::read("../bad", "", io::empty(), 5).is_err());
    for invalid in [
        message("", &[]),
        message(&"🍃".repeat(9), &[]),
        message("message", &["1", "2", "3"]),
        message("message", &["123", "456"]),
    ] {
        assert!(thread.submit_guest(browser, invalid, now).is_err());
    }
    let one = thread
        .submit_guest(browser, message("one", &["123", "45"]), now)
        .unwrap();
    assert!(
        thread
            .submit_guest(browser, message("over", &["1234"]), now)
            .is_err()
    );
    thread
        .submit_guest(browser, message("two", &["123"]), now)
        .unwrap();
    assert_eq!(thread.guest_status(now).unwrap().file_bytes, 8);
    thread.dismiss_guest(one, now).unwrap();
    thread
        .submit_guest(browser, message("three", &["12345"]), now)
        .unwrap();
    thread
        .submit_guest(browser, message("four", &[]), now)
        .unwrap();
    assert!(
        thread
            .submit_guest(browser, message("too many", &[]), now)
            .is_err()
    );
    assert_eq!(thread.guest_status(now).unwrap().file_bytes, 8);
}
