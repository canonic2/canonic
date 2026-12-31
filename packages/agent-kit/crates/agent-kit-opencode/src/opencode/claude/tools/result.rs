//! Adapt already authorized tool output. No URL is fetched and no
//! instruction, attachment label or cancellation text is inserted.
use super::Invalid;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use url::Url;

/// Text and media conventions belong to the application. With no
/// placeholder, omit non-MCP blocks from MCP and supply them via the hook.
#[derive(Default, Clone, Copy)]
pub struct Options<'a> {
    pub denied: Option<&'a str>,
    pub placeholder: Option<&'a str>,
    pub media_marker: Option<&'a str>,
}

#[derive(serde::Serialize)]
pub struct Reply {
    pub mcp: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replacement: Option<Vec<Value>>,
}

fn text(body: &str) -> Value {
    json!({"type":"text","text":body})
}

fn media(item: &Value) -> Result<Value, Invalid> {
    let remote = item["type"] == "image-url";
    let mime = if remote {
        "image/png"
    } else {
        item["mediaType"].as_str().ok_or(Invalid)?
    };
    let kind = match mime {
        "image/png" | "image/jpeg" | "image/webp" | "image/gif" => "image",
        "application/pdf" => "document",
        _ => return Err(Invalid),
    };
    let source = if remote {
        let url = Url::parse(item["url"].as_str().ok_or(Invalid)?).map_err(|_| Invalid)?;
        if !matches!(url.scheme(), "https" | "http")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(Invalid);
        }
        json!({"type":"url","url":url.as_str()})
    } else {
        let data = item["data"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(Invalid)?;
        json!({"type":"base64","media_type":mime,"data":data})
    };
    let mut block = json!({"type":kind,"source":source});
    if kind == "document"
        && let Some(title) = item["filename"].as_str().filter(|s| !s.is_empty())
    {
        block["title"] = json!(title);
    }
    Ok(block)
}

fn part(value: &Value) -> Result<Value, Invalid> {
    match value["type"].as_str() {
        Some("text") => Ok(text(value["text"].as_str().ok_or(Invalid)?)),
        Some("file" | "image-data" | "file-data" | "image-url") => media(value),
        _ => Err(Invalid),
    }
}

impl Reply {
    /// Translate an SDK output and any separately admitted files.
    /// The caller authorizes every URL and validates size, content and MIME
    /// type before conversion. A replacement preserves the complete order.
    ///
    /// # Errors
    /// Refuses malformed values and unsupported content instead of
    /// inserting explanatory text.
    pub fn convert(
        output: &Value,
        files: &[Value],
        failed: bool,
        options: Options<'_>,
    ) -> Result<Self, Invalid> {
        let value = &output["value"];
        let kind = output["type"].as_str().ok_or(Invalid)?;
        let mut blocks = match kind {
            "text" | "error-text" => vec![text(value.as_str().ok_or(Invalid)?)],
            "json" | "error-json" if output.get("value").is_some() => {
                vec![text(&value.to_string())]
            }
            "execution-denied" => output["reason"]
                .as_str()
                .or(options.denied)
                .map(text)
                .into_iter()
                .collect(),
            "content" => value
                .as_array()
                .ok_or(Invalid)?
                .iter()
                .map(part)
                .collect::<Result<_, _>>()?,
            _ => return Err(Invalid),
        };
        for file in files {
            if file["type"] != "file" {
                return Err(Invalid);
            }
            blocks.push(media(file)?);
        }
        let mut replace = false;
        let mut content = Vec::new();
        for block in &blocks {
            let source = &block["source"];
            if block["type"] == "text" {
                content.push(block.clone());
            } else if block["type"] == "image" && source["type"] == "base64" {
                content.push(
                    json!({"type":"image","mimeType":source["media_type"],"data":source["data"]}),
                );
            } else {
                replace = true;
                if let Some(placeholder) = options.placeholder {
                    content.push(text(placeholder));
                }
            }
        }
        let error = failed || matches!(kind, "execution-denied" | "error-text" | "error-json");
        Ok(Self {
            mcp: json!({"content":content,"isError":error}),
            replacement: replace.then_some(blocks),
        })
    }
}

pub struct Batch {
    pub results: BTreeMap<String, Reply>,
    pub end: usize,
    pub aborted: bool,
}

fn attached<'a>(message: &'a Value, marker: &str) -> Option<&'a [Value]> {
    let (head, files) = message["content"].as_array()?.split_first()?;
    (message["role"] == "user"
        && head["type"] == "text"
        && head["text"] == marker
        && !files.is_empty()
        && files.iter().all(|file| file["type"] == "file"))
    .then_some(files)
}

impl Batch {
    /// Collect consecutive tool messages. Attach marked media only to
    /// the last result of its group. Stop at unrelated user input.
    ///
    /// # Errors
    /// Rejects invalid boundaries, duplicate call IDs and unsupported output.
    pub fn collect(
        messages: &[Value],
        start: usize,
        options: Options<'_>,
    ) -> Result<Self, Invalid> {
        if start > messages.len() {
            return Err(Invalid);
        }
        let mut results = BTreeMap::new();
        let mut aborted = false;
        let mut end = start;
        let mut pos = start;
        while let Some(message) = messages.get(pos) {
            if message["role"] == "system" {
                pos += 1;
                continue;
            }
            if message["role"] != "tool" {
                break;
            }
            let mut tools = message["content"]
                .as_array()
                .ok_or(Invalid)?
                .iter()
                .filter(|part| part["type"] == "tool-result")
                .peekable();
            pos += 1;
            if tools.peek().is_none() {
                continue;
            }
            let files = options
                .media_marker
                .and_then(|marker| attached(messages.get(pos)?, marker))
                .unwrap_or_default();
            pos += usize::from(!files.is_empty());
            while let Some(tool) = tools.next() {
                let id = tool["toolCallId"].as_str().ok_or(Invalid)?;
                if id.trim().is_empty() || results.contains_key(id) {
                    return Err(Invalid);
                }
                let flags = &tool["providerOptions"][super::super::ID];
                aborted |= flags["toolAborted"] == true;
                let extra = if tools.peek().is_none() { files } else { &[] };
                results.insert(
                    id.to_owned(),
                    Reply::convert(&tool["output"], extra, flags["toolError"] == true, options)?,
                );
            }
            end = pos;
        }
        Ok(Self {
            results,
            end,
            aborted,
        })
    }
}
