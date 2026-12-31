//! Media hints for approved, bounded snapshots. A signature is a
//! decoder selection hint. It cannot certify a complete or safe file.
//! Only use extension fallback for display or when the host allows it.

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE},
};

/// Inspect only a bounded prefix of a padded or unpadded standard or
/// URL-safe payload. Supply the content after any data URL delimiter.
/// This never validates the rest of the payload or allocates its size.
#[must_use]
pub fn base64_prefix(encoded: &str) -> Option<&'static str> {
    let mut prefix: Vec<u8> = encoded
        .bytes()
        .take(256)
        .filter(|b| !b.is_ascii_whitespace())
        .take(88)
        .collect();
    // Only decode whole bytes. Permit missing final padding on short inputs.
    match prefix.len() % 4 {
        1 => {
            prefix.pop();
        }
        2 => prefix.extend_from_slice(b"=="),
        3 => prefix.push(b'='),
        _ => {}
    }
    let bytes = STANDARD
        .decode(&prefix)
        .or_else(|_| URL_SAFE.decode(&prefix))
        .ok()?;
    detect(&bytes)
}

const FORMATS: &[(&str, &str)] = &[
    ("pdf", "application/pdf"),
    ("txt", "text/plain"),
    ("csv", "text/csv"),
    ("md", "text/markdown"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("png", "image/png"),
    ("heic", "image/heic"),
    ("heif", "image/heif"),
    ("avif", "image/avif"),
    ("webp", "image/webp"),
    ("gif", "image/gif"),
    ("mov", "video/quicktime"),
    ("avi", "video/x-msvideo"),
    ("mp4", "video/mp4"),
    ("mkv", "video/x-matroska"),
    ("webm", "video/webm"),
    ("wav", "audio/wav"),
    ("flac", "audio/flac"),
    ("m4a", "audio/mp4"),
    ("aiff", "audio/aiff"),
    ("aif", "audio/aiff"),
    ("ogg", "audio/ogg"),
    ("mp3", "audio/mpeg"),
    ("aac", "audio/aac"),
];

/// Infer a media type from the final component of a local or remote path.
/// A leading dot on its own does not introduce an extension.
#[must_use]
pub fn from_name(path: &str) -> Option<&'static str> {
    let component = path.rsplit(['/', '\\']).next()?;
    let (stem, suffix) = component.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    FORMATS
        .iter()
        .find_map(|&(ext, mime)| ext.eq_ignore_ascii_case(suffix).then_some(mime))
}

/// Preferred Rust SDK suffix, without a dot. Ignore parameters and
/// normalize supported audio aliases. No path is created.
#[must_use]
pub fn extension(mime: &str) -> Option<&'static str> {
    let value = mime.split(';').next()?.trim();
    let alias = [
        ("audio/mp3", "mp3"),
        ("audio/m4a", "m4a"),
        ("audio/x-m4a", "m4a"),
        ("audio/webm", "webm"),
        ("audio/wave", "wav"),
        ("audio/x-wav", "wav"),
        ("audio/x-flac", "flac"),
    ];
    alias
        .iter()
        .find_map(|&(name, ext)| name.eq_ignore_ascii_case(value).then_some(ext))
        .or_else(|| {
            FORMATS
                .iter()
                .find_map(|&(ext, name)| name.eq_ignore_ascii_case(value).then_some(ext))
        })
}

/// Prefer a recognized signature to a filename hint.
#[must_use]
pub fn file(bytes: &[u8], path: &str) -> Option<&'static str> {
    detect(bytes).or_else(|| from_name(path))
}

fn mp4(tag: &[u8]) -> bool {
    tag.starts_with(b"mp4")
        || matches!(
            tag,
            b"avc1" | b"M4V " | b"f4v " | b"dash" | b"isom" | [b'i', b's', b'o', b'2'..=b'9']
        )
}

fn container(bytes: &[u8]) -> Option<&'static str> {
    // A prefix may end before the box. Inspect only complete brand
    // entries inside its declared extent, excluding the minor version.
    let size = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?);
    if !(12..=1024).contains(&size) || !size.is_multiple_of(4) {
        return None;
    }
    let major = bytes.get(8..12)?;
    let tail = &bytes[..bytes.len().min(usize::try_from(size).ok()?)];
    let (brands, _) = tail.get(16..).unwrap_or_default().as_chunks::<4>();
    match major {
        b"qt  " => Some("video/quicktime"),
        b"M4A " => Some("audio/mp4"),
        b"avif" | b"avis" => Some("image/avif"),
        b"mif1" | b"msf1" if brands.contains(b"avif") || brands.contains(b"avis") => {
            Some("image/avif")
        }
        b"mif1" | b"msf1" | b"heic" | b"heix" | b"hevc" | b"hevx" => Some("image/heic"),
        _ if mp4(major) || brands.iter().any(|brand| mp4(brand)) => Some("video/mp4"),
        _ => None,
    }
}

fn audio(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [b'I', b'D', b'3', 2..=4, ..] => Some("audio/mpeg"),
        [0xff, flags, _, ..] if flags & 0xf6 == 0xf0 => Some("audio/aac"),
        [0xff, flags, rates, ..]
            if flags & 0xe0 == 0xe0
                && flags & 0x18 != 8
                && matches!(flags & 0x06, 2 | 4)
                && rates & 0xf0 != 0xf0
                && rates & 0x0c != 0x0c =>
        {
            Some("audio/mpeg")
        }
        [b'f', b'L', b'a', b'C', 0 | 128, 0, 0, 34, ..] => Some("audio/flac"),
        _ => None,
    }
}

/// Identify a known file prefix, without inspecting more than 1024 bytes.
#[must_use]
pub fn detect(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', 13, 10, 26, 10, ..] => Some("image/png"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [b'%', b'P', b'D', b'F', b'-', ..] => Some("application/pdf"),
        [0x1a, 0x45, 0xdf, 0xa3, tail @ ..] => {
            let marker = b"\x42\x82\x88matroska";
            Some(
                if tail[..tail.len().min(60)]
                    .windows(marker.len())
                    .any(|v| v == marker)
                {
                    "video/x-matroska"
                } else {
                    "video/webm"
                },
            )
        }
        [b'O', b'g', b'g', b'S', 0, ..] => Some(if bytes.get(28..35) == Some(b"\x80theora") {
            "video/ogg"
        } else {
            "audio/ogg"
        }),
        _ => match (bytes.get(..4), bytes.get(8..12)) {
            (Some(b"RIFF"), Some(b"WEBP")) => Some("image/webp"),
            (Some(b"RIFF"), Some(b"WAVE")) => Some("audio/wav"),
            (Some(b"RIFF"), Some(b"AVI ")) => Some("video/x-msvideo"),
            (Some(b"FORM"), Some(b"AIFF" | b"AIFC")) => Some("audio/aiff"),
            _ if bytes.get(4..8) == Some(b"ftyp") => container(bytes).or_else(|| audio(bytes)),
            _ => audio(bytes),
        },
    }
}
