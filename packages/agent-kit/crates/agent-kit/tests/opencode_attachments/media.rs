use super::{Attachment, MAX_BYTES, Snapshot, Visible, json};
use canonic_agent_kit::opencode::{
    media,
    tools::{Error, read::Limits},
};

#[test]
fn approved_audio_needs_a_supported_model_and_cannot_be_selected_as_text() {
    let data = b"RIFF\x00\x00\x00\x00WAVE";
    let item = Attachment::admit(
        &json!({"uri":"media:item","mime":"text/plain"}),
        MAX_BYTES,
        |_, _| Ok(Snapshot::Bytes(data.to_vec())),
    )
    .unwrap();
    assert_eq!(item.record()["mime"], "audio/wav");
    assert!(matches!(
        Limits::opencode().read(data, 1, 1),
        Err(Error::Binary)
    ));
    assert!(matches!(
        item.visible(|_| false),
        Visible::Unsupported("audio/wav")
    ));
    assert!(
        matches!(item.visible(|kind|kind=="audio/wav"), Visible::Media{bytes,..} if bytes==data)
    );
}

#[test]
fn short_prefixes_and_paths_respect_content_boundaries() {
    for input in [
        b"GIF8".as_slice(),
        b"GIF81a",
        b"%PDF",
        b"fLaC",
        b"fLaC\x01\0\0\x22",
        b"fLaC\x80\0\0\x21",
        b"\xff\xfe\0",
        b"ID3\x05",
        b"\xff\xfb\xff",
        b"\xff\xfc\x0c",
        b"OggS\x01",
    ] {
        assert_eq!(media::detect(input), None);
    }
    for path in [
        "plain",
        "foo.",
        ".pdf",
        "foo.m4a/no_extension",
        r"foo.png\.pdf",
        "sound.constructor",
    ] {
        assert_eq!(media::from_name(path), None);
    }
    assert_eq!(media::file(b"GIF89a", r"work\notes.jpg"), Some("image/gif"));
    assert_eq!(media::file(b"note", r"work\file.Md"), Some("text/markdown"));
    assert_eq!(media::from_name(".record.AIFF"), Some("audio/aiff"));
    assert_eq!(media::extension(" AUDIO/X-WAV ; rate=1"), Some("wav"));
    assert_eq!(media::extension("audio/aiff"), Some("aiff"));
    assert_eq!(media::extension("image/jpeg"), Some("jpg"));
    assert_eq!(media::extension("constructor"), None);
}

#[test]
fn partial_brand_boxes_exclude_minor_versions_and_bytes_beyond_the_declared_size() {
    let classify = |size: u32, contents: &[u8]| {
        let mut header = size.to_be_bytes().to_vec();
        header.extend_from_slice(b"ftyp");
        header.extend_from_slice(contents);
        media::detect(&header)
    };
    for size in [0, 8, 13, 15, 1028, u32::MAX] {
        assert_eq!(classify(size, b"isom"), None);
    }
    for brand in [
        b"isom", b"mp42", b"iso9", b"avc1", b"dash", b"M4V ", b"f4v ",
    ] {
        assert_eq!(classify(1024, brand), Some("video/mp4"));
    }
    assert_eq!(classify(12, b"iso1"), None);
    assert_eq!(classify(16, b"zzzzisommp42"), None);
    assert_eq!(classify(20, b"zzzz0000mp4"), None);
    assert_eq!(classify(20, b"zzzz0000mp42"), Some("video/mp4"));
    assert_eq!(classify(20, b"mif10000avis"), Some("image/avif"));
    assert_eq!(classify(16, b"mif10000avis"), Some("image/heic"));
    assert_eq!(classify(12, b"M4A "), Some("audio/mp4"));
    assert_eq!(classify(12, b"qt  "), Some("video/quicktime"));
}

#[test]
fn folded_base64_can_identify_a_late_matroska_doctype_without_decoding_the_body() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut prefix = vec![0x1a, 0x45, 0xdf, 0xa3];
    prefix.resize(53, 0);
    prefix.extend_from_slice(b"\x42\x82\x88matroska");
    assert_eq!(prefix.len(), 64);
    let sample = STANDARD.encode(prefix);
    let folded = format!("{}\r\n{}", &sample[..40], &sample[40..]);
    assert_eq!(media::base64_prefix(&folded), Some("video/x-matroska"));
    assert_eq!(
        media::base64_prefix(&format!("{}{}", " ".repeat(256), sample)),
        None
    );
    assert_eq!(media::base64_prefix("!invalid"), None);
    assert_eq!(media::base64_prefix("_9j_"), Some("image/jpeg"));
    assert_eq!(media::base64_prefix("JVBERi0"), Some("application/pdf"));
}

#[test]
fn known_media_prefixes_match_the_native_sdk() {
    for (prefix, kind) in [
        (b"GIF87a".as_slice(), "image/gif"),
        (b"%PDF-1.7", "application/pdf"),
        (b"RIFF1234AVI ", "video/x-msvideo"),
        (b"FORM1234AIFC", "audio/aiff"),
        (b"\x1a\x45\xdf\xa3", "video/webm"),
        (b"\x1a\x45\xdf\xa3\x42\x82\x88matroska", "video/x-matroska"),
        (b"ID3\x03", "audio/mpeg"),
        (b"\xff\xfb\x90", "audio/mpeg"),
        (b"\xff\xf1\x50", "audio/aac"),
        (b"fLaC\x80\0\0\x22", "audio/flac"),
        (b"OggS\0", "audio/ogg"),
    ] {
        assert_eq!(media::detect(prefix), Some(kind));
        #[cfg(feature = "opencode-ai")]
        assert_eq!(
            canonic_agent_kit::opencode::ai::sdk::detect_media_type(prefix),
            Some(kind)
        );
    }
    let mut video = b"OggS".to_vec();
    video.resize(28, 0);
    video.extend_from_slice(b"\x80theora");
    assert_eq!(media::detect(&video), Some("video/ogg"));
}
