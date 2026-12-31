//! Private attachments. The application owns content checks, rendering
//! and any storage outside this in-memory review.
use super::Error;
use std::{io::Read, time::Duration};

const MESSAGE_BYTES: usize = 10 * 1024 * 1024;

#[derive(Clone, Copy)]
pub struct Limits {
    pub lifetime: Duration,
    /// Maximum UTF-8 bytes per message, excluding file data.
    pub text_bytes: usize,
    pub files: usize,
    /// Combined file bytes per message.
    pub message_bytes: usize,
    /// Combined file bytes across unapproved messages.
    pub pending_bytes: usize,
    /// Maximum number of unapproved messages.
    pub pending: usize,
}

impl Limits {
    /// Optional guest link defaults, using binary mebibytes. The host
    /// selects text and queue limits and can override every field.
    #[must_use]
    pub const fn t3(text_bytes: usize, pending: usize) -> Self {
        Self {
            lifetime: Duration::from_hours(24),
            files: 4,
            message_bytes: MESSAGE_BYTES,
            pending_bytes: 2 * MESSAGE_BYTES,
            text_bytes,
            pending,
        }
    }
}

pub struct File {
    /// Display metadata only. Never use as a local path.
    pub name: Box<str>,
    /// Untrusted media type. Verify before rendering.
    pub media_type: Box<str>,
    pub bytes: Box<[u8]>,
}

fn metadata(name: &str, media_type: &str) -> Result<(), Error> {
    if name.trim().is_empty()
        || (name.len() > 512 && name.encode_utf16().take(256).count() > 255)
        || name.contains(char::is_control)
        || name.contains(['/', '\\'])
        || matches!(name, "." | "..")
        || media_type.len() > 256
        || media_type.contains(char::is_control)
    {
        return Err(Error::Limit);
    }
    Ok(())
}

impl File {
    /// Read a T3 guest upload under the remaining message budget. Clean
    /// the display name, normalize the media type and check an advertised
    /// image's header. The host still validates the complete file before use.
    ///
    /// # Errors
    /// Rejects empty files, unsupported image types, header mismatches,
    /// oversized uploads and failed reads.
    pub fn read_t3(
        name: &str,
        media_type: &str,
        reader: impl Read,
        remaining: usize,
    ) -> Result<Self, Error> {
        let kind = media_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let mime = match kind.as_str() {
            "image/jpg" => "image/jpeg",
            s if s.starts_with("image/") => s,
            s if s.is_empty() || s.encode_utf16().count() > 100 => "application/octet-stream",
            s => s,
        };
        let fallback = if mime.starts_with("image/") {
            "image"
        } else {
            "file"
        };
        let label = label(name, fallback);
        let file = Self::read(&label, mime, reader, remaining.min(MESSAGE_BYTES))?;
        if !file.supported() {
            return Err(Error::Limit);
        }
        Ok(file)
    }

    fn supported(&self) -> bool {
        let bytes = &self.bytes;
        match self.media_type.as_ref() {
            "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
            "image/gif" => bytes.starts_with(b"GIF8"),
            "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
            kind => !kind.to_ascii_lowercase().trim().starts_with("image/") && !bytes.is_empty(),
        }
    }

    /// Read outside the conversation lock. Pass the remaining upload budget,
    /// including earlier files. A failed read never produces a partial file.
    ///
    /// # Errors
    /// Refuses invalid metadata, I/O failures and oversized inputs.
    pub fn read(
        name: &str,
        media_type: &str,
        reader: impl Read,
        remaining: usize,
    ) -> Result<Self, Error> {
        metadata(name, media_type)?;
        let limit = u64::try_from(remaining)
            .ok()
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::Limit)?;
        let mut bytes = Vec::new();
        reader
            .take(limit)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Read)?;
        if bytes.len() > remaining {
            return Err(Error::Limit);
        }
        Ok(Self {
            name: name.into(),
            media_type: media_type.into(),
            bytes: bytes.into_boxed_slice(),
        })
    }
}

fn label(name: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut units = 0;
    for c in name.chars() {
        let c = if c.is_control()
            || matches!(c,'/'|'\\'|'\u{61c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        {
            '_'
        } else {
            c
        };
        if out.is_empty() && c.is_whitespace() {
            continue;
        }
        units += c.len_utf16();
        if units > 255 {
            break;
        }
        out.push(c);
    }
    match out.trim_end() {
        "" | "." | ".." => fallback.to_owned(),
        s => s.to_owned(),
    }
}

pub struct Message {
    pub text: Box<str>,
    pub files: Box<[File]>,
}

impl Message {
    /// Prepare a trimmed guest message with the T3 text and file budgets.
    /// Read each upload with [`File::read_t3`] before calling this method.
    /// Use [`Limits::t3`] with 12,000 UTF-8 bytes and three pending
    /// requests to accommodate all 4,000 UTF-16 units.
    ///
    /// # Errors
    /// Rejects empty messages and excess text or files.
    pub fn t3(text: &str, files: Box<[File]>) -> Result<Self, Error> {
        let text = text.trim();
        if text.encode_utf16().take(4001).count() > 4000
            || files.len() > 4
            || files
                .iter()
                .any(|f| !f.supported() || label(&f.name, "file") != f.name.as_ref())
        {
            return Err(Error::Limit);
        }
        let message = Self {
            text: text.into(),
            files,
        };
        message.validate(Limits::t3(12_000, 3))?;
        Ok(message)
    }

    pub(super) fn file_bytes(&self) -> usize {
        self.files.iter().map(|file| file.bytes.len()).sum()
    }

    pub(super) fn validate(&self, limits: Limits) -> Result<usize, Error> {
        if self.text.len() > limits.text_bytes
            || self.files.len() > limits.files
            || (self.text.trim().is_empty() && self.files.is_empty())
        {
            return Err(Error::Limit);
        }
        let mut size = 0usize;
        for file in &self.files {
            metadata(&file.name, &file.media_type)?;
            size = size.checked_add(file.bytes.len()).ok_or(Error::Limit)?;
            if size > limits.message_bytes {
                return Err(Error::Limit);
            }
        }
        Ok(size)
    }
}
