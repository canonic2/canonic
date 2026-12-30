//! Gemini cache controls and Generate Content finish metadata. The caller
//! decides whether to request raw events and disclose the original detail.
use super::{Error, sdk};
use serde_json::Value;

/// Lower an explicit cache opt-out for the Google Developer API. Vertex
/// and gateways do not accept this field. Preserve raw HTTP overrides,
/// including invalid overlays that the SDK must reject. Checked language
/// routes already call this after selecting the provider.
pub fn apply_cache_policy(request: &mut sdk::Request) {
    if request.model.provider() != "google"
        || !matches!(request.cache, Some(sdk::CachePolicy::None))
    {
        return;
    }
    let (field, mode) = match request.model.api().name() {
        "generate-content" => ("cacheControl", "OFF"),
        "interactions" => ("cache_control", "off"),
        _ => return,
    };
    let body = request
        .http
        .body
        .get_or_insert_with(|| Value::Object(serde_json::Map::new()));
    if let Some(body) = body.as_object_mut()
        && let Some(control) = body
            .entry(field)
            .or_insert_with(|| Value::Object(serde_json::Map::new()))
            .as_object_mut()
    {
        control.entry("mode").or_insert_with(|| Value::from(mode));
    }
}

/// Match Gemini safety and policy stop codes for language and media.
#[must_use]
pub fn content_filter(reason: &str) -> bool {
    matches!(
        reason,
        "SAFETY"
            | "IMAGE_SAFETY"
            | "RECITATION"
            | "IMAGE_RECITATION"
            | "BLOCKLIST"
            | "PROHIBITED_CONTENT"
            | "IMAGE_PROHIBITED_CONTENT"
            | "SPII"
            | "MODEL_ARMOR"
            | "LANGUAGE"
            | "ESCALATION"
            | "PUP_LIMITED_DISABLED"
    )
}

/// Track the first candidate of one generation. Do not reuse across
/// concurrent responses. Finish messages can contain private data.
#[derive(Default)]
pub struct Finish {
    detail: Option<String>,
}

impl Finish {
    pub(super) fn for_request(request: &sdk::Request) -> Option<Self> {
        (request.model.api().name() == "generate-content").then(Self::default)
    }

    /// Forget the last detail on a new request, including a resume.
    pub fn reset(&mut self) {
        self.detail = None;
    }

    /// Inspect a bounded provider frame without retaining its contents
    /// other than the latest nonempty message. A continuation begins
    /// another request.
    ///
    /// # Errors
    /// Refuses non-string detail values except null.
    pub fn observe(&mut self, frame: &Value) -> Result<(), Error> {
        let first = &frame["candidates"][0];
        match &first["finishMessage"] {
            Value::Null => {}
            Value::String(message) => {
                if !message.is_empty() {
                    self.detail = Some(message.clone());
                }
            }
            _ => return Err(Error::Provider { retryable: false }),
        }
        if first["finishReason"] == "CONTINUATION" {
            self.reset();
        }
        Ok(())
    }

    /// Preserve an existing SDK message and the original finish code.
    pub fn apply(&self, finish: &mut sdk::FinishDetails) {
        if finish.raw.as_deref().is_some_and(content_filter) {
            finish.reason = sdk::FinishReason::ContentFilter;
        }
        if finish.detail.is_none() {
            finish.detail.clone_from(&self.detail);
        }
    }

    pub(super) fn project(&mut self, event: &mut sdk::StreamEvent) -> Result<(), Error> {
        match event {
            sdk::StreamEvent::Raw(raw) => self.observe(&raw.data)?,
            sdk::StreamEvent::StepStart(_) => self.reset(),
            sdk::StreamEvent::StepFinish(step) => self.apply(&mut step.finish),
            sdk::StreamEvent::Finish(done) => {
                self.apply(&mut done.finish);
                self.reset();
            }
            _ => {}
        }
        Ok(())
    }
}
