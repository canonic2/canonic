//! Attachment accounting and capability checks at the ACP wire boundary.
use super::{Content, connected, json, relay, reply};
use canonic_agent_kit::acp::antigravity::attachments::{Batch, Decision, File, Kind, Limits, Skip};

const FILE: File<'static> = File {
    kind: Kind::File,
    name: "sample.RS",
    uri: "file:///selected/sample.RS",
    mime: "application/octet-stream",
    size: 4,
};

fn unread(_: usize) -> Option<Vec<u8>> {
    panic!("attachment contents were requested")
}

#[test]
fn utf8_and_bom_marked_utf16_share_an_explicit_resource_without_rewriting_the_turn() {
    let mut c = connected(json!({"promptCapabilities":{"embeddedContext":true}}));
    for bytes in [
        &b"\xef\xbb\xbfA\xc2\xa2"[..],
        b"\xff\xfeA\0\xa2\0",
        b"\xfe\xff\0A\0\xa2",
    ] {
        let mut batch = Batch::new(&c, Limits::default()).unwrap();
        let file = File {
            size: bytes.len(),
            ..FILE
        };
        let Decision::Block(b) = batch
            .admit(file, |size| {
                assert_eq!(size, bytes.len());
                Some(bytes)
            })
            .unwrap()
        else {
            panic!("missing text")
        };
        let frame = c
            .prompt("s", &[Content::Text(" check "), Content::Block(&b)])
            .unwrap();
        assert_eq!(
            frame["params"]["prompt"],
            json!([{"type":"text","text":" check "},
            {"type":"resource","resource":{"uri":file.uri,"mimeType":file.mime,"text":"A¢"}}])
        );
        reply(&mut c, &frame, json!({"stopReason":"end_turn"}));
    }
}

#[test]
fn unread_ineligible_pastes_and_bad_encodings_leave_the_budget_for_a_link() {
    let c = connected(json!({"promptCapabilities":{"embeddedContext":true}}));
    let mut batch = Batch::new(
        &c,
        Limits {
            total: 4,
            ..Limits::default()
        },
    )
    .unwrap();
    let pdf = File {
        name: "doc.pdf",
        mime: "Application/PDF; param=x",
        uri: "file:///selected/doc.pdf",
        ..FILE
    };
    for (file, skip) in [
        (
            File {
                kind: Kind::Paste,
                ..FILE
            },
            Skip::Paste,
        ),
        (File { size: 5, ..FILE }, Skip::Budget),
        (
            File {
                mime: "audio/mpeg",
                ..FILE
            },
            Skip::Capability,
        ),
        (
            File {
                name: "movie.mp4",
                mime: "video/mp4",
                ..FILE
            },
            Skip::Format,
        ),
        (
            File {
                name: "a.gif",
                kind: Kind::Image,
                mime: "image/gif",
                ..FILE
            },
            Skip::Format,
        ),
    ] {
        assert!(
            matches!(batch.admit(file,unread).unwrap(),Decision::Skipped(reason) if reason==skip)
        );
    }
    for bytes in [&b"\xff\xfeA"[..], b"\xf0", b"a\0b", b"\xfe\xff\xd8\0"] {
        assert!(matches!(
            batch
                .admit(
                    File {
                        size: bytes.len(),
                        ..FILE
                    },
                    |_| Some(bytes)
                )
                .unwrap(),
            Decision::Skipped(Skip::Encoding)
        ));
    }
    assert!(batch.admit(FILE, |_| Some(b"grown")).is_err());
    assert!(batch.admit(FILE, |_| None::<Vec<u8>>).is_err());
    let Decision::Block(b) = batch.admit(pdf, unread).unwrap() else {
        panic!("missing PDF")
    };
    assert_eq!(
        b,
        json!({"type":"resource_link","name":"doc.pdf","uri":pdf.uri,"size":4,"mimeType":"application/pdf"})
    );
    assert!(matches!(
        batch.admit(FILE, unread).unwrap(),
        Decision::Skipped(Skip::Budget)
    ));
}

#[test]
fn audio_and_images_share_media_but_text_only_counts_towards_total() {
    let c =
        connected(json!({"promptCapabilities":{"image":true,"audio":true,"embeddedContext":true}}));
    let mut batch = Batch::new(
        &c,
        Limits {
            image: 4,
            audio: 4,
            text: 4,
            media: 8,
            total: 12,
        },
    )
    .unwrap();
    let image = File {
        kind: Kind::Image,
        name: "photo.png",
        mime: "image/png",
        ..FILE
    };
    let audio = File {
        mime: "Audio/X-WAV; quality=high",
        ..FILE
    };
    assert!(batch.admit(File { size: 5, ..image }, unread).is_err());
    assert!(matches!(
        batch.admit(File { size: 5, ..audio }, unread).unwrap(),
        Decision::Skipped(Skip::Budget)
    ));
    let Decision::Block(photo) = batch.admit(image, |_| Some(b"\xff\xd8\xffx")).unwrap() else {
        panic!("missing image")
    };
    assert_eq!(
        photo,
        json!({"type":"image","mimeType":"image/jpeg","data":"/9j/eA=="})
    );
    let Decision::Block(sound) = batch.admit(audio, |_| Some(b"abcd")).unwrap() else {
        panic!("missing audio")
    };
    assert_eq!(
        sound,
        json!({"type":"audio","mimeType":"audio/x-wav","data":"YWJjZA=="})
    );
    assert!(matches!(
        batch.admit(image, unread).unwrap(),
        Decision::Skipped(Skip::Budget)
    ));
    assert!(matches!(
        batch.admit(FILE, |_| Some(b"code")).unwrap(),
        Decision::Block(_)
    ));
    assert!(matches!(
        batch.admit(FILE, unread).unwrap(),
        Decision::Skipped(Skip::Budget)
    ));
    let mut batch = Batch::new(
        &c,
        Limits {
            total: 3,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(batch.admit(image, unread).is_err());
}

#[test]
fn only_outbound_prompt_frames_can_use_a_higher_budget() {
    let mut c = connected(json!({"promptCapabilities":{}}));
    let large = "a".repeat(relay::FRAME_BYTES);
    let payload = [Content::Text(&large)];
    assert!(c.prompt("s", &payload).is_err());
    c.set_prompt_limit(Some(2 * relay::FRAME_BYTES));
    assert!(
        c.receive(json!({"jsonrpc":"2.0","method":"example","params":{"text":large}}))
            .is_err()
    );
    let first = c.prompt("s", &payload).unwrap();
    reply(&mut c, &first, json!({"stopReason":"end_turn"}));
    let framed = serde_json::to_vec(&first).unwrap().len() + 1;
    c.set_prompt_limit(Some(framed - 1));
    assert!(c.prompt("s", &payload).is_err());
    c.set_prompt_limit(Some(framed));
    let second = c.prompt("s", &payload).unwrap();
    reply(&mut c, &second, json!({"stopReason":"end_turn"}));
    c.set_prompt_limit(None);
    assert!(c.prompt("s", &payload).is_err());
}
