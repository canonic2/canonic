//! Input fields for System One decision requests. These primitives
//! never look up media or choose a question, model, account or endpoint.
mod questions;
pub use questions::{Answers, Questions};

use super::{
    definitions::Invalid,
    encoding::{self, Order},
    models::compatibility::{MediaInput, Options},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

/// Private input, already approved for disclosure to the selected route.
#[derive(Clone, Copy)]
pub enum Part<'a> {
    Text(&'a str),
    Json(&'a Value),
    Media {
        mime: &'a str,
        bytes: &'a [u8],
        filename: Option<&'a str>,
    },
}

/// Baseten's message envelope is a provider fallback. It is not a
/// fourth value of the public `mediaInput` setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Standard(MediaInput),
    Baseten,
}

impl Options {
    /// An explicit media setting takes precedence over a route fallback.
    #[must_use]
    pub fn decision_layout(&self, fallback: Layout) -> Layout {
        self.media_input.map_or(fallback, Layout::Standard)
    }
}

impl Layout {
    /// Return just the input fields, for review before adding model and
    /// question fields. No media means a single value or ordered list,
    /// regardless of the chosen layout. No prompt text is added.
    ///
    /// # Errors
    /// Rejects invalid MIME types, unsupported parts, lossy JSON,
    /// ambiguous image placeholders and oversized input or output.
    pub fn fields(self, parts: &[Part<'_>]) -> Result<Value, Invalid> {
        let limit = usize::try_from(crate::storage::LIMIT).map_err(|_| Invalid)?;
        let mut remaining = limit;
        let media = parts
            .iter()
            .filter(|p| matches!(p, Part::Media { .. }))
            .count();
        let chat = media > 0 && self == Self::Baseten;
        let assets = media > 0 && self == Self::Standard(MediaInput::Assets);
        let mut body = json!({});
        let mut items = Vec::new();
        for &part in parts {
            let value = match part {
                Part::Text(text) => {
                    if text.len() > remaining || (assets && ambiguous(text, media)) {
                        return Err(Invalid);
                    }
                    if chat {
                        json!({"type":"text","text":text})
                    } else {
                        Value::from(text)
                    }
                }
                Part::Json(value) => {
                    let text = encoding::stringify(value, remaining, Order::JavaScript)?;
                    if assets && ambiguous(&text, media) {
                        return Err(Invalid);
                    }
                    if chat {
                        json!({"type":"text","text":text})
                    } else {
                        value.clone()
                    }
                }
                Part::Media {
                    mime,
                    bytes,
                    filename,
                } => {
                    let data = Inline::new(mime, bytes, filename, remaining)?;
                    match self {
                        Self::Standard(MediaInput::Root) => {
                            data.append(&mut body, &mut remaining)?;
                            continue;
                        }
                        Self::Standard(MediaInput::Assets) => {
                            data.reference(&mut body, &mut remaining)?
                        }
                        _ => data.content(chat)?,
                    }
                }
            };
            // Account for repeated references to the same host data before
            // retaining another item. The final check also counts envelopes.
            charge(&value, &mut remaining)?;
            items.push(value);
        }
        body["state"] = if chat {
            json!({"messages":[{"role":"user","content":items}]})
        } else if items.len() == 1 && (media == 0 || self == Self::Standard(MediaInput::Root)) {
            items.pop().ok_or(Invalid)?
        } else {
            Value::Array(items)
        };
        if serde_json::to_vec(&body).map_err(|_| Invalid)?.len() > limit {
            return Err(Invalid);
        }
        Ok(body)
    }
}

fn charge(value: &Value, remaining: &mut usize) -> Result<(), Invalid> {
    let size = serde_json::to_vec(value).map_err(|_| Invalid)?.len();
    *remaining = remaining.checked_sub(size).ok_or(Invalid)?;
    Ok(())
}

fn ambiguous(text: &str, count: usize) -> bool {
    text.split("<image-").skip(1).any(|rest| {
        rest.split_once('>').is_some_and(|(digits, _)| {
            !digits.starts_with(['0', '+']) && digits.parse::<usize>().is_ok_and(|n| n <= count)
        })
    })
}

struct Inline<'a> {
    mime: String,
    base64: String,
    filename: Option<&'a str>,
}

impl<'a> Inline<'a> {
    fn new(
        mime: &str,
        bytes: &[u8],
        filename: Option<&'a str>,
        budget: usize,
    ) -> Result<Self, Invalid> {
        let (kind, subtype) = mime.split_once('/').ok_or(Invalid)?;
        if [kind, subtype].iter().any(|s| {
            s.is_empty()
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
        }) {
            return Err(Invalid);
        }
        let length = base64::encoded_len(bytes.len(), true).ok_or(Invalid)?;
        budget
            .checked_sub(length)
            .and_then(|n| n.checked_sub(mime.len()))
            .and_then(|n| n.checked_sub(filename.map_or(0, str::len)))
            .ok_or(Invalid)?;
        Ok(Self {
            mime: mime.to_ascii_lowercase(),
            base64: STANDARD.encode(bytes),
            filename,
        })
    }

    fn url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.base64)
    }

    fn append(&self, body: &mut Value, remaining: &mut usize) -> Result<(), Invalid> {
        let field = match self.mime.split_once('/').ok_or(Invalid)?.0 {
            "image" => "images",
            "audio" => "audio",
            "video" => "videos",
            _ => return Err(Invalid),
        };
        if body.get(field).is_none() {
            body[field] = json!([]);
        }
        let url = Value::from(self.url());
        charge(&url, remaining)?;
        body[field].as_array_mut().ok_or(Invalid)?.push(url);
        Ok(())
    }

    fn reference(&self, body: &mut Value, remaining: &mut usize) -> Result<Value, Invalid> {
        let format = self.mime.strip_prefix("image/").ok_or(Invalid)?;
        let next = body["assets"].as_object().map_or(1, |v| v.len() + 1);
        let key = format!("<image-{next}>");
        let entry = json!({"type":"image","format":format,"data_base64":self.base64});
        charge(&entry, remaining)?;
        body["assets"][&key] = entry;
        Ok(Value::String(key))
    }

    fn content(&self, chat: bool) -> Result<Value, Invalid> {
        let (kind, subtype) = self.mime.split_once('/').ok_or(Invalid)?;
        match kind {
            "image" => Ok(json!({"type":"image_url","image_url":{"url":self.url()}})),
            "video" => Ok(json!({"type":"video_url","video_url":{"url":self.url()}})),
            "audio" => {
                let format = match subtype {
                    "x-wav" | "wave" | "vnd.wave" => "wav",
                    "x-m4a" => "m4a",
                    "x-aiff" => "aiff",
                    "x-flac" => "flac",
                    name => name,
                };
                Ok(json!({"type":"input_audio","input_audio":{"data":self.base64,"format":format}}))
            }
            _ if chat => Err(Invalid),
            _ => {
                let mut file = json!({"file_data":self.url()});
                if let Some(name) = self.filename {
                    file["filename"] = Value::from(name);
                }
                Ok(json!({"type":"file","file":file}))
            }
        }
    }
}
