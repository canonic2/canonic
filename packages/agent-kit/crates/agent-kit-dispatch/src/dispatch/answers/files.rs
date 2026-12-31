//! Attachment budgets, private storage handles and optional T3 rendering.
use super::{Answer, Error};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub struct Limits {
    pub count: usize,
    pub image: u64,
    pub images: u64,
    pub file: u64,
}

impl Limits {
    /// Select direct only for a verified transport supporting large files.
    /// Apply process, storage and request size limits separately.
    #[must_use]
    pub const fn t3(direct: bool) -> Self {
        const MIB: u64 = 1024 * 1024;
        Self {
            count: 100,
            image: 10 * MIB,
            images: 80 * MIB,
            file: if direct { 2048 * MIB } else { 50 * MIB },
        }
    }

    pub(super) fn check(&self, upload: &Upload, images: u64) -> Result<u64, Error> {
        if upload.name.is_empty()
            || upload.name.len() > 1024
            || upload.name.contains(char::is_control)
        {
            return Err(Error::Invalid);
        }
        match upload.kind {
            Kind::File if upload.bytes <= self.file => Ok(images),
            Kind::Image(_) if upload.bytes <= self.image => images
                .checked_add(upload.bytes)
                .filter(|n| *n <= self.images)
                .ok_or(Error::Limit),
            _ => Err(Error::Limit),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Image {
    Png,
    Jpeg,
    Gif,
    Webp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Image(Image),
}

/// Private host metadata. A display name never identifies a file.
pub struct Upload {
    pub name: String,
    pub kind: Kind,
    pub bytes: u64,
}

/// Opaque local identity. An abandoned upload cannot complete a retry.
#[derive(Clone)]
pub struct Ticket(pub(super) Arc<()>);

/// The host checks identity, type, size and readability on the actual
/// provider machine. Paths can use a different OS from the local client.
pub struct Verified {
    pub bytes: u64,
    pub kind: Kind,
    pub path: String,
    pub extracted: Option<String>,
}

pub(super) struct Slot<H> {
    pub ticket: Ticket,
    pub question: String,
    pub upload: Upload,
    pub handle: Option<H>,
}

impl<H> Slot<H> {
    pub(super) fn matches(&self, ticket: &Ticket) -> bool {
        Arc::ptr_eq(&self.ticket.0, &ticket.0)
    }
}

pub struct File<H> {
    pub question: String,
    pub upload: Upload,
    pub handle: H,
    pub verified: Verified,
}

fn quote(s: &str) -> Result<String, Error> {
    serde_json::to_string(s).map_err(|_| Error::Invalid)
}

impl<H> File<H> {
    pub(super) fn reference(&self) -> Result<String, Error> {
        let kind = match self.upload.kind {
            Kind::File => "file",
            Kind::Image(_) => "image",
        };
        let mut line = format!(
            "Attached {kind} {}: {}",
            quote(&self.upload.name)?,
            quote(&self.verified.path)?
        );
        if let Some(path) = self.verified.extracted.as_deref() {
            line.push_str(" (text extracted to: ");
            line.push_str(&quote(path)?);
            line.push(')');
        }
        Ok(line)
    }
}

pub(super) fn attach(answer: &mut Answer, block: String) {
    match answer {
        Answer::Text(text) => {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&block);
        }
        Answer::Options(values) => values.push(block),
    }
}
