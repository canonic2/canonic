//! Transport-independent Messages gateway. The application selects the
//! account and destination and enforces its own admission and output policy.
mod history;
mod reply;
pub use reply::{Continuation, Output, Stream};

use super::{Error, Format, MAX_BODY, Request, Step, Tool};
use crate::messages;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// An application-approved model mapping. Never derive upstream credentials
/// or the destination from client-provided routing fields.
pub struct Route<'a> {
    pub alias: &'a str,
    pub model: &'a str,
    pub format: Format,
    pub max_output: u32,
}

/// Upstream request and requested downstream delivery. The host may choose
/// to use a different transport upstream.
pub struct Delivery {
    pub request: Request,
    pub streaming: bool,
}

impl Route<'_> {
    /// Translate a Messages request. Preserve explicit model content and
    /// function history. Select the upstream delivery mode independently via
    /// `Request::stream`. No system instructions are added.
    ///
    /// # Errors
    /// Rejects mismatched aliases, unsupported fields and ambiguous histories.
    pub fn prepare(&self, bytes: &[u8]) -> Result<Request, Error> {
        Ok(self.decode(bytes, &[])?.request)
    }

    /// Optionally add selected application tools after checking the original
    /// client envelope. Neither side may shadow the other's tool definitions.
    ///
    /// # Errors
    /// Rejects invalid requests, name collisions and oversized bodies.
    pub fn decode(&self, bytes: &[u8], host_tools: &[Tool<'_>]) -> Result<Delivery, Error> {
        if bytes.len() > MAX_BODY {
            return Err(Error::Limit);
        }
        let mut source: Value = serde_json::from_slice(bytes).map_err(|_| Error::Request)?;
        if self.model.trim().is_empty() || self.alias.trim().is_empty() {
            return Err(Error::Configuration);
        }
        let mut hosted = BTreeSet::new();
        if !host_tools.is_empty() {
            let tools = source
                .as_object_mut()
                .ok_or(Error::Request)?
                .entry("tools")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or(Error::Request)?;
            for tool in host_tools {
                hosted.insert(tool.name.to_owned());
                tools.push(json!({"name":tool.name,"description":tool.description,"input_schema":tool.schema}));
            }
        }
        let prepared =
            messages::prepare_value(self.alias, self.max_output, &source).ok_or(Error::Request)?;
        if prepared.json.len() > MAX_BODY {
            return Err(Error::Limit);
        }
        let tools = source["tools"].as_array().map_or(&[][..], Vec::as_slice);
        let mut names = BTreeSet::new();
        for tool in tools {
            if !names.insert(string(&tool["name"])?.to_owned()) {
                return Err(Error::Request);
            }
        }
        if source["tool_choice"]["type"] == "tool" {
            let selected = string(&source["tool_choice"]["name"])?;
            if hosted.contains(selected) || !names.contains(selected) {
                return Err(Error::Request);
            }
        }
        let body = if self.format == Format::Messages {
            source["model"] = json!(self.model);
            source
                .as_object_mut()
                .ok_or(Error::Request)?
                .remove("stream");
            source
        } else {
            let mut target = base(self.format, self.model, prepared.max_tokens);
            options(self.format, &source, &mut target)?;
            definitions(self.format, tools, &mut target)?;
            history::translate(self.format, &source, &mut target)?;
            target
        };
        if serde_json::to_vec(&body).map_err(|_| Error::Request)?.len() > MAX_BODY {
            return Err(Error::Limit);
        }
        Ok(Delivery {
            streaming: prepared.streaming,
            request: Request {
                model: self.model.into(),
                format: self.format,
                body,
                names,
                hosted: Some(hosted),
            },
        })
    }
}

fn base(format: Format, model: &str, limit: u32) -> Value {
    match format {
        Format::ChatCompletions => {
            json!({"model":model,"max_completion_tokens":limit,"messages":[]})
        }
        Format::Responses => json!({"model":model,"max_output_tokens":limit,"input":[]}),
        Format::GenerateContent => {
            json!({"generationConfig":{"maxOutputTokens":limit},"contents":[]})
        }
        Format::Messages => Value::Null,
    }
}

fn string(value: &Value) -> Result<&str, Error> {
    value.as_str().ok_or(Error::Request)
}

fn reject(value: &Value, keys: &[&str]) -> Result<(), Error> {
    if keys.iter().any(|&key| value.get(key).is_some()) {
        return Err(Error::Request);
    }
    Ok(())
}

fn definitions(format: Format, tools: &[Value], body: &mut Value) -> Result<(), Error> {
    if tools.is_empty() {
        return Ok(());
    }
    let mut output = Vec::new();
    for tool in tools {
        reject(tool, &["cache_control", "defer_loading"])?;
        let mut definition = json!({"name":tool["name"],"parameters":tool["input_schema"]});
        if let Some(description) = tool.get("description") {
            definition["description"].clone_from(description);
        }
        if let Some(strict) = tool.get("strict") {
            if format == Format::GenerateContent {
                return Err(Error::Request);
            }
            definition["strict"].clone_from(strict);
        } else if format == Format::Responses {
            // Responses otherwise normalizes functions to strict schemas.
            definition["strict"] = json!(false);
        }
        match format {
            Format::Responses => definition["type"] = json!("function"),
            Format::ChatCompletions => {
                definition = json!({"type":"function","function":definition});
            }
            _ => {}
        }
        output.push(definition);
    }
    body["tools"] = if format == Format::GenerateContent {
        json!([{"functionDeclarations":output}])
    } else {
        Value::Array(output)
    };
    Ok(())
}

fn choice(format: Format, selection: &Value, body: &mut Value) -> Result<(), Error> {
    let kind = string(&selection["type"])?;
    if let Some(disabled) = selection.get("disable_parallel_tool_use") {
        if format == Format::GenerateContent {
            return Err(Error::Request);
        }
        body["parallel_tool_calls"] = json!(disabled != true);
    }
    if format == Format::GenerateContent {
        body["toolConfig"]["functionCallingConfig"] = match kind {
            "tool" => json!({"mode":"ANY","allowedFunctionNames":[selection["name"]]}),
            "any" => json!({"mode":"ANY"}),
            "auto" => json!({"mode":"AUTO"}),
            "none" => json!({"mode":"NONE"}),
            _ => return Err(Error::Request),
        };
    } else {
        body["tool_choice"] = match kind {
            "tool" if format == Format::Responses => {
                json!({"type":"function","name":selection["name"]})
            }
            "tool" => json!({"type":"function","function":{"name":selection["name"]}}),
            "any" => json!("required"),
            "none" | "auto" => json!(kind),
            _ => return Err(Error::Request),
        };
    }
    Ok(())
}

fn options(format: Format, input: &Value, body: &mut Value) -> Result<(), Error> {
    reject(input, &["thinking", "cache_control"])?;
    if let Some(selection) = input.get("tool_choice") {
        choice(format, selection, body)?;
    }
    if let Some(config) = input.get("output_config") {
        reject(config, &["effort"])?;
        if let Some(shape) = config.get("format") {
            let schema = &shape["schema"];
            let specification = json!({"name":"output","schema":schema});
            match format {
                Format::ChatCompletions => {
                    body["response_format"] =
                        json!({"type":"json_schema","json_schema":specification});
                }
                Format::Responses => {
                    body["text"]["format"] =
                        json!({"type":"json_schema","name":"output","schema":schema});
                }
                Format::GenerateContent => {
                    body["generationConfig"]["responseMimeType"] = json!("application/json");
                    body["generationConfig"]["responseJsonSchema"].clone_from(schema);
                }
                Format::Messages => return Err(Error::Request),
            }
        }
    }
    for (source, gemini, openai) in [
        ("temperature", "temperature", "temperature"),
        ("top_p", "topP", "top_p"),
        ("top_k", "topK", ""),
        ("stop_sequences", "stopSequences", "stop"),
    ] {
        let Some(value) = input.get(source) else {
            continue;
        };
        if format == Format::GenerateContent {
            body["generationConfig"][gemini].clone_from(value);
        } else if openai.is_empty() || (openai == "stop" && format == Format::Responses) {
            return Err(Error::Request);
        } else {
            body[openai].clone_from(value);
        }
    }
    Ok(())
}
