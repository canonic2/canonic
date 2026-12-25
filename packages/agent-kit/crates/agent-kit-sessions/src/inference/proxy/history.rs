//! Only explicit transcript fields cross the provider boundary.
use super::{Error, Format, Value, json, reject, string};
use std::collections::{BTreeMap, BTreeSet};

fn blocks(value: &Value) -> Result<Vec<Value>, Error> {
    if let Some(text) = value.as_str() {
        return Ok(vec![json!({"type":"text","text":text})]);
    }
    value.as_array().cloned().ok_or(Error::Request)
}

fn text(value: &Value) -> Result<String, Error> {
    let mut output = String::new();
    for part in blocks(value)? {
        reject(&part, &["cache_control"])?;
        if part["type"] != "text" {
            return Err(Error::Request);
        }
        output.push_str(string(&part["text"])?);
    }
    Ok(output)
}

fn media(format: Format, part: &Value) -> Result<Value, Error> {
    reject(part, &["title", "context", "citations"])?;
    let source = &part["source"];
    let mime = string(&source["media_type"])?;
    let data = string(&source["data"])?;
    if source["type"] != "base64" {
        return Err(Error::Request);
    }
    if format == Format::GenerateContent {
        return Ok(json!({"inlineData":{"mimeType":mime,"data":data}}));
    }
    let uri = format!("data:{mime};base64,{data}");
    match (format, string(&part["type"])?) {
        (Format::ChatCompletions, "image") => {
            Ok(json!({"type":"image_url","image_url":{"url":uri}}))
        }
        (Format::Responses, "image") => Ok(json!({"type":"input_image","image_url":uri})),
        (Format::Responses, "document") => {
            Ok(json!({"type":"input_file","filename":"document.pdf","file_data":uri}))
        }
        _ => Err(Error::Request),
    }
}

#[derive(Default)]
struct Calls {
    seen: BTreeSet<String>,
    open: BTreeMap<String, String>,
}

impl Calls {
    fn add(&mut self, block: &Value, format: Format) -> Result<Value, Error> {
        let id = string(&block["id"])?;
        let name = string(&block["name"])?;
        if !self.seen.insert(id.into()) {
            return Err(Error::Request);
        }
        self.open.insert(id.into(), name.into());
        let args = &block["input"];
        match format {
            Format::ChatCompletions => Ok(
                json!({"type":"function","id":id,"function":{"name":name,"arguments":args.to_string()}}),
            ),
            Format::Responses => Ok(
                json!({"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}),
            ),
            Format::GenerateContent => {
                Ok(json!({"functionCall":{"id":id,"name":name,"args":args}}))
            }
            Format::Messages => Err(Error::Request),
        }
    }

    fn answer(&mut self, block: &Value, format: Format) -> Result<Value, Error> {
        let id = string(&block["tool_use_id"])?;
        let name = self.open.remove(id).ok_or(Error::Request)?;
        let output = block
            .get("content")
            .map(text)
            .transpose()?
            .unwrap_or_default();
        let failed = block["is_error"] == true;
        if failed && format != Format::GenerateContent {
            return Err(Error::Request);
        }
        match format {
            Format::ChatCompletions => {
                Ok(json!({"role":"tool","tool_call_id":id,"content":output}))
            }
            Format::Responses => {
                Ok(json!({"type":"function_call_output","call_id":id,"output":output}))
            }
            Format::GenerateContent => {
                let response = if failed {
                    json!({"error":output})
                } else {
                    json!({"output":output})
                };
                Ok(json!({"functionResponse":{"id":id,"name":name,"response":response}}))
            }
            Format::Messages => Err(Error::Request),
        }
    }
}

fn user(
    format: Format,
    blocks: Vec<Value>,
    calls: &mut Calls,
    items: &mut Vec<Value>,
) -> Result<(), Error> {
    let mut parts = Vec::new();
    for part in blocks {
        reject(&part, &["cache_control"])?;
        if part["type"] == "tool_result" {
            let result = calls.answer(&part, format)?;
            if format == Format::GenerateContent {
                parts.push(result);
            } else {
                items.push(result);
            }
            continue;
        }
        if !calls.open.is_empty() {
            return Err(Error::Request);
        }
        if part["type"] == "text" {
            parts.push(match format {
                Format::GenerateContent => json!({"text":part["text"]}),
                Format::Responses => json!({"type":"input_text","text":part["text"]}),
                _ => part,
            });
        } else if matches!(part["type"].as_str(), Some("image" | "document")) {
            parts.push(media(format, &part)?);
        } else {
            return Err(Error::Request);
        }
    }
    if !parts.is_empty() {
        items.push(if format == Format::GenerateContent {
            json!({"role":"user","parts":parts})
        } else {
            json!({"role":"user","content":parts})
        });
    }
    Ok(())
}

fn assistant(
    format: Format,
    blocks: Vec<Value>,
    calls: &mut Calls,
    items: &mut Vec<Value>,
) -> Result<(), Error> {
    if !calls.open.is_empty() {
        return Err(Error::Request);
    }
    let mut parts = Vec::new();
    let mut content = String::new();
    for part in blocks {
        reject(&part, &["cache_control"])?;
        let next = match string(&part["type"])? {
            "text" if format == Format::GenerateContent => json!({"text":part["text"]}),
            "text" if format == Format::Responses => {
                json!({"role":"assistant","content":part["text"]})
            }
            "text" if parts.is_empty() => {
                content.push_str(string(&part["text"])?);
                continue;
            }
            "tool_use" => calls.add(&part, format)?,
            _ => return Err(Error::Request),
        };
        parts.push(next);
    }
    match format {
        Format::GenerateContent => items.push(json!({"role":"model","parts":parts})),
        Format::Responses => items.extend(parts),
        Format::ChatCompletions => {
            let mut message = json!({"role":"assistant","content":content});
            if !parts.is_empty() {
                message["tool_calls"] = Value::Array(parts);
            }
            items.push(message);
        }
        Format::Messages => return Err(Error::Request),
    }
    Ok(())
}

pub(super) fn translate(format: Format, input: &Value, target: &mut Value) -> Result<(), Error> {
    let mut items = Vec::new();
    if let Some(instruction) = input.get("system") {
        let system = text(instruction)?;
        match format {
            Format::ChatCompletions => items.push(json!({"role":"system","content":system})),
            Format::Responses => target["instructions"] = Value::String(system),
            Format::GenerateContent => {
                target["systemInstruction"] = json!({"parts":[{"text":system}]});
            }
            Format::Messages => return Err(Error::Request),
        }
    }
    let mut calls = Calls::default();
    for turn in input["messages"].as_array().ok_or(Error::Request)? {
        let content = blocks(&turn["content"])?;
        if turn["role"] == "assistant" {
            assistant(format, content, &mut calls, &mut items)?;
        } else {
            user(format, content, &mut calls, &mut items)?;
        }
    }
    if !calls.open.is_empty() {
        return Err(Error::Request);
    }
    let key = match format {
        Format::Responses => "input",
        Format::GenerateContent => "contents",
        _ => "messages",
    };
    target[key] = Value::Array(items);
    Ok(())
}
