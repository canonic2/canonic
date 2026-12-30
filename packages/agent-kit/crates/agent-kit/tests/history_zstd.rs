//! Native rollout files in private, synthetic Codex profiles.
#![cfg(feature = "history-zstd")]

use canonic_agent_kit::dispatch::history::{
    Error, Format, Limits,
    scan::{Budget, Catalog, Discovery, discover},
};
use serde_json::json;
use std::{fs, io::Write, path::Path};

fn profile() -> tempfile::TempDir {
    tempfile::tempdir().expect("fixture profile")
}

fn catalog(root: &Path) -> Catalog {
    discover(
        &root.canonicalize().expect("fixture path"),
        Format::Codex,
        "desktop",
        Discovery::default(),
    )
    .expect("scan")
}

fn frame(bytes: &[u8]) -> Vec<u8> {
    let mut writer = zstd::stream::write::Encoder::new(Vec::new(), 1).expect("encoder");
    writer.include_checksum(true).expect("checksums");
    writer.write_all(bytes).expect("encode fixture");
    writer.finish().expect("complete frame")
}

fn header(id: &str, prefix: Option<usize>) -> String {
    let base = prefix.map(|bytes| json!({"thread_id":"parent","end_byte_offset":bytes}));
    format!(
        "{}\n",
        json!({"type":"session_meta","payload":{"id":id,"cwd":"acme","history_base":base}})
    )
}

fn prompt(text: &str) -> String {
    format!(
        "{}\n",
        json!({"type":"event_msg","payload":{"type":"user_message","message":text}})
    )
}

#[test]
fn concatenated_frames_share_one_stream_and_a_pass_charges_actual_expansion() {
    let root = profile();
    let text = "café ".repeat(4096);
    let input = header("one", None) + &prompt(&text);
    // A frame can end inside a UTF-8 code point.
    let split = input.find('é').unwrap() + 1;
    let mut bytes = frame(&input.as_bytes()[..split]);
    bytes.extend(frame(&input.as_bytes()[split..]));
    let path = root.path().join("rollout-one.jsonl.zst");
    fs::write(&path, &bytes).unwrap();
    let found = catalog(root.path());
    let selected = found.select(1, bytes.len() as u64, |_| true);
    let item = selected.selected[0];
    assert_eq!(selected.bytes, bytes.len() as u64);
    assert!(item.bytes() < input.len() as u64);
    let mut budget = Budget {
        stored: item.bytes() * 2,
        decoded: input.len() as u64,
    };
    let parsed = budget.read(item, Limits::default()).unwrap();
    assert_eq!(parsed.session, "one");
    assert_eq!(parsed.messages[0].text, text);
    assert_eq!(budget.stored, item.bytes());
    assert_eq!(budget.decoded, 0);
    assert!(matches!(
        budget.read(item, Limits::default()),
        Err(Error::Limit)
    ));
    assert!(matches!(
        item.read(Limits {
            bytes: input.len() as u64 - 1,
            ..Limits::default()
        }),
        Err(Error::Limit)
    ));
    fs::write(path, &bytes[..1]).unwrap();
    assert!(matches!(item.read(Limits::default()), Err(Error::Changed)));
}

#[test]
fn rewind_offsets_count_decoded_bytes_and_never_surface_the_discarded_tail() {
    let root = profile();
    let first = "æ".repeat(8192);
    let prefix = header("parent", None) + &prompt(&first);
    let parent = prefix.clone() + &prompt("abandoned");
    let child = header("child", Some(prefix.len())) + &prompt("retained");
    let packed = frame(parent.as_bytes());
    assert!(packed.len() < prefix.len());
    fs::write(root.path().join("old.jsonl.zst"), &packed).unwrap();
    fs::write(root.path().join("new.jsonl.zst"), frame(child.as_bytes())).unwrap();
    let files = catalog(root.path());
    let by_id = |id: &str| {
        files
            .candidates
            .iter()
            .find(|f| f.key().session == id)
            .unwrap()
    };
    let prior = by_id("parent");
    let latest = by_id("child");
    let mut budget = Budget {
        stored: prior.bytes() + latest.bytes(),
        decoded: (prefix.len() + child.len()) as u64,
    };
    let limits = Limits::default();
    let full = budget.read_with_bases(latest, &[prior], limits).unwrap();
    assert_eq!(budget.decoded, 0);
    assert_eq!(full.messages.len(), 2);
    assert_eq!(full.messages[0].text, first);
    assert_eq!(full.messages[1].text, "retained");
    assert!(full.missing_base.is_none());
    assert!(matches!(
        latest.read_with_bases(
            &[prior],
            Limits {
                bytes: (prefix.len() + child.len()) as u64 - 1,
                ..limits
            }
        ),
        Err(Error::Limit)
    ));
    let mut short = Budget {
        stored: 1,
        decoded: 100_000,
    };
    assert!(matches!(
        short.read_with_bases(latest, &[prior], limits),
        Err(Error::Limit)
    ));
}

#[test]
fn a_valid_short_frame_cannot_satisfy_an_inherited_prefix() {
    let root = profile();
    let input = header("parent", None) + &prompt("first");
    fs::write(root.path().join("old.jsonl.zst"), frame(input.as_bytes())).unwrap();
    let next = header("child", Some(input.len() + 1)) + &prompt("second");
    fs::write(root.path().join("new.jsonl"), next).unwrap();
    let files = catalog(root.path());
    let by_id = |id: &str| {
        files
            .candidates
            .iter()
            .find(|f| f.key().session == id)
            .unwrap()
    };
    assert!(matches!(
        by_id("child").read_with_bases(&[by_id("parent")], Limits::default()),
        Err(Error::Base)
    ));
}

#[test]
fn corrupt_or_truncated_trailers_fail_even_after_valid_json() {
    let root = profile();
    let mut stream = frame(header("one", None).as_bytes());
    stream.extend(frame(prompt("visible").as_bytes()));
    *stream.last_mut().unwrap() ^= 1;
    fs::write(root.path().join("bad.jsonl.zst"), &stream).unwrap();
    fs::write(
        root.path().join("short.jsonl.zst"),
        &stream[..stream.len() - 1],
    )
    .unwrap();
    fs::write(root.path().join("broken.jsonl.zst"), b"invalid").unwrap();
    let files = catalog(root.path());
    assert_eq!(files.skipped.len(), 1);
    assert_eq!(files.skipped[0].1, Error::Encoding);
    assert_eq!(files.candidates.len() + files.superseded.len(), 2);
    let mut budget = Budget::new(4096);
    for item in files.candidates.iter().chain(&files.superseded) {
        let before = budget.stored;
        assert!(matches!(
            budget.read(item, Limits::default()),
            Err(Error::Encoding)
        ));
        assert!(budget.stored < before);
    }
}

#[test]
fn prefix_discovery_also_charges_decoded_bytes() {
    let root = profile();
    let large = header(&"x".repeat(16_384), None);
    let packed = frame(large.as_bytes());
    assert!(packed.len() < 512);
    fs::write(root.path().join("one.jsonl.zst"), &packed).unwrap();
    fs::write(root.path().join("two.jsonl.zst"), packed).unwrap();
    let files = discover(
        &root.path().canonicalize().unwrap(),
        Format::Codex,
        "profile",
        Discovery {
            bytes: 512,
            ..Discovery::default()
        },
    )
    .unwrap();
    assert!(files.candidates.is_empty());
    assert_eq!(files.skipped.len(), 1);
    assert_eq!(files.skipped[0].1, Error::Limit);
    assert!(files.truncated);
}
