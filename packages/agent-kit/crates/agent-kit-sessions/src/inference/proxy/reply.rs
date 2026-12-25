use super::{Error, Format, MAX_BODY, Request, Step, Value, json, messages::Usage};
use crate::inference;
use std::collections::BTreeMap;

/// Public response bytes and separate private state. Scope the latter to
/// the original client, account, workspace and policy before accepting results.
pub struct Output {
    pub bytes: Vec<u8>,
    pub usage: Usage,
    pub continuation: Option<Continuation>,
}

pub struct Continuation {
    step: Step,
    ids: BTreeMap<String, usize>,
}

impl Continuation {
    /// Restore provider call IDs, signatures and original call order without
    /// forwarding provider-owned identifiers to the client.
    ///
    /// # Errors
    /// Refuses foreign, repeated or missing results. Never runs a tool.
    pub fn resume(
        mut self,
        answers: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Request, Error> {
        let mut results = Vec::new();
        for (id, value) in answers {
            let index = self.ids.remove(&id).ok_or(Error::Request)?;
            results.push((index, value));
        }
        self.step.respond(results)
    }
}

fn usage(format: Format, raw: &Value) -> Result<Usage, Error> {
    let mut totals = Usage::default();
    let (input, output, cached) = match format {
        Format::Messages => {
            totals.observe(raw);
            return Ok(totals);
        }
        Format::ChatCompletions => (
            "prompt_tokens",
            "completion_tokens",
            &raw["prompt_tokens_details"]["cached_tokens"],
        ),
        Format::Responses => (
            "input_tokens",
            "output_tokens",
            &raw["input_tokens_details"]["cached_tokens"],
        ),
        Format::GenerateContent => (
            "promptTokenCount",
            "candidatesTokenCount",
            &raw["cachedContentTokenCount"],
        ),
    };
    totals.cache_read = cached.as_u64();
    totals.input = raw[input]
        .as_u64()
        .map(|n| {
            n.checked_sub(totals.cache_read.unwrap_or(0))
                .ok_or(Error::Response)
        })
        .transpose()?;
    totals.output = raw[output].as_u64();
    if format == Format::GenerateContent
        && let Some(thinking) = raw["thoughtsTokenCount"].as_u64()
    {
        totals.output = Some(
            totals
                .output
                .unwrap_or(0)
                .checked_add(thinking)
                .ok_or(Error::Response)?,
        );
    }
    Ok(totals)
}

fn counters(usage: Usage) -> Value {
    let mut result = json!({});
    for (key, count) in [
        ("input_tokens", usage.input),
        ("output_tokens", usage.output),
        ("cache_read_input_tokens", usage.cache_read),
        ("cache_creation_input_tokens", usage.cache_write),
    ] {
        if let Some(count) = count {
            result[key] = json!(count);
        }
    }
    result
}

fn stop(step: &Step) -> Result<&'static str, Error> {
    if !step.calls.is_empty() {
        return Ok("tool_use");
    }
    match (step.request.format, step.stop.as_deref()) {
        (Format::Messages, Some("stop_sequence"))
            if step.stop_sequence.as_ref().is_some_and(|value| {
                step.request.body["stop_sequences"]
                    .as_array()
                    .is_some_and(|values| values.iter().any(|v| v == value))
            }) =>
        {
            Ok("stop_sequence")
        }
        (Format::Messages, Some("end_turn"))
        | (Format::ChatCompletions, Some("stop"))
        | (Format::Responses, Some("completed"))
        | (Format::GenerateContent, Some("STOP")) => Ok("end_turn"),
        (Format::Messages, Some("max_tokens"))
        | (Format::ChatCompletions, Some("length"))
        | (Format::GenerateContent, Some("MAX_TOKENS")) => Ok("max_tokens"),
        (Format::Messages, Some("refusal")) => Ok("refusal"),
        _ => Err(Error::Response),
    }
}

fn message(alias: &str) -> Result<Value, Error> {
    if alias.trim().is_empty() {
        return Err(Error::Configuration);
    }
    Ok(
        json!({"id":format!("msg_{}",crate::random_id()?),"type":"message","role":"assistant",
        "model":alias,"content":[],"stop_reason":null,"stop_sequence":null,"usage":{}}),
    )
}

impl Output {
    /// Translate a validated generation into a public Messages JSON reply.
    ///
    /// # Errors
    /// Rejects incomplete outcomes, inconsistent counts and oversized bodies.
    pub fn json(step: Step, alias: &str) -> Result<Self, Error> {
        let mut message = message(alias)?;
        Self::assemble(step, |blocks, delta, counts| {
            message["content"] = Value::Array(blocks);
            message["stop_reason"].clone_from(&delta["stop_reason"]);
            message["stop_sequence"].clone_from(&delta["stop_sequence"]);
            message["usage"] = counts;
            serde_json::to_vec(&message).map_err(|_| Error::Response)
        })
    }

    fn assemble(
        step: Step,
        write: impl FnOnce(Vec<Value>, Value, Value) -> Result<Vec<u8>, Error>,
    ) -> Result<Self, Error> {
        let counts = usage(
            step.request.format,
            step.usage.as_ref().unwrap_or(&Value::Null),
        )?;
        let mut ids = BTreeMap::new();
        let mut blocks = Vec::new();
        if !step.text.is_empty() || step.calls.is_empty() {
            blocks.push(json!({"type":"text","text":step.text}));
        }
        for (index, call) in step.calls.iter().enumerate() {
            if step.request.hosted.is_some() && step.host_tool(&call.name) {
                return Err(Error::Response);
            }
            let id = format!("toolu_{}", crate::random_id()?);
            blocks.push(json!({"type":"tool_use","name":call.name,"id":id,"input":call.arguments}));
            ids.insert(id, index);
        }
        let reason = stop(&step)?;
        let sequence = if reason == "stop_sequence" {
            step.stop_sequence.as_deref()
        } else {
            None
        };
        let bytes = write(
            blocks,
            json!({"stop_reason":reason,"stop_sequence":sequence}),
            counters(counts),
        )?;
        if bytes.len() > MAX_BODY {
            return Err(Error::Limit);
        }
        let continuation = (!ids.is_empty()).then_some(Continuation { step, ids });
        Ok(Self {
            bytes,
            usage: counts,
            continuation,
        })
    }
}

/// Translate incremental private provider events into public Messages SSE.
/// Tool input remains private until the final validated generation.
pub struct Stream {
    inner: inference::Stream,
    format: Format,
    start: Option<Value>,
    sent: String,
    remaining: usize,
    failed: bool,
}

fn event(out: &mut Vec<u8>, record: &Value) -> Result<(), Error> {
    let kind = record["type"].as_str().ok_or(Error::Response)?;
    let start = out.len();
    out.extend_from_slice(format!("event: {kind}\ndata: ").as_bytes());
    serde_json::to_writer(&mut *out, record).map_err(|_| Error::Response)?;
    out.extend_from_slice(b"\n\n");
    if out.len() - start > 1024 * 1024 || out.len() > MAX_BODY {
        return Err(Error::Limit);
    }
    Ok(())
}

fn delta(format: Format, frame: &Value, out: &mut String) {
    let value = match format {
        Format::ChatCompletions => &frame["choices"][0]["delta"]["content"],
        Format::Responses if frame["type"] == "response.output_text.delta" => &frame["delta"],
        Format::Messages
            if frame["type"] == "content_block_start"
                && frame["content_block"]["type"] == "text" =>
        {
            &frame["content_block"]["text"]
        }
        Format::Messages
            if frame["type"] == "content_block_delta" && frame["delta"]["type"] == "text_delta" =>
        {
            &frame["delta"]["text"]
        }
        Format::GenerateContent => {
            if let Some(parts) = frame["candidates"][0]["content"]["parts"].as_array() {
                for part in parts {
                    if part["thought"] != true
                        && part.get("functionCall").is_none()
                        && let Some(text) = part["text"].as_str()
                    {
                        out.push_str(text);
                    }
                }
            }
            return;
        }
        _ => return,
    };
    if let Some(text) = value.as_str() {
        out.push_str(text);
    }
}

fn begin(out: &mut Vec<u8>, start: &mut Option<Value>) -> Result<(), Error> {
    if let Some(message) = start.take() {
        event(out, &json!({"type":"message_start","message":message}))?;
    }
    Ok(())
}

// A single network read can carry multiple events. Leave room for JSON
// escaping, which can expand a control character to six bytes.
fn fragments(out: &mut Vec<u8>, index: usize, mut value: &str, tool: bool) -> Result<(), Error> {
    while !value.is_empty() {
        let (part, rest) = value.split_at(value.floor_char_boundary(128 * 1024));
        let chunk = if tool {
            json!({"type":"input_json_delta","partial_json":part})
        } else {
            json!({"type":"text_delta","text":part})
        };
        event(
            out,
            &json!({"type":"content_block_delta","index":index,"delta":chunk}),
        )?;
        value = rest;
    }
    Ok(())
}

fn text(out: &mut Vec<u8>, value: &str, first: bool) -> Result<(), Error> {
    if first {
        event(
            out,
            &json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        )?;
    }
    fragments(out, 0, value, false)
}

impl Stream {
    /// # Errors
    /// Requires a client-visible model name and independent message ID.
    pub fn new(request: Request, alias: &str) -> Result<Self, Error> {
        Ok(Self {
            format: request.format,
            inner: request.stream(),
            start: Some(message(alias)?),
            sent: String::new(),
            remaining: MAX_BODY,
            failed: false,
        })
    }

    #[must_use]
    pub fn body(&self) -> Value {
        self.inner.body()
    }

    /// # Errors
    /// On any failure discard the stream. A host may emit the fixed
    /// `messages::SAFE_ERROR` record instead of disclosing provider errors.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Error> {
        if self.failed {
            return Err(Error::Response);
        }
        self.failed = true;
        let old = self.sent.len();
        self.inner
            .feed(bytes, |frame| delta(self.format, frame, &mut self.sent))?;
        let mut out = Vec::new();
        if old != self.sent.len() {
            begin(&mut out, &mut self.start)?;
            text(&mut out, &self.sent[old..], old == 0)?;
        }
        self.remaining = self.remaining.checked_sub(out.len()).ok_or(Error::Limit)?;
        self.failed = false;
        Ok(out)
    }

    /// Emit remaining text, validated calls, counts and the terminal marker.
    ///
    /// # Errors
    /// A partial, failed or contradictory stream cannot return a continuation.
    pub fn finish(mut self) -> Result<Output, Error> {
        if self.failed {
            return Err(Error::Response);
        }
        let step = self.inner.finish()?;
        if !step.text.starts_with(&self.sent) {
            return Err(Error::Response);
        }
        Output::assemble(step, |blocks, delta, counts| {
            let mut out = Vec::new();
            begin(&mut out, &mut self.start)?;
            for (index, mut block) in blocks.into_iter().enumerate() {
                if block["type"] == "text" {
                    let full = block["text"].as_str().ok_or(Error::Response)?;
                    text(&mut out, &full[self.sent.len()..], self.sent.is_empty())?;
                } else {
                    let arguments = block["input"].take().to_string();
                    block["input"] = json!({});
                    event(
                        &mut out,
                        &json!({"type":"content_block_start","index":index,"content_block":block}),
                    )?;
                    fragments(&mut out, index, &arguments, true)?;
                }
                event(
                    &mut out,
                    &json!({"type":"content_block_stop","index":index}),
                )?;
            }
            event(
                &mut out,
                &json!({"type":"message_delta","delta":delta,"usage":counts}),
            )?;
            event(&mut out, &json!({"type":"message_stop"}))?;
            if out.len() > self.remaining {
                return Err(Error::Limit);
            }
            Ok(out)
        })
    }
}
