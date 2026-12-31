//! One private Responses WebSocket. The application owns transport,
//! binding, approval, byte limits and retries. Feed only ordered events
//! for this exchange. Drop the channel when replacing the connection.
use serde_json::{Value, json};

mod history;
use history::History;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Request,
    Event,
    Closed,
}

/// A hint for a confirmed rejection. Never retry on a lost reply. A new
/// transmission requires another application decision and the original
/// request, including any caller-selected continuation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    Full,
    Rotate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Completed,
    Failed(Option<Recovery>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Full,
    Append,
    Explicit,
}

/// Scope must distinguish the endpoint, session, provider, principal and
/// any credential generation. No request or reply data is logged.
#[derive(Default)]
pub struct Channel {
    saved: Option<History>,
}

/// Only one request can be in flight. Dropping it before completion
/// discards the baseline. Closing the transport must also drop the channel.
pub struct Exchange<'a> {
    channel: &'a mut Channel,
    history: Option<History>,
    wire: Value,
    mode: Mode,
    response: Option<String>,
    output: Vec<Value>,
    open: bool,
}

impl Channel {
    /// Select the frame to review before dispatch. Enable automatic
    /// continuation only for routes that accept the complete set of
    /// request options on incremental sends. A caller's explicit ID
    /// always wins, even with append disabled.
    ///
    /// # Errors
    /// Refuses a missing scope, wrong frame type or malformed input.
    pub fn prepare(
        &mut self,
        scope: &str,
        mut request: Value,
        append: bool,
    ) -> Result<Exchange<'_>, Error> {
        if scope.trim().is_empty()
            || request["type"] != "response.create"
            || !request["input"].is_array() && !request["input"].is_string()
        {
            return Err(Error::Request);
        }
        let saved = self.saved.take();
        let explicit = nonblank(&request["previous_response_id"]).is_some();
        let mut mode = if explicit { Mode::Explicit } else { Mode::Full };
        let mut history = None;
        if !explicit {
            request
                .as_object_mut()
                .ok_or(Error::Request)?
                .remove("previous_response_id");
            if let Some(input) = request["input"].as_array() {
                let trigger = input
                    .iter()
                    .any(|item| item["type"] == "compaction_trigger");
                let current = History::new(scope, &request, input);
                if append
                    && let Some(previous) = saved
                    && let Some(start) = previous.prefix(&current)
                {
                    drop(
                        request["input"]
                            .as_array_mut()
                            .ok_or(Error::Request)?
                            .drain(..start),
                    );
                    request["previous_response_id"] = previous.id.into();
                    mode = Mode::Append;
                }
                if !trigger {
                    history = Some(current);
                }
            }
        }
        Ok(Exchange {
            channel: self,
            history,
            wire: request,
            mode,
            response: None,
            output: Vec::new(),
            open: true,
        })
    }
}

fn nonblank(field: &Value) -> Option<&str> {
    field.as_str().filter(|id| !id.trim().is_empty())
}

impl Exchange<'_> {
    /// Private frame including model input and any client data.
    #[must_use]
    pub fn frame(&self) -> &Value {
        &self.wire
    }

    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Observe a decoded event. Set `invalid_request` only for an
    /// unclassified invalid-request error. Classified failures such as
    /// context overflow require the runner's own recovery.
    ///
    /// # Errors
    /// A malformed event or changed response identity retires this exchange.
    pub fn observe(&mut self, event: &Value, invalid_request: bool) -> Result<Outcome, Error> {
        if !self.open {
            return Err(Error::Closed);
        }
        self.open = false;
        let kind = nonblank(&event["type"]).ok_or(Error::Event)?;
        if let Some(id) = nonblank(&event["response"]["id"]) {
            if self.response.as_deref().is_some_and(|known| known != id) {
                return Err(Error::Event);
            }
            self.response = Some(id.into());
        }
        match kind {
            "error" | "response.failed" => {
                let code = [
                    &event["error"]["code"],
                    &event["response"]["error"]["code"],
                    &event["code"],
                ]
                .into_iter()
                .find_map(nonblank);
                let retry = match code {
                    Some("websocket_connection_limit_reached") => Some(Recovery::Rotate),
                    Some("previous_response_not_found") if self.mode != Mode::Explicit => {
                        Some(Recovery::Full)
                    }
                    _ if invalid_request && self.mode == Mode::Append => Some(Recovery::Full),
                    _ => None,
                };
                return Ok(Outcome::Failed(retry));
            }
            "response.cancelled" | "response.incomplete" => return Ok(Outcome::Failed(None)),
            "response.output_item.done" => {
                if !event["item"].is_object() {
                    return Err(Error::Event);
                }
                self.output.push(event["item"].clone());
            }
            "response.completed" => {
                let response = &event["response"];
                if !response.is_object() {
                    return Err(Error::Event);
                }
                if let (Some(history), Some(id)) = (self.history.take(), nonblank(&response["id"]))
                {
                    self.channel.saved =
                        Some(history.complete(id, response, std::mem::take(&mut self.output))?);
                }
                return Ok(Outcome::Completed);
            }
            _ => {}
        }
        self.open = true;
        Ok(Outcome::Continue)
    }
}

/// Prepare a Meta Responses audio part from an already approved inline
/// data URI or remote URL. The provider can fetch that URL. Keep other
/// media on their own file or image routes. Performs no reads.
#[must_use]
pub fn meta_audio(kind: &str, inline: Option<&str>, remote: Option<&str>) -> Option<Value> {
    let url = inline.or(remote)?;
    (kind == "audio" && !url.trim().is_empty())
        .then(|| json!({"type":"input_audio","audio_url":url}))
}

/// Adapt an SDK media asset without materializing a remote source.
#[cfg(feature = "opencode-ai")]
#[must_use]
pub fn meta_asset(asset: &super::ai::sdk::MediaAsset) -> Option<Value> {
    use super::ai::sdk::{MediaKind, MediaSource};
    if !matches!(asset.kind(), MediaKind::Audio) {
        return None;
    }
    match &asset.source {
        MediaSource::Url { url } => meta_audio("audio", None, Some(url)),
        _ => meta_audio("audio", asset.inline_data_url().as_deref(), None),
    }
}
