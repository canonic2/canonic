//! Decode primary Claude stream events independently of process ownership.
use crate::{Error, Exchange, NativeProcess};
use serde_json::Value;

/// Per-turn event filter and client tool validator. The default accepts plain text.
#[derive(Default)]
pub struct ClaudeDecoder {
    streamed: bool,
    finished: bool,
    names: Vec<String>,
    required: bool,
}

impl ClaudeDecoder {
    /// Select eligible tools from an already admitted Messages envelope.
    ///
    /// # Errors
    /// Rejects unsupported choices and required tools absent from the request.
    pub fn from_messages(data: &Value) -> Result<Self, Error> {
        let choice = &data["tool_choice"];
        let kind = choice["type"].as_str().unwrap_or("auto");
        if !matches!(kind, "auto" | "any" | "tool" | "none") {
            return Err(Error::Request);
        }
        let mut names = Vec::new();
        if kind != "none" {
            for tool in data["tools"].as_array().into_iter().flatten() {
                let name = tool["name"]
                    .as_str()
                    .filter(|n| !n.is_empty())
                    .ok_or(Error::Request)?;
                if kind != "tool" || choice["name"] == name {
                    names.push(name.to_owned());
                }
            }
        }
        let required = matches!(kind, "any" | "tool");
        if required && names.is_empty() {
            return Err(Error::Request);
        }
        Ok(Self {
            names,
            required,
            ..Self::default()
        })
    }

    /// Whether text deltas must be held for a structured decision.
    #[must_use]
    pub fn has_tools(&self) -> bool {
        !self.names.is_empty()
    }

    /// Filter a record from a private stream. Validate process completion
    /// separately before releasing the terminal event.
    ///
    /// # Errors
    /// Malformed primary output, an invalid tool decision or a repeated result.
    pub fn decode(&mut self, record: &Value) -> Result<Option<Event>, Error> {
        if self.finished {
            return Err(Error::Response);
        }
        if !record["parent_tool_use_id"].is_null() {
            return Ok(None);
        }
        if record["type"] == "result" {
            self.finished = true;
            return self.result(record).map(Some);
        }
        let delta = &record["event"]["delta"];
        if !self.has_tools() && record["type"] == "stream_event" && delta["type"] == "text_delta" {
            let text = delta["text"].as_str().ok_or(Error::Response)?;
            self.streamed = true;
            return Ok(Some(Event::Text(text.to_owned())));
        }
        Ok(None)
    }

    fn result(&self, record: &Value) -> Result<Event, Error> {
        // A busy or overloaded provider can still answer a later attempt.
        let status = record["api_error_status"].as_u64().unwrap_or_default();
        if (400..500).contains(&status) && !matches!(status, 408 | 409 | 429) {
            return Err(Error::Refused);
        }
        if status >= 400 || record["is_error"] != false || record["subtype"] != "success" {
            return Err(Error::Response);
        }
        let usage = &record["usage"];
        let counts = serde_json::json!({
            "input_tokens":usage["input_tokens"].as_u64(),
            "output_tokens":usage["output_tokens"].as_u64(),
            "cache_read_input_tokens":usage["cache_read_input_tokens"].as_u64(),
            "cache_creation_input_tokens":usage["cache_creation_input_tokens"].as_u64(),
        });
        let value = &record["structured_output"];
        let block = if self.names.is_empty() {
            let text = record["result"].as_str().ok_or(Error::Response)?;
            if self.streamed {
                None
            } else {
                Some(serde_json::json!({"type":"text","text":text}))
            }
        } else if value["kind"] == "text" && !self.required {
            let text = value["text"].as_str().ok_or(Error::Response)?;
            Some(serde_json::json!({"type":"text","text":text}))
        } else if value["kind"] == "tool" && self.names.iter().any(|name| value["name"] == *name) {
            let input: Value =
                serde_json::from_str(value["arguments"].as_str().ok_or(Error::Response)?)
                    .map_err(|_| Error::Response)?;
            if !input.is_object() {
                return Err(Error::Response);
            }
            Some(serde_json::json!({"type":"tool_use","name":value["name"],"input":input}))
        } else {
            return Err(Error::Response);
        };
        Ok(Event::Done {
            block,
            usage: counts,
        })
    }
}

/// The consumer assigns its own message and tool identifiers.
#[derive(Debug)]
pub enum Event {
    /// A plain text delta. Tool decisions are buffered until validated.
    Text(String),
    /// Final content when no deltas were emitted, plus observed token counts.
    Done { block: Option<Value>, usage: Value },
}

/// Validated output from a single exchange.
pub struct Turn {
    exchange: Option<Exchange>,
    decoder: ClaudeDecoder,
    reusable: Option<NativeProcess>,
}

impl Turn {
    /// Decode an exchange using an application-selected tool contract.
    #[must_use]
    pub fn new(exchange: Exchange, decoder: ClaudeDecoder) -> Self {
        Self {
            exchange: Some(exchange),
            decoder,
            reusable: None,
        }
    }

    /// Recover an interactive child only after a successful terminal event.
    #[must_use]
    pub fn into_process(self) -> Option<NativeProcess> {
        self.reusable
    }

    /// Receive a delta or validated terminal result. Dropping or cancelling
    /// an unfinished read discards the child.
    ///
    /// # Errors
    /// A failed exit, invalid result, size limit or expired deadline ends the turn.
    pub async fn next_event(&mut self) -> Result<Event, Error> {
        let mut exchange = self.exchange.take().ok_or(Error::Response)?;
        loop {
            let record = exchange.next_record().await?;
            if let Some(event) = self.decoder.decode(&record)? {
                match event {
                    Event::Text(_) => self.exchange = Some(exchange),
                    Event::Done { .. } => self.reusable = exchange.finish().await?,
                }
                return Ok(event);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_client_tools_and_validated_results_leave_the_turn() {
        let request = json!({"tools":[{"name":"read"},{"name":"write"}],"tool_choice":{"type":"tool","name":"read"}});
        let decode = |record: &Value| {
            ClaudeDecoder::from_messages(&request)
                .unwrap()
                .decode(record)
        };
        let mut record = json!({"type":"result","subtype":"success","is_error":false,"session_id":"local","usage":{"input_tokens":4,"private":"value"},"structured_output":{"kind":"tool","name":"read","arguments":"{\"file\":\"a\"}"}});
        let Event::Done {
            block: Some(block),
            usage,
        } = decode(&record).unwrap().unwrap()
        else {
            panic!()
        };
        assert_eq!(
            block,
            json!({"type":"tool_use","name":"read","input":{"file":"a"}})
        );
        assert_eq!(usage["input_tokens"], 4);
        assert!(usage.get("private").is_none());
        record["structured_output"]["name"] = "write".into();
        assert!(decode(&record).is_err());
        record["structured_output"]["name"] = "read".into();
        record["structured_output"]["arguments"] = "[]".into();
        assert!(decode(&record).is_err());
        record["structured_output"] = json!({"kind":"text","text":"answer"});
        assert!(decode(&record).is_err());
        record["is_error"] = true.into();
        assert!(ClaudeDecoder::default().decode(&record).is_err());
    }

    #[test]
    fn a_refused_request_differs_from_one_worth_repeating() {
        for (status, is_error, refused) in [
            (401, true, true),
            (403, false, true),
            (429, true, false),
            (529, false, false),
        ] {
            let record = json!({"type":"result","subtype":"success","is_error":is_error,"api_error_status":status,"result":"API Error: private"});
            let error = ClaudeDecoder::default().decode(&record).unwrap_err();
            assert_eq!(matches!(error, Error::Refused), refused, "{status}");
            assert!(!error.to_string().contains("private"));
        }
        let record = json!({"type":"result","subtype":"success","is_error":false,"api_error_status":null,"result":"ok"});
        assert!(ClaudeDecoder::default().decode(&record).is_ok());
    }
}
