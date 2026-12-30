use super::{Error, Format, MAX_BODY, Request, Step, Value, json, present};
use crate::sse;
use std::collections::BTreeMap;

/// A single generation. Deltas are advisory, never authorization to run tools.
pub struct Stream {
    request: Request,
    decoder: sse::Decoder,
    bytes: usize,
    reply: Reply,
}

enum Reply {
    Chat(Chat),
    Messages(Messages),
    Gemini(Value),
    Responses(Option<Value>),
}

impl Request {
    /// Use the provider's SSE endpoint. For Gemini select
    /// `streamGenerateContent?alt=sse` in the host transport.
    #[must_use]
    pub fn stream(self) -> Stream {
        let reply = match self.format {
            Format::ChatCompletions => Reply::Chat(Chat::default()),
            Format::Messages => Reply::Messages(Messages::default()),
            Format::GenerateContent => {
                Reply::Gemini(json!({"candidates":[{"content":{"role":"model","parts":[]}}]}))
            }
            Format::Responses => Reply::Responses(None),
        };
        Stream {
            request: self,
            decoder: sse::Decoder::default(),
            bytes: 0,
            reply,
        }
    }
}

impl Stream {
    #[must_use]
    pub fn body(&self) -> Value {
        let mut body = self.request.body.clone();
        if self.request.format != Format::GenerateContent {
            body["stream"] = json!(true);
        }
        body
    }

    /// Observe private native frames as they arrive. A failed stream must be discarded.
    ///
    /// # Errors
    /// Rejects oversized, invalid, out-of-order or failed provider events.
    pub fn feed(&mut self, bytes: &[u8], mut observe: impl FnMut(&Value)) -> Result<(), Error> {
        self.bytes = self.bytes.saturating_add(bytes.len());
        if self.bytes > MAX_BODY {
            return Err(Error::Limit);
        }
        self.decoder.feed(bytes, |event| {
            if event.kind == "error" {
                return Err(Error::Response);
            }
            if event.data == "[DONE]" {
                return match &mut self.reply {
                    Reply::Chat(chat) if !chat.done && chat.stop.is_some() => {
                        chat.done = true;
                        Ok(())
                    }
                    _ => Err(Error::Response),
                };
            }
            let mut value: Value =
                serde_json::from_str(&event.data).map_err(|_| Error::Response)?;
            if !value.is_object() || !value["error"].is_null() {
                return Err(Error::Response);
            }
            observe(&value);
            match &mut self.reply {
                Reply::Chat(chat) => chat.push(&value),
                Reply::Messages(messages) => messages.push(&value),
                Reply::Gemini(reply) => gemini(reply, &value),
                Reply::Responses(slot) if slot.is_none() => {
                    match present(&value["type"])? {
                        "response.completed" if value["response"]["status"] == "completed" => {
                            *slot = Some(value["response"].take());
                        }
                        "response.failed"
                        | "response.incomplete"
                        | "error"
                        | "response.completed" => return Err(Error::Response),
                        _ => {}
                    }
                    Ok(())
                }
                Reply::Responses(_) => Err(Error::Response),
            }
        })
    }

    /// Validate the native terminal event and the assembled tool calls together.
    ///
    /// # Errors
    /// Rejects a truncated generation or any invalid complete response.
    pub fn finish(self) -> Result<Step, Error> {
        if self.bytes > MAX_BODY {
            return Err(Error::Limit);
        }
        self.decoder.finish()?;
        let value = match self.reply {
            Reply::Responses(Some(value)) => value,
            Reply::Gemini(value) if value["candidates"][0]["finishReason"].is_string() => value,
            Reply::Chat(chat) if chat.done => chat.finish()?,
            Reply::Messages(messages) if messages.done => messages.value,
            _ => return Err(Error::Response),
        };
        self.request.decode(&value)
    }
}

fn gemini(reply: &mut Value, frame: &Value) -> Result<(), Error> {
    if let Some(usage) = frame.get("usageMetadata") {
        reply["usageMetadata"].clone_from(usage);
    }
    let Some(candidate) = frame["candidates"].get(0) else {
        return if frame["usageMetadata"].is_object() && frame["promptFeedback"].is_null() {
            Ok(())
        } else {
            Err(Error::Response)
        };
    };
    let output = &mut reply["candidates"][0];
    if !output["finishReason"].is_null()
        || frame["candidates"].as_array().is_none_or(|a| a.len() != 1)
        || candidate.get("index").is_some_and(|v| v != 0)
        || candidate["content"]
            .get("role")
            .is_some_and(|v| v != "model")
    {
        return Err(Error::Response);
    }
    if let Some(parts) = candidate["content"].get("parts") {
        output["content"]["parts"]
            .as_array_mut()
            .ok_or(Error::Response)?
            .extend_from_slice(parts.as_array().ok_or(Error::Response)?);
    }
    if let Some(reason) = candidate.get("finishReason") {
        output["finishReason"] = json!(present(reason)?);
    }
    Ok(())
}

#[derive(Default)]
struct Chat {
    text: String,
    calls: BTreeMap<u64, Function>,
    stop: Option<String>,
    usage: Option<Value>,
    done: bool,
}

#[derive(Default)]
struct Function {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

impl Chat {
    fn push(&mut self, frame: &Value) -> Result<(), Error> {
        if self.done {
            return Err(Error::Response);
        }
        if frame["usage"].is_object() {
            self.usage = Some(frame["usage"].clone());
        }
        let choices = frame["choices"].as_array().ok_or(Error::Response)?;
        if choices.is_empty() && frame["usage"].is_object() {
            return Ok(());
        }
        let [choice] = choices.as_slice() else {
            return Err(Error::Response);
        };
        let delta = &choice["delta"];
        if self.stop.is_some()
            || choice["index"] != 0
            || !delta.is_object()
            || delta.get("role").is_some_and(|r| r != "assistant")
        {
            return Err(Error::Response);
        }
        if !delta["content"].is_null() {
            self.text
                .push_str(delta["content"].as_str().ok_or(Error::Response)?);
        }
        if !delta["tool_calls"].is_null() {
            for part in delta["tool_calls"].as_array().ok_or(Error::Response)? {
                let index = part["index"].as_u64().ok_or(Error::Response)?;
                let call = self.calls.entry(index).or_default();
                if !part["id"].is_null() {
                    if call.id.is_some() || part["type"] != "function" {
                        return Err(Error::Response);
                    }
                    call.id = Some(present(&part["id"])?.into());
                }
                let func = &part["function"];
                if !func["name"].is_null() {
                    if call.name.is_some() {
                        return Err(Error::Response);
                    }
                    call.name = Some(present(&func["name"])?.into());
                }
                if !func["arguments"].is_null() {
                    call.arguments
                        .push_str(func["arguments"].as_str().ok_or(Error::Response)?);
                }
            }
        }
        if !choice["finish_reason"].is_null() {
            self.stop = Some(present(&choice["finish_reason"])?.into());
        }
        Ok(())
    }

    fn finish(self) -> Result<Value, Error> {
        let mut message = json!({"role":"assistant","content":self.text});
        if !self.calls.is_empty() {
            let mut calls = Vec::new();
            for (position, (index, call)) in (0_u64..).zip(self.calls) {
                if position != index {
                    return Err(Error::Response);
                }
                calls.push(json!({"type":"function","id":call.id,"function":{"name":call.name,"arguments":call.arguments}}));
            }
            message["tool_calls"] = Value::Array(calls);
        }
        let mut result = json!({"choices":[{"message":message,"finish_reason":self.stop}]});
        if let Some(usage) = self.usage {
            result["usage"] = usage;
        }
        Ok(result)
    }
}

#[derive(Default)]
struct Messages {
    value: Value,
    open: Option<Block>,
    done: bool,
}

#[derive(Default)]
struct Block {
    value: Value,
    delta: String,
    signature: String,
}

impl Messages {
    fn push(&mut self, frame: &Value) -> Result<(), Error> {
        if self.done {
            return Err(Error::Response);
        }
        let kind = present(&frame["type"])?;
        if kind == "ping" {
            return Ok(());
        }
        if self.value.is_null() {
            if kind != "message_start"
                || frame["message"]["role"] != "assistant"
                || frame["message"]["content"]
                    .as_array()
                    .is_none_or(|a| !a.is_empty())
                || !frame["message"]["stop_reason"].is_null()
            {
                return Err(Error::Response);
            }
            self.value.clone_from(&frame["message"]);
            return Ok(());
        }
        if !self.value["stop_reason"].is_null() {
            self.done = kind == "message_stop";
            return if self.done {
                Ok(())
            } else {
                Err(Error::Response)
            };
        }
        if kind == "message_delta" && self.open.is_none() {
            self.value["stop_reason"] = json!(present(&frame["delta"]["stop_reason"])?);
            self.value["stop_sequence"].clone_from(&frame["delta"]["stop_sequence"]);
            if let Some(usage) = frame["usage"].as_object() {
                if self.value["usage"].is_null() {
                    self.value["usage"] = json!({});
                }
                self.value["usage"]
                    .as_object_mut()
                    .ok_or(Error::Response)?
                    .extend(usage.clone());
            }
            return Ok(());
        }
        let blocks = self.value["content"]
            .as_array_mut()
            .ok_or(Error::Response)?;
        if frame["index"] != blocks.len() {
            return Err(Error::Response);
        }
        match kind {
            "content_block_start" if self.open.is_none() => {
                let mut value = frame["content_block"].clone();
                if present(&value["type"])? == "tool_use" && value.get("input").is_none() {
                    // Some gateways send arguments only in later deltas.
                    // Preserve the raw frame seen by the observer.
                    value["input"] = json!({});
                }
                self.open = Some(Block {
                    value,
                    ..Block::default()
                });
            }
            "content_block_delta" => self
                .open
                .as_mut()
                .ok_or(Error::Response)?
                .push(&frame["delta"])?,
            "content_block_stop" => blocks.push(self.open.take().ok_or(Error::Response)?.finish()?),
            _ => return Err(Error::Response),
        }
        Ok(())
    }
}

impl Block {
    fn push(&mut self, delta: &Value) -> Result<(), Error> {
        let (target, key) = match (present(&self.value["type"])?, present(&delta["type"])?) {
            ("text", "text_delta") => (&mut self.delta, "text"),
            ("thinking", "thinking_delta") => (&mut self.delta, "thinking"),
            ("thinking", "signature_delta") => (&mut self.signature, "signature"),
            ("tool_use" | "server_tool_use", "input_json_delta") => {
                (&mut self.delta, "partial_json")
            }
            ("text", "citations_delta") => {
                if self.value["citations"].is_null() {
                    self.value["citations"] = json!([]);
                }
                self.value["citations"]
                    .as_array_mut()
                    .ok_or(Error::Response)?
                    .push(delta["citation"].clone());
                return Ok(());
            }
            _ => return Err(Error::Response),
        };
        target.push_str(delta[key].as_str().ok_or(Error::Response)?);
        Ok(())
    }

    fn finish(mut self) -> Result<Value, Error> {
        match present(&self.value["type"])? {
            "tool_use" | "server_tool_use" if !self.delta.is_empty() => {
                if self.value["input"]
                    .as_object()
                    .is_none_or(|obj| !obj.is_empty())
                {
                    return Err(Error::Response);
                }
                self.value["input"] =
                    serde_json::from_str(&self.delta).map_err(|_| Error::Response)?;
            }
            "text" | "thinking" => {
                let key = if self.value["type"] == "text" {
                    "text"
                } else {
                    "thinking"
                };
                let mut text = self.value[key].as_str().ok_or(Error::Response)?.to_owned();
                text.push_str(&self.delta);
                self.value[key] = Value::String(text);
                if !self.signature.is_empty() {
                    self.value["signature"] = Value::String(self.signature);
                }
            }
            _ => {}
        }
        Ok(self.value)
    }
}
