//! Mirror request fields for Streamable HTTP. Project only the validated
//! property paths of a tool or event on this connection.
use super::{Failure, Headers};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use canonic_mcp_kit::{http, modern};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) fn reserved(key: &str) -> bool {
    key.starts_with("mcp-")
        || matches!(
            key,
            "accept"
                | "content-type"
                | "content-length"
                | "host"
                | "connection"
                | "transfer-encoding"
                | "upgrade"
                | "te"
                | "trailer"
                | "expect"
                | "proxy-authorization"
                | "last-event-id"
        )
}

fn encode(value: &str) -> Result<String, Failure> {
    if value.len() > http::MAX_NAME_BYTES {
        return Err(Failure::Unavailable);
    }
    if !value.is_empty()
        && value.bytes().all(|b| (32..=126).contains(&b))
        && value.trim() == value
        && !(value.starts_with("=?base64?") && value.ends_with("?="))
    {
        return Ok(value.to_owned());
    }
    Ok(format!("=?base64?{}?=", STANDARD.encode(value)))
}

struct Parameter {
    header: String,
    path: Vec<String>,
}

fn collect(schema: &Value, path: &mut Vec<String>, output: &mut Vec<Parameter>) {
    if let Some(name) = schema["x-mcp-header"].as_str() {
        output.push(Parameter {
            header: format!("{}{name}", http::PARAMETER_HEADER_PREFIX).to_ascii_lowercase(),
            path: path.clone(),
        });
    }
    if let Some(properties) = schema["properties"].as_object() {
        for (name, subschema) in properties {
            path.push(name.clone());
            collect(subschema, path, output);
            path.pop();
        }
    }
}

impl Parameter {
    fn insert(&self, args: &Value, headers: &mut Headers) -> Result<(), Failure> {
        let Some(value) = self.path.iter().try_fold(args, |node, key| node.get(key)) else {
            return Ok(());
        };
        let text = match value {
            Value::Null => return Ok(()),
            Value::String(value) => encode(value)?,
            Value::Bool(value) => value.to_string(),
            Value::Number(n) => n
                .as_i64()
                .filter(|n| n.unsigned_abs() <= 9_007_199_254_740_991)
                .ok_or(Failure::Unavailable)?
                .to_string(),
            _ => return Err(Failure::Unavailable),
        };
        headers.insert(self.header.clone(), text);
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Mirror {
    tools: BTreeMap<String, Vec<Parameter>>,
    events: BTreeMap<String, Vec<Parameter>>,
}

// Use only with the checked schema from the current event catalog.
pub(super) fn event(schema: &Value, args: &Value) -> Result<Headers, Failure> {
    let mut fields = Vec::new();
    collect(schema, &mut Vec::new(), &mut fields);
    let mut headers = Headers::new();
    for param in fields {
        param.insert(args, &mut headers)?;
    }
    Ok(headers)
}

impl Mirror {
    pub(super) fn list(&mut self, frame: &Value, reply: &mut Value) -> Result<(), Failure> {
        let events = frame["method"] == "events/list";
        let (items, fields) = if events {
            ("events", &mut self.events)
        } else {
            ("tools", &mut self.tools)
        };
        if frame["params"].get("cursor").is_none() {
            fields.clear();
        }
        if reply.get("error").is_some() {
            return Ok(());
        }
        let entries = reply["result"][items]
            .as_array_mut()
            .ok_or(Failure::Unavailable)?;
        if entries.len() > 1024 {
            return Err(Failure::Unavailable);
        }
        let mut invalid = false;
        entries.retain(|entry| {
            if events && !crate::mcp::events::valid(entry) {
                return false;
            }
            let Some(name) = entry["name"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
            else {
                invalid = true;
                return false;
            };
            if fields.len() >= 1024 || fields.contains_key(name) {
                invalid = true;
                return false;
            }
            let schema = &entry["inputSchema"];
            if !events && !crate::mcp::valid_headers(schema) {
                return false;
            }
            let mut params = Vec::new();
            collect(schema, &mut Vec::new(), &mut params);
            fields.insert(name.to_owned(), params);
            true
        });
        if invalid {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }

    pub(super) fn add(&self, frame: &Value, headers: &mut Headers) -> Result<(), Failure> {
        let method = frame["method"].as_str().ok_or(Failure::Unavailable)?;
        let params = &frame["params"];
        if params["_meta"][modern::VERSION_KEY] != modern::PROTOCOL_VERSION
            || method.is_empty()
            || !method.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(Failure::Unavailable);
        }
        headers.insert(http::METHOD_HEADER.to_ascii_lowercase(), method.into());
        let key = match method {
            "tools/call" | "prompts/get" | "events/poll" => "name",
            "resources/read" => "uri",
            _ => return Ok(()),
        };
        let name = params[key].as_str().ok_or(Failure::Unavailable)?;
        if method != "events/poll" {
            headers.insert(http::NAME_HEADER.to_ascii_lowercase(), encode(name)?);
        }
        let fields = match method {
            "tools/call" => &self.tools,
            "events/poll" => &self.events,
            _ => return Ok(()),
        };
        for param in fields.get(name).ok_or(Failure::Unavailable)? {
            param.insert(&params["arguments"], headers)?;
        }
        Ok(())
    }
}
