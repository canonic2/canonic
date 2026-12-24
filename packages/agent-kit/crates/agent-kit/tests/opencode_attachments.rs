#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    attachments::{Attachment, Entry, MAX_BYTES, Request, Snapshot, Visible},
    tools::Error,
};
use serde_json::json;
use std::path::PathBuf;

#[path = "opencode_attachments/command.rs"]
mod command;
#[path = "opencode_attachments/media.rs"]
mod media;

fn inline(uri: &str) -> Result<Attachment, Error> {
    Attachment::admit(&json!({"uri":uri}), MAX_BYTES, |_, _| {
        panic!("unexpected lookup")
    })
}

fn file_uri() -> String {
    let dir = if cfg!(windows) { "C:/" } else { "/" };
    url::Url::from_file_path(PathBuf::from(dir).join("notes here"))
        .expect("file URI")
        .to_string()
}

#[test]
fn input_is_admitted_from_the_actual_bytes_and_preserves_reviewed_metadata() {
    let item = Attachment::admit(
        &json!({
            "uri":"data:image/png;base64,SGVsbG8=",
            "name":"logo.png","description":"supplied","mention":{"start":0,"end":2,"text":"@a"}
        }),
        5,
        |_, _| panic!("no files"),
    )
    .unwrap();
    assert!(matches!(item.visible(|_| false), Visible::Text("Hello")));
    let record = item.record();
    assert_eq!(record["name"], "logo.png");
    assert_eq!(record["mime"], "text/plain");
    assert_eq!(record["source"], json!({"type":"inline"}));
    assert_eq!(record["mention"]["text"], "@a");
    assert_eq!(record["data"], "SGVsbG8=");
    assert!(matches!(
        inline("data:,a+b%20c").unwrap().visible(|_| false),
        Visible::Text("a+b c")
    ));
    assert!(matches!(
        inline("data:image/svg+xml,%3Csvg%2F%3E")
            .unwrap()
            .visible(|_| false),
        Visible::Text("<svg/>")
    ));
    assert!(matches!(
        inline("data:text/plain,%00%FF").unwrap().visible(|_| true),
        Visible::Omit
    ));
    let document = inline("data:,%25PDF-1").unwrap();
    assert!(matches!(
        document.visible(|_| false),
        Visible::Unsupported("application/pdf")
    ));
    assert!(matches!(
        document.visible(|mime| mime == "application/pdf"),
        Visible::Media {
            bytes: b"%PDF-1",
            ..
        }
    ));
}

#[test]
fn one_based_ranges_and_immediate_directory_names_use_the_authorized_snapshot() {
    let uri = file_uri();
    let input = json!({"uri":format!("{uri}?start=2&end=3")});
    let item = Attachment::admit(&input, 40, |request, limit| {
        let Request::File(path) = request else {
            panic!("file required")
        };
        assert!(path.is_absolute() && path.ends_with("notes here"));
        assert_eq!(limit, 40);
        Ok(Snapshot::Bytes("1\r\n2\r\n三\n4".as_bytes().to_vec()))
    })
    .unwrap();
    assert!(matches!(
        item.visible(|_| false),
        Visible::Text("2\r\n三\n")
    ));
    let directory = Attachment::admit(&json!({"uri":uri}), 40, |_, _| {
        Ok(Snapshot::Directory(vec![
            Entry {
                name: "sub".into(),
                directory: true,
            },
            Entry {
                name: "file".into(),
                directory: false,
            },
        ]))
    })
    .unwrap();
    assert!(matches!(
        directory.visible(|_| false),
        Visible::Directory("sub/\nfile")
    ));
    assert!(
        Attachment::admit(&json!({"uri":uri}), 40, |_, _| Ok(Snapshot::Directory(
            vec![Entry {
                name: "sub/file".into(),
                directory: false
            }]
        )))
        .is_err()
    );
    assert!(Attachment::admit(&input, 40, |_, _| Ok(Snapshot::Bytes(b"GIF89a".to_vec()))).is_err());
    assert!(Attachment::admit(&input, 40, |_, _| Ok(Snapshot::Directory(vec![]))).is_err());
}

#[test]
fn external_bodies_need_authorization_and_all_sources_obey_decoded_byte_caps() {
    let input = json!({"uri":"media:message","source":{"type":"uri","uri":"file:///untrusted"}});
    let item = Attachment::admit(&input, 9, |request, _| {
        assert!(matches!(request, Request::Media("media:message")));
        Ok(Snapshot::Bytes(b"ok".to_vec()))
    })
    .unwrap();
    assert!(matches!(item.visible(|_| false), Visible::Text("ok")));
    assert!(matches!(
        Attachment::admit(&input, 9, |_, _| Err(Error::Target)),
        Err(Error::Target)
    ));
    assert!(matches!(
        Attachment::admit(&input, 1, |_, _| Ok(Snapshot::Bytes(vec![1, 2]))),
        Err(Error::Limit)
    ));
    for uri in ["data:text/plain;base64,SGVsbG8=", "data:,hello"] {
        assert!(matches!(
            Attachment::admit(&json!({"uri":uri}), 4, |_, _| panic!("unexpected file")),
            Err(Error::Limit)
        ));
    }
    for uri in [
        "https://example.com/",
        "file:relative",
        "file://remote/share",
        "data:,bad%",
        "data:;base64,###",
        "media:",
    ] {
        assert!(inline(uri).is_err());
    }
    for query in [
        "?start=0",
        "?start=-2",
        "?start=1&start=2",
        "?start=4&end=2",
        "#secret",
    ] {
        assert!(inline(&format!("{}{query}", file_uri())).is_err());
    }
}

#[cfg(feature = "opencode-images")]
mod images {
    use super::{Attachment, Error, MAX_BYTES, Snapshot, Visible, inline, json};
    use canonic_agent_kit::opencode::{
        attachments::images::Policy,
        config::{Layer, Settings},
        policy::Source,
        tools::read::{Content, Limits},
    };
    use image::{DynamicImage, ImageFormat};
    use std::{borrow::Cow, io::Cursor};

    const MEMORY: u64 = 16 * 1024 * 1024;

    fn encoded(format: ImageFormat) -> Vec<u8> {
        let image = DynamicImage::new_rgb8(80, 40);
        let mut cursor = Cursor::new(Vec::new());
        image
            .write_to(&mut cursor, format)
            .expect("fixture encoding");
        cursor.into_inner()
    }

    #[test]
    fn four_input_types_keep_their_bytes_when_small_and_share_processing_with_reads() {
        let base = Policy::preset();
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
        ] {
            let data = encoded(format);
            let Content::Media { mime, bytes } = Limits::opencode().read(&data, 1, 1).unwrap()
            else {
                panic!("media expected")
            };
            let original = base.process(bytes, MEMORY).unwrap();
            assert_eq!(mime, original.mime);
            assert!(matches!(original.bytes, Cow::Borrowed(_)));
            let policy = Policy {
                width: 30,
                height: 10,
                ..base
            };
            let reduced = policy.process(bytes, MEMORY).unwrap();
            assert_eq!(reduced.mime, "image/png");
            let result = image::load_from_memory(&reduced.bytes).unwrap();
            assert_eq!((result.width(), result.height()), (20, 10));
            let mut item = Attachment::admit(&json!({"uri":"media:example"}), MAX_BYTES, |_, _| {
                Ok(Snapshot::Bytes(data.clone()))
            })
            .unwrap();
            item.normalize(&policy, MEMORY).unwrap();
            assert!(
                matches!(item.visible(|_|true),Visible::Media{mime:"image/png",bytes} if bytes==reduced.bytes.as_ref())
            );
        }
    }

    #[test]
    fn configuration_and_encoded_size_can_refuse_conversion_without_mutating_input() {
        let settings=Settings::resolve([Layer::parse(Source::Global,r#"{"media":{"image":{"auto_resize":false,"max_width":12,"max_height":100,"max_base64_bytes":5000}}}"#).unwrap()]).unwrap();
        let policy = Policy::configured(&settings).unwrap();
        assert_eq!(
            (policy.width, policy.height, policy.encoded_bytes),
            (12, 100, 5000)
        );
        assert!(!policy.resize);
        let original = encoded(ImageFormat::Png);
        let mut item = Attachment::admit(&json!({"uri":"media:example"}), MAX_BYTES, |_, _| {
            Ok(Snapshot::Bytes(original.clone()))
        })
        .unwrap();
        let before = item.record();
        assert_eq!(item.normalize(&policy, MEMORY), Err(Error::Limit));
        assert_eq!(before, item.record());
        let mut sized = Policy {
            resize: false,
            encoded_bytes: original.len().div_ceil(3) * 4,
            ..Policy::preset()
        };
        assert!(sized.process(&original, MEMORY).is_ok());
        sized.encoded_bytes -= 1;
        assert!(matches!(
            sized.process(&original, MEMORY),
            Err(Error::Limit)
        ));
        sized.resize = true;
        sized.encoded_bytes = 4;
        assert!(matches!(
            sized.process(&original, MEMORY),
            Err(Error::Limit)
        ));
        assert!(Policy::preset().process(&original, 10).is_err());
        let mut fake = inline("data:,GIF89a").unwrap();
        assert!(fake.normalize(&Policy::preset(), MEMORY).is_err());
    }
}
