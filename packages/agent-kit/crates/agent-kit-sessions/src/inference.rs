//! Transport-independent JSON turns. The host selects the endpoint, credentials,
//! model, tool policy and loop limits. No calls run automatically.

pub mod catalog;
pub mod generation;
pub mod proxy;
mod stream;
use crate::{Error, messages::MAX_BODY};
use serde_json::{Value, json};
use std::collections::BTreeSet;
pub use stream::Stream;

/// Native provider request and response envelopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Messages,
    ChatCompletions,
    Responses,
    GenerateContent,
}

/// A function the application has chosen to expose to this model.
pub struct Tool<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub schema: &'a Value,
}

/// Selected prior conversation. Applications decide whether to disclose
/// summaries or activity, and how to present them.
#[derive(Clone, Copy)]
pub enum History<'a> {
    User(&'a str),
    Assistant(&'a str),
}

/// A prepared JSON body. The model is part of the URL for Gemini.
pub struct Request {
    format: Format,
    model: String,
    body: Value,
    names: BTreeSet<String>,
    // Direct requests have no gateway boundary. Only explicitly attached
    // aliases on a proxied request can reach the bundled MCP dispatcher.
    hosted: Option<BTreeSet<String>>,
}

/// A request for the host to validate and authorize. Some providers identify
/// parallel calls only by position. Use the index in `Step::calls` for replies.
pub struct Call {
    pub id: Option<String>,
    pub name: String,
    pub arguments: Value,
}

/// One model response. Native history stays bound to this request, including
/// provider-specific reasoning items and thought signatures.
pub struct Step {
    request: Request,
    calls: Vec<Call>,
    pub text: String,
    pub usage: Option<Value>,
    pub stop: Option<String>,
    pub stop_sequence: Option<String>,
}

fn present(value: &Value) -> Result<&str, Error> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Response)
}

impl Request {
    /// Insert reviewed messages immediately before the current prompt, after
    /// any system instructions. Only available on a fresh generation.
    ///
    /// # Errors
    /// Rejects a continued request, empty text and oversized context.
    pub fn with_history<'a>(
        mut self,
        entries: impl IntoIterator<Item = History<'a>>,
    ) -> Result<Self, Error> {
        let gemini = self.format == Format::GenerateContent;
        let key = match self.format {
            Format::GenerateContent => "contents",
            Format::Responses => "input",
            _ => "messages",
        };
        let turns = self.body[key].as_array_mut().ok_or(Error::Request)?;
        let index = usize::from(turns.first().is_some_and(|t| t["role"] == "system"));
        if turns.len() != index + 1 {
            return Err(Error::Request);
        }
        let prompt = turns.pop().ok_or(Error::Request)?;
        let mut remaining = MAX_BODY;
        for entry in entries {
            let (role, text) = match entry {
                History::User(text) => ("user", text),
                History::Assistant(text) if gemini => ("model", text),
                History::Assistant(text) => ("assistant", text),
            };
            if text.is_empty() {
                return Err(Error::Request);
            }
            remaining = remaining
                .checked_sub(text.len().saturating_add(24))
                .ok_or(Error::Limit)?;
            turns.push(if gemini {
                json!({"role":role,"parts":[{"text":text}]})
            } else {
                json!({"role":role,"content":text})
            });
        }
        turns.push(prompt);
        if serde_json::to_vec(&self.body)
            .map_err(|_| Error::Request)?
            .len()
            > MAX_BODY
        {
            return Err(Error::Limit);
        }
        Ok(self)
    }

    /// Build a non-streaming turn. Supply a native schema supported by the
    /// chosen endpoint. No system field is emitted for `None`.
    ///
    /// # Errors
    /// Rejects missing input, invalid definitions or duplicate tool names.
    pub fn new(
        format: Format,
        model: &str,
        system: Option<&str>,
        prompt: &str,
        max_output: u32,
        tools: &[Tool<'_>],
    ) -> Result<Self, Error> {
        if model.trim().is_empty() || prompt.is_empty() || max_output == 0 {
            return Err(Error::Request);
        }
        let mut names = BTreeSet::new();
        let mut definitions = Vec::new();
        for tool in tools {
            if tool.name.trim().is_empty()
                || !tool.schema.is_object()
                || !names.insert(tool.name.to_owned())
            {
                return Err(Error::Request);
            }
            let mut definition = json!({"name":tool.name,"description":tool.description});
            if format == Format::Messages {
                definition["input_schema"] = tool.schema.clone();
            } else {
                definition["parameters"] = tool.schema.clone();
            }
            match format {
                Format::ChatCompletions => {
                    definition = json!({"type":"function","function":definition});
                }
                Format::Responses => definition["type"] = json!("function"),
                _ => {}
            }
            definitions.push(definition);
        }
        let mut body = match format {
            Format::Messages => json!({"model":model,"max_tokens":max_output,
                "messages":[{"role":"user","content":prompt}]}),
            Format::ChatCompletions => json!({"model":model,"max_completion_tokens":max_output,
                "messages":[{"role":"user","content":prompt}]}),
            Format::Responses => json!({"model":model,"max_output_tokens":max_output,
                "input":[{"role":"user","content":prompt}]}),
            Format::GenerateContent => json!({"generationConfig":{"maxOutputTokens":max_output},
                "contents":[{"role":"user","parts":[{"text":prompt}]}]}),
        };
        if let Some(system) = system {
            match format {
                Format::Messages => body["system"] = json!(system),
                Format::ChatCompletions => body["messages"]
                    .as_array_mut()
                    .ok_or(Error::Request)?
                    .insert(0, json!({"role":"system","content":system})),
                Format::Responses => body["instructions"] = json!(system),
                Format::GenerateContent => {
                    body["systemInstruction"] = json!({"parts":[{"text":system}]});
                }
            }
        }
        if !definitions.is_empty() {
            body["tools"] = if format == Format::GenerateContent {
                json!([{"functionDeclarations":definitions}])
            } else {
                Value::Array(definitions)
            };
        }
        Ok(Self {
            format,
            model: model.to_owned(),
            body,
            names,
            hosted: None,
        })
    }

    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    #[must_use]
    pub fn body(&self) -> &Value {
        &self.body
    }

    #[must_use]
    pub fn format(&self) -> Format {
        self.format
    }

    /// Disable function calls for this generation. Preserve prior calls,
    /// responses, reasoning and host instructions. This does not add a
    /// prompt or change the requested output schema.
    #[must_use]
    pub fn without_tools(mut self) -> Self {
        if let Some(body) = self.body.as_object_mut() {
            for field in [
                "tools",
                "tool_choice",
                "parallel_tool_calls",
                "toolConfig",
                "tool_config",
                "functions",
                "function_call",
            ] {
                body.remove(field);
            }
        }
        self.names.clear();
        if let Some(hosted) = &mut self.hosted {
            hosted.clear();
        }
        self
    }

    /// Attach host-selected native options, such as storage, reasoning or
    /// sampling settings. Never merge arbitrary client metadata into a request.
    ///
    /// # Errors
    /// Rejects collisions, changes to routing or conversation fields, and
    /// bodies over the generation byte budget.
    pub fn with_options(mut self, options: Value) -> Result<Self, Error> {
        let Value::Object(options) = options else {
            return Err(Error::Request);
        };
        for (key, value) in options {
            if self.format == Format::GenerateContent && key == "generationConfig" {
                let Value::Object(settings) = value else {
                    return Err(Error::Request);
                };
                let target = self.body["generationConfig"]
                    .as_object_mut()
                    .ok_or(Error::Request)?;
                for (field, setting) in settings {
                    if target.insert(field, setting).is_some() {
                        return Err(Error::Request);
                    }
                }
                continue;
            }
            if matches!(
                key.as_str(),
                "stream"
                    | "model"
                    | "tools"
                    | "messages"
                    | "input"
                    | "contents"
                    | "system"
                    | "instructions"
                    | "systemInstruction"
                    | "previous_response_id"
                    | "conversation"
            ) || self.body.get(&key).is_some()
            {
                return Err(Error::Request);
            }
            self.body[key] = value;
        }
        if serde_json::to_vec(&self.body)
            .map_err(|_| Error::Request)?
            .len()
            > MAX_BODY
        {
            return Err(Error::Limit);
        }
        Ok(self)
    }

    /// Consume one complete response. Validate tool inputs and authorize them
    /// independently before executing anything. Native errors remain private.
    ///
    /// # Errors
    /// Rejects oversized or malformed replies, unknown functions, duplicate IDs
    /// and calls in incomplete generations.
    pub fn receive(self, bytes: &[u8]) -> Result<Step, Error> {
        if bytes.len() > MAX_BODY {
            return Err(Error::Limit);
        }
        let value: Value = serde_json::from_slice(bytes).map_err(|_| Error::Response)?;
        self.decode(&value)
    }

    fn decode(mut self, value: &Value) -> Result<Step, Error> {
        if value.get("error").is_some_and(|v| !v.is_null()) {
            return Err(Error::Response);
        }
        let mut reply = Decoded::default();
        let (history, items, stop) = match self.format {
            Format::Messages => {
                if value["role"] != "assistant" {
                    return Err(Error::Response);
                }
                let blocks = &value["content"];
                reply.messages(blocks)?;
                (
                    "messages",
                    vec![json!({"role":"assistant","content":blocks})],
                    &value["stop_reason"],
                )
            }
            Format::GenerateContent => {
                let candidate = &value["candidates"][0];
                let content = &candidate["content"];
                if content["role"] != "model" {
                    return Err(Error::Response);
                }
                reply.gemini(&content["parts"])?;
                (
                    "contents",
                    vec![content.clone()],
                    &candidate["finishReason"],
                )
            }
            Format::ChatCompletions => {
                let choice = &value["choices"][0];
                let message = &choice["message"];
                if message["role"] != "assistant" {
                    return Err(Error::Response);
                }
                reply.chat(message)?;
                ("messages", vec![message.clone()], &choice["finish_reason"])
            }
            Format::Responses => {
                let output = value["output"].as_array().ok_or(Error::Response)?;
                reply.responses(output)?;
                ("input", output.clone(), &value["status"])
            }
        };
        let stop = stop.as_str().map(str::to_owned);
        if !reply.calls.is_empty() {
            let expected = match self.format {
                Format::Messages => "tool_use",
                Format::ChatCompletions => "tool_calls",
                Format::Responses => "completed",
                Format::GenerateContent => "STOP",
            };
            if stop.as_deref() != Some(expected)
                || reply.calls.iter().any(|c| !self.names.contains(&c.name))
            {
                return Err(Error::Response);
            }
        }
        self.body[history]
            .as_array_mut()
            .ok_or(Error::Request)?
            .extend(items);
        Ok(Step {
            request: self,
            calls: reply.calls,
            text: reply.text,
            stop,
            stop_sequence: value["stop_sequence"].as_str().map(str::to_owned),
            usage: value
                .get("usage")
                .or_else(|| value.get("usageMetadata"))
                .cloned(),
        })
    }
}

#[derive(Default)]
struct Decoded {
    text: String,
    calls: Vec<Call>,
    ids: BTreeSet<String>,
}

impl Decoded {
    fn call(&mut self, id: Option<&Value>, name: &Value, args: &Value) -> Result<(), Error> {
        let id = id.map(present).transpose()?.map(str::to_owned);
        if id.as_ref().is_some_and(|key| !self.ids.insert(key.clone())) || !args.is_object() {
            return Err(Error::Response);
        }
        self.calls.push(Call {
            id,
            name: present(name)?.to_owned(),
            arguments: args.clone(),
        });
        Ok(())
    }

    fn messages(&mut self, content: &Value) -> Result<(), Error> {
        for block in content.as_array().ok_or(Error::Response)? {
            match block["type"].as_str() {
                Some("text") => self
                    .text
                    .push_str(block["text"].as_str().ok_or(Error::Response)?),
                Some("tool_use") => {
                    self.call(Some(&block["id"]), &block["name"], &block["input"])?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn gemini(&mut self, parts: &Value) -> Result<(), Error> {
        for part in parts.as_array().ok_or(Error::Response)? {
            if let Some(call) = part.get("functionCall") {
                self.call(call.get("id"), &call["name"], &call["args"])?;
            } else if part["thought"] != true
                && let Some(text) = part["text"].as_str()
            {
                self.text.push_str(text);
            }
        }
        Ok(())
    }

    fn chat(&mut self, message: &Value) -> Result<(), Error> {
        if let Some(text) = message["content"].as_str() {
            self.text.push_str(text);
        }
        if let Some(calls) = message.get("tool_calls").filter(|v| !v.is_null()) {
            for call in calls.as_array().ok_or(Error::Response)? {
                if call["type"] != "function" {
                    return Err(Error::Response);
                }
                let function = &call["function"];
                let args = serde_json::from_str(present(&function["arguments"])?)
                    .map_err(|_| Error::Response)?;
                self.call(Some(&call["id"]), &function["name"], &args)?;
            }
        }
        Ok(())
    }

    fn responses(&mut self, output: &[Value]) -> Result<(), Error> {
        for item in output {
            match item["type"].as_str() {
                Some("function_call") => {
                    let args = serde_json::from_str(present(&item["arguments"])?)
                        .map_err(|_| Error::Response)?;
                    self.call(Some(&item["call_id"]), &item["name"], &args)?;
                }
                Some("message") if item["role"] == "assistant" => {
                    for block in item["content"].as_array().ok_or(Error::Response)? {
                        if block["type"] == "output_text" {
                            self.text
                                .push_str(block["text"].as_str().ok_or(Error::Response)?);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Step {
    /// True for application-defined functions, including explicitly attached
    /// gateway tools. A client-provided definition alone never selects a host
    /// tool. Authorization is still required for each actual call.
    #[must_use]
    pub fn host_tool(&self, name: &str) -> bool {
        self.request
            .hosted
            .as_ref()
            .unwrap_or(&self.request.names)
            .contains(name)
    }

    /// Resolve one batch using host-selected handlers. The review callback
    /// sees every call before any handler runs. Rejecting one call aborts
    /// the batch. The host owns schema validation, authorization, sandboxing
    /// and recovery after a partially executed batch.
    ///
    /// # Errors
    /// Returns any host refusal or execution failure. Never retries calls.
    pub fn dispatch<H>(
        self,
        mut review: impl FnMut(&Call) -> Result<H, Error>,
        mut execute: impl FnMut(H, &Call) -> Result<String, Error>,
    ) -> Result<Request, Error> {
        let permits = self
            .calls
            .iter()
            .map(&mut review)
            .collect::<Result<Vec<_>, _>>()?;
        let mut results = Vec::new();
        for (index, (permit, call)) in permits.into_iter().zip(&self.calls).enumerate() {
            results.push((index, execute(permit, call)?));
        }
        self.respond(results)
    }

    #[must_use]
    pub fn calls(&self) -> &[Call] {
        &self.calls
    }

    /// Return one host-supplied text result per call. Results may arrive in any
    /// order. The next request restores the native call order and identifiers.
    ///
    /// # Errors
    /// Refuses missing, repeated, extra or out-of-range call indices.
    pub fn respond(
        mut self,
        answers: impl IntoIterator<Item = (usize, String)>,
    ) -> Result<Request, Error> {
        if self.calls.is_empty() {
            return Err(Error::Request);
        }
        let mut slots = vec![None; self.calls.len()];
        for (index, text) in answers {
            let slot = slots.get_mut(index).ok_or(Error::Request)?;
            if slot.replace(text).is_some() {
                return Err(Error::Request);
            }
        }
        let format = self.request.format;
        let mut results = Vec::new();
        for (call, slot) in self.calls.into_iter().zip(slots) {
            let text = slot.ok_or(Error::Request)?;
            results.push(match format {
                Format::Messages => {
                    json!({"type":"tool_result","tool_use_id":call.id,"content":text})
                }
                Format::ChatCompletions => {
                    json!({"role":"tool","tool_call_id":call.id,"content":text})
                }
                Format::Responses => {
                    json!({"type":"function_call_output","call_id":call.id,"output":text})
                }
                Format::GenerateContent => {
                    let mut response = json!({"name":call.name,"response":{"output":text}});
                    if let Some(id) = call.id {
                        response["id"] = json!(id);
                    }
                    json!({"functionResponse":response})
                }
            });
        }
        let (key, items) = match format {
            Format::Messages => ("messages", vec![json!({"role":"user","content":results})]),
            Format::ChatCompletions => ("messages", results),
            Format::Responses => ("input", results),
            Format::GenerateContent => ("contents", vec![json!({"role":"user","parts":results})]),
        };
        self.request.body[key]
            .as_array_mut()
            .ok_or(Error::Request)?
            .extend(items);
        if self.request.hosted.is_some()
            && serde_json::to_vec(&self.request.body)
                .map_err(|_| Error::Request)?
                .len()
                > MAX_BODY
        {
            return Err(Error::Limit);
        }
        Ok(self.request)
    }
}
