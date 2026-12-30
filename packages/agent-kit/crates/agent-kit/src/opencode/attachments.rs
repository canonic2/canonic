//! Admission for one prompt attachment. The host authorizes each local
//! path and every stored reference in its original account and session.
//! No network access, directory walking or disclosure is implicit.
use super::{media, tools::Error};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::path::Path;

pub mod command;
#[cfg(feature = "opencode-images")]
pub mod images;
mod uri;

/// The preset applies per item. Clients may impose smaller batch limits.
pub const MAX_BYTES: usize = 20 * 1024 * 1024;

pub enum Request<'a> {
    File(&'a Path),
    /// The full opaque reference from a message. Check access and verify
    /// content before returning bytes.
    Media(&'a str),
}

pub enum Snapshot {
    Bytes(Vec<u8>),
    /// Immediate, approved names in presentation order.
    Directory(Vec<Entry>),
}

pub struct Entry {
    pub name: String,
    pub directory: bool,
}

pub struct Attachment {
    metadata: Value,
    mime: &'static str,
    data: Vec<u8>,
}

pub enum Visible<'a> {
    Text(&'a str),
    Directory(&'a str),
    Media {
        mime: &'static str,
        bytes: &'a [u8],
    },
    /// The application chooses a user-visible description, if any.
    Unsupported(&'static str),
    Omit,
}

fn listing(entries: Vec<Entry>, limit: usize) -> Result<Vec<u8>, Error> {
    let mut result = Vec::new();
    for entry in entries {
        if matches!(entry.name.as_str(), "" | "." | "..")
            || entry.name.contains(['\0', '/', '\\', '\r', '\n'])
        {
            return Err(Error::Input);
        }
        let cost =
            entry.name.len() + usize::from(entry.directory) + usize::from(!result.is_empty());
        if cost > limit - result.len() {
            return Err(Error::Limit);
        }
        if !result.is_empty() {
            result.push(b'\n');
        }
        result.extend_from_slice(entry.name.as_bytes());
        if entry.directory {
            result.push(b'/');
        }
    }
    Ok(result)
}

impl Attachment {
    /// Resolve the public file input shape before committing a prompt.
    /// A host must bound the input JSON, names and total number of items.
    /// Validate mentions against the original text before displaying them.
    ///
    /// # Errors
    /// Rejects invalid descriptors, unknown schemes, denied resources,
    /// line selections on media and content exceeding the byte limit.
    pub fn admit(
        input: &Value,
        limit: usize,
        read: impl FnOnce(Request<'_>, usize) -> Result<Snapshot, Error>,
    ) -> Result<Self, Error> {
        let raw = input["uri"].as_str().ok_or(Error::Input)?;
        let mut metadata = json!({});
        for key in ["name", "description"] {
            if let Some(value) = input.get(key) {
                metadata[key] = json!(value.as_str().ok_or(Error::Input)?);
            }
        }
        if let Some(mention) = input.get("mention") {
            let start = mention["start"].as_u64().ok_or(Error::Input)?;
            let end = mention["end"].as_u64().ok_or(Error::Input)?;
            if start > end || !mention["text"].is_string() {
                return Err(Error::Input);
            }
            metadata["mention"] = json!({"start":start,"end":end,"text":mention["text"]});
        }
        let source = match input.get("source") {
            Some(src) => match src["type"].as_str() {
                Some("inline") => json!({"type":"inline"}),
                Some("uri") => json!({"type":"uri","uri":src["uri"].as_str().ok_or(Error::Input)?}),
                _ => return Err(Error::Input),
            },
            None if raw
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case("data:")) =>
            {
                json!({"type":"inline"})
            }
            None => json!({"type":"uri","uri":raw}),
        };
        metadata["source"] = source;
        let (snapshot, selection) = uri::load(raw, limit, read)?;
        match snapshot {
            Snapshot::Directory(entries) => {
                if selection.is_some() {
                    return Err(Error::Input);
                }
                Ok(Self {
                    metadata,
                    mime: "inode/directory",
                    data: listing(entries, limit)?,
                })
            }
            Snapshot::Bytes(mut data) => {
                if data.len() > limit {
                    return Err(Error::Limit);
                }
                let mime = media::detect(&data).unwrap_or_else(|| {
                    if !data.contains(&0) && std::str::from_utf8(&data).is_ok() {
                        "text/plain"
                    } else {
                        "application/octet-stream"
                    }
                });
                if let Some(lines) = selection {
                    if mime != "text/plain" {
                        return Err(Error::Input);
                    }
                    data = lines.select(&data);
                }
                Ok(Self {
                    metadata,
                    mime,
                    data,
                })
            }
        }
    }

    /// Serialize the admitted bytes for local history. Keep this private,
    /// including any source metadata supplied by the client.
    #[must_use]
    pub fn record(&self) -> Value {
        let mut record = self.metadata.clone();
        record["mime"] = json!(self.mime);
        record["data"] = Value::String(STANDARD.encode(&self.data));
        record
    }

    /// Name and description are untrusted presentation metadata.
    #[must_use]
    pub fn metadata(&self) -> &Value {
        &self.metadata
    }

    /// Choose a model representation. Pass the model's allowed media
    /// types. Normalize supported images before handing them to a model.
    #[must_use]
    pub fn visible(&self, accept: impl FnOnce(&str) -> bool) -> Visible<'_> {
        match self.mime {
            "text/plain" => std::str::from_utf8(&self.data).map_or(Visible::Omit, Visible::Text),
            "inode/directory" => {
                std::str::from_utf8(&self.data).map_or(Visible::Omit, Visible::Directory)
            }
            "application/octet-stream" => Visible::Omit,
            mime if accept(mime) => Visible::Media {
                mime,
                bytes: &self.data,
            },
            mime => Visible::Unsupported(mime),
        }
    }
}
