//! Host-reviewed attachments for a single Antigravity turn.
//! No file reference or description is added to the user's text.
//! Treat blocks as private, including the name and URI of a linked PDF.

use super::{Client, Result, Value, invalid, json, protocol};
use crate::relay::error;
use base64::{Engine as _, engine::general_purpose::STANDARD};

/// Decoded bytes. Wire limits, including JSON and base64, apply separately.
#[derive(Clone, Copy)]
pub struct Limits {
    pub image: usize,
    pub audio: usize,
    pub text: usize,
    pub media: usize,
    pub total: usize,
}

impl Default for Limits {
    fn default() -> Self {
        const MIB: usize = 1024 * 1024;
        Self {
            image: 10 * MIB,
            audio: 20 * MIB,
            text: MIB,
            media: 30 * MIB,
            total: 50 * MIB,
        }
    }
}

#[derive(Clone, Copy)]
pub enum Kind {
    Image,
    File,
    /// Keep folded clipboard text out of the prompt.
    Paste,
}

/// Metadata from one approved, regular file in the selected environment.
/// Check the file and its identity even when its bytes won't be embedded.
#[derive(Clone, Copy)]
pub struct File<'a> {
    pub kind: Kind,
    pub name: &'a str,
    pub uri: &'a str,
    pub mime: &'a str,
    pub size: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Skip {
    Paste,
    Format,
    Capability,
    Budget,
    Encoding,
}

/// The host decides whether to mention a skipped file or refuse the turn.
#[must_use]
pub enum Decision {
    Block(Value),
    Skipped(Skip),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Image,
    Audio,
    Pdf,
    Text,
}

fn format(file: File<'_>, mime: &str) -> Option<Format> {
    match file.kind {
        Kind::Paste => None,
        Kind::Image => matches!(
            mime,
            "image/jpeg" | "image/png" | "image/webp" | "image/bmp"
        )
        .then_some(Format::Image),
        Kind::File => match mime {
            "application/pdf" => Some(Format::Pdf),
            "audio/aac" | "audio/flac" | "audio/mp3" | "audio/mpeg" | "audio/mp4" | "audio/m4a"
            | "audio/x-m4a" | "audio/ogg" | "audio/wav" | "audio/x-wav" | "audio/webm" => {
                Some(Format::Audio)
            }
            "application/json"
            | "application/ld+json"
            | "application/javascript"
            | "application/typescript"
            | "application/xml"
            | "application/yaml"
            | "application/x-yaml"
            | "application/x-sh" => Some(Format::Text),
            _ if mime.starts_with("text/") || text_extension(file.name) => Some(Format::Text),
            _ => None,
        },
    }
}

fn text_extension(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "bash"
                | "c"
                | "cc"
                | "conf"
                | "cpp"
                | "cs"
                | "css"
                | "csv"
                | "diff"
                | "go"
                | "graphql"
                | "h"
                | "hpp"
                | "html"
                | "ini"
                | "java"
                | "js"
                | "jsx"
                | "json"
                | "jsonl"
                | "kt"
                | "less"
                | "log"
                | "md"
                | "mdx"
                | "mjs"
                | "cjs"
                | "patch"
                | "php"
                | "py"
                | "rb"
                | "rs"
                | "scss"
                | "sh"
                | "sql"
                | "svelte"
                | "swift"
                | "toml"
                | "ts"
                | "tsv"
                | "tsx"
                | "txt"
                | "vue"
                | "xml"
                | "yaml"
                | "yml"
                | "zsh"
        )
}

fn text(bytes: &[u8]) -> Option<String> {
    let value = match bytes {
        [0xff, 0xfe, body @ ..] | [0xfe, 0xff, body @ ..] => {
            let (words, tail) = body.as_chunks::<2>();
            if !tail.is_empty() {
                return None;
            }
            let word = if bytes[0] == 0xff {
                u16::from_le_bytes
            } else {
                u16::from_be_bytes
            };
            char::decode_utf16(words.iter().copied().map(word))
                .collect::<std::result::Result<String, _>>()
                .ok()?
        }
        _ => str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
            .ok()?
            .to_owned(),
    };
    (!value.contains('\0')).then_some(value)
}

fn image_mime<'a>(bytes: &[u8], declared: &'a str) -> &'a str {
    match bytes {
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [137, 80, 78, 71, 13, 10, 26, 10, ..] => "image/png",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        [b'B', b'M', ..] => "image/bmp",
        _ => declared,
    }
}

/// A per-turn budget. Start another batch for each follow-up.
pub struct Batch<'a> {
    caps: &'a Value,
    remaining: Limits,
}

impl<'a> Batch<'a> {
    /// # Errors
    /// Requires an initialized ACP v1 client.
    pub fn new(client: &'a Client, limits: Limits) -> Result<Self> {
        client.antigravity_capabilities()?;
        Ok(Self {
            caps: &client.ready()?["promptCapabilities"],
            remaining: limits,
        })
    }

    /// Load exactly the reviewed size from a bounded snapshot. A missing
    /// snapshot fails admission. Unsupported files and PDF links do not
    /// call the reader. Pass each accepted block to `Content::Block` in order.
    ///
    /// # Errors
    /// Refuses invalid metadata, unreadable or resized content and images
    /// exceeding the image or total allowance. No budget is consumed on error.
    pub fn admit<B: AsRef<[u8]>>(
        &mut self,
        file: File<'_>,
        read: impl FnOnce(usize) -> Option<B>,
    ) -> Result<Decision> {
        protocol::id(file.name)?;
        protocol::id(file.uri)?;
        if matches!(file.kind, Kind::Paste) {
            return Ok(Decision::Skipped(Skip::Paste));
        }
        let mime = file
            .mime
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let Some(kind) = format(file, &mime) else {
            return Ok(Decision::Skipped(Skip::Format));
        };
        let (cap, limit) = match kind {
            Format::Image => ("image", self.remaining.image),
            Format::Audio => ("audio", self.remaining.audio),
            Format::Text => ("embeddedContext", self.remaining.text),
            Format::Pdf => ("embeddedContext", self.remaining.total),
        };
        if self.caps[cap] != true {
            return Ok(Decision::Skipped(Skip::Capability));
        }
        let media = matches!(kind, Format::Image | Format::Audio);
        if media && file.size <= limit && file.size > self.remaining.media {
            return Ok(Decision::Skipped(Skip::Budget));
        }
        if file.size > limit || file.size > self.remaining.total {
            return if kind == Format::Image {
                Err(error(
                    "agent_capacity",
                    "Image exceeds attachment allowance",
                ))
            } else {
                Ok(Decision::Skipped(Skip::Budget))
            };
        }
        let block = if kind == Format::Pdf {
            json!({"type":"resource_link","uri":file.uri,"name":file.name,"mimeType":mime,"size":file.size})
        } else {
            let data = read(file.size).ok_or_else(invalid)?;
            let bytes = data.as_ref();
            if bytes.len() != file.size {
                return Err(invalid());
            }
            if media {
                let mime = if kind == Format::Image {
                    image_mime(bytes, &mime)
                } else {
                    &mime
                };
                let mut block = json!({"type":cap,"mimeType":mime});
                block["data"] = Value::String(STANDARD.encode(bytes));
                block
            } else {
                let Some(value) = text(bytes) else {
                    return Ok(Decision::Skipped(Skip::Encoding));
                };
                json!({"type":"resource","resource":{"uri":file.uri,"mimeType":mime,"text":value}})
            }
        };
        self.remaining.total -= file.size;
        if media {
            self.remaining.media -= file.size;
        }
        Ok(Decision::Block(block))
    }
}
