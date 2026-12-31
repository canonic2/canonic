//! Schema-checked calls to the server's global inference endpoints. They
//! use server-side bindings. A location selection cannot authorize one.
//! The transport owns deadlines, host identity and encoded byte budgets.
use super::{Api, Error, Request, Response, binary::MEDIA_TYPE};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

mod decisions;
mod video;
mod voice;
pub use video::{Status, Video, VideoJob};
pub use voice::{Handshake, VoiceOffer, Voices};

/// Global single-response endpoints. Choosing the legacy route is explicit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Task {
    Text,
    LegacyText,
    Image,
    Transcription,
    Decisions,
}

/// A global call and its expected result. Keep the private input and
/// any private result on the same server and account.
#[must_use]
pub struct Generation {
    task: Task,
    input: Value,
    questions: Option<Vec<Value>>,
}

impl Task {
    /// Check the required fields and remember the questions for this call.
    /// The HTTP contract or the SDK checks the rest of the wire schema.
    ///
    /// # Errors
    /// Refuses absent prompts, invalid audio, missing model identities
    /// for media and decisions, or ambiguous questions.
    pub fn prepare(self, input: Value) -> Result<Generation, Error> {
        let text = matches!(self, Self::Text | Self::LegacyText);
        let model = &input["model"];
        if (!text || !model.is_null())
            && (!model["id"].is_string() || !model["providerID"].is_string())
        {
            return Err(Error::Parameters);
        }
        if (text || self == Self::Image) && !input["prompt"].is_string() {
            return Err(Error::Parameters);
        }
        if self == Self::Transcription {
            let audio = &input["audio"];
            if audio["data"].as_str().is_none_or(str::is_empty)
                || !audio["mime"]
                    .as_str()
                    .is_some_and(|s| s.trim().to_ascii_lowercase().starts_with("audio/"))
            {
                return Err(Error::Parameters);
            }
        }
        let questions = (self == Self::Decisions)
            .then(|| decisions::prepare(&input))
            .transpose()?;
        Ok(Generation {
            task: self,
            input,
            questions,
        })
    }
}

impl Generation {
    /// The legacy text operation is HTTP-only.
    #[must_use]
    pub fn operation(&self) -> &'static str {
        match self.task {
            Task::Text => "experimental.generate.text",
            Task::LegacyText => "experimental.generate.textLegacy",
            Task::Image => "experimental.generate.image",
            Task::Transcription => "experimental.generate.transcription",
            Task::Decisions => "experimental.generate.decisions",
        }
    }

    /// The caller's original input, including private prompts and media.
    #[must_use]
    pub fn input(&self) -> &Value {
        &self.input
    }

    /// Check one unwrapped result. Preserve warnings, usage and native
    /// metadata. Use [`image`] to decode each selected image with a limit.
    ///
    /// # Errors
    /// Refuses malformed results, inverted timestamps and answers that
    /// cannot be correlated with the original questions.
    pub fn confirm(self, data: Value) -> Result<Value, Error> {
        if let Some(questions) = self.questions {
            decisions::check(&questions, &data)?;
        }
        match self.task {
            Task::Text | Task::LegacyText | Task::Transcription if !data["text"].is_string() => {
                return Err(Error::Response);
            }
            Task::Image => {
                for item in data["images"].as_array().ok_or(Error::Response)? {
                    image_data(item)?;
                }
            }
            Task::Transcription => check_timing(&data)?,
            _ => {}
        }
        Ok(data)
    }
}

fn check_timing(data: &Value) -> Result<(), Error> {
    if data
        .get("duration")
        .is_some_and(|v| v.as_f64().is_none_or(|n| n < 0.0))
    {
        return Err(Error::Response);
    }
    for key in ["segments", "words"] {
        let Some(list) = data.get(key) else { continue };
        for point in list.as_array().ok_or(Error::Response)? {
            let start = point["startSeconds"].as_f64().ok_or(Error::Response)?;
            let end = point["endSeconds"].as_f64().ok_or(Error::Response)?;
            if !point["text"].is_string() || start < 0.0 || end < start {
                return Err(Error::Response);
            }
        }
    }
    Ok(())
}

/// Audio bytes and the actual media type reported by the transport.
pub struct Audio {
    pub status: u16,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

impl Api<'_> {
    fn global(
        &self,
        operation: &str,
        ids: &[(&str, &str)],
        body: Option<Value>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let method = if body.is_some() { "POST" } else { "GET" };
        let request = self.prepare(operation, ids, vec![], body)?;
        if request.method != method {
            return Err(Error::Catalog);
        }
        let mut response = self.contract(operation)?.exchange(request, send)?.json()?;
        response
            .as_object_mut()
            .and_then(|o| o.remove("data"))
            .ok_or(Error::Response)
    }

    /// Send the authorized JSON object once, preserving the model reference,
    /// variant, prompts and any media. An omitted model on text generation
    /// delegates the selection to the server. Returns the complete data value.
    ///
    /// # Errors
    /// Refuses malformed inputs, ambiguous questions, mismatched answers,
    /// invalid timing intervals and incompatible operation contracts.
    pub fn generate(
        &self,
        task: Task,
        body: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let mut call = task.prepare(body)?;
        let data = self.global(call.operation(), &[], Some(call.input.take()), send)?;
        call.confirm(data)
    }

    /// Validate a speech request and accept a bounded audio or octet-stream
    /// reply. Enforce the same byte cap while reading the transport.
    ///
    /// # Errors
    /// Refuses incompatible schemas, failures, unexpected types and oversize audio.
    pub fn speech(
        &self,
        body: Value,
        max_bytes: usize,
        send: impl FnOnce(Request) -> Result<Audio, Error>,
    ) -> Result<Audio, Error> {
        let operation = "experimental.generate.speech";
        self.input(operation)?.check(&body)?;
        let request = self.prepare(operation, &[], vec![], Some(body))?;
        if request.method != "POST"
            || !self.operations[operation].definition["responses"]["200"]["content"][MEDIA_TYPE]
                .is_object()
        {
            return Err(Error::Catalog);
        }
        let response = send(request)?;
        let mime = response
            .content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if response.status != 200
            || response.bytes.len() > max_bytes
            || !(mime == MEDIA_TYPE
                || mime.strip_prefix("audio/").is_some_and(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
                }))
        {
            return Err(Error::Response);
        }
        Ok(response)
    }
}

fn image_data(item: &Value) -> Result<&str, Error> {
    if item["type"] != "image"
        || !item["mime"]
            .as_str()
            .is_some_and(|s| s.starts_with("image/"))
    {
        return Err(Error::Response);
    }
    item["data"].as_str().ok_or(Error::Response)
}

/// Decode a single image output. Enforce limits before allocating decoded
/// bytes. Treat the claimed MIME type and any file name as untrusted.
///
/// # Errors
/// Refuses absent images, non-image records, invalid padding and large bodies.
pub fn image(result: &Value, index: usize, max_bytes: usize) -> Result<Vec<u8>, Error> {
    let item = result["images"].get(index).ok_or(Error::Response)?;
    let data = image_data(item)?;
    if data.len() > max_bytes.div_ceil(3).saturating_mul(4) {
        return Err(Error::Response);
    }
    let bytes = STANDARD.decode(data).map_err(|_| Error::Response)?;
    if bytes.len() > max_bytes {
        return Err(Error::Response);
    }
    Ok(bytes)
}
