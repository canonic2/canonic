//! Convert one native session turn into a Messages response.
use super::Usage;
use crate::{Error, Event, Turn};
use serde_json::{Value, json};

/// An independent message identity. Provider session IDs never enter the response.
pub struct Reply {
    id: String,
    model: String,
    started: bool,
    usage: Option<Usage>,
}

impl Reply {
    /// Create a reply for a caller-visible model name.
    ///
    /// # Errors
    /// Fails if an independent identifier cannot be generated.
    pub fn new(model: &str) -> Result<Self, Error> {
        Ok(Self {
            id: crate::random_id()?,
            model: model.into(),
            started: false,
            usage: None,
        })
    }

    /// Counts are available only after the terminal event.
    #[must_use]
    pub fn usage(&self) -> Option<Usage> {
        self.usage
    }

    fn message(&self) -> Value {
        json!({"type":"message","id":format!("msg_{}",self.id),"role":"assistant",
            "model":self.model,"content":[],"stop_reason":null,"stop_sequence":null,
            "usage":{"input_tokens":0,"output_tokens":0}})
    }

    fn finish(&self, block: &mut Value) -> &'static str {
        if block["type"] == "tool_use" {
            block["id"] = format!("toolu_{}", self.id).into();
            "tool_use"
        } else {
            "end_turn"
        }
    }

    /// Collect an entire native turn as a Messages JSON body and its final counts.
    ///
    /// # Errors
    /// Propagates turn failures and rejects mixing streaming and buffered output.
    pub async fn json(self, mut turn: Turn) -> Result<(Vec<u8>, Usage), Error> {
        if self.started {
            return Err(Error::Response);
        }
        let mut text = String::new();
        loop {
            match turn.next_event().await? {
                Event::Text(delta) => text.push_str(&delta),
                Event::Done { block, usage } => {
                    let mut block = block.unwrap_or_else(|| json!({"type":"text","text":text}));
                    let mut message = self.message();
                    message["stop_reason"] = self.finish(&mut block).into();
                    message["content"] = json!([block]);
                    let mut counts = Usage::default();
                    counts.observe(&usage);
                    message["usage"] = usage;
                    return Ok((message.to_string().into_bytes(), counts));
                }
            }
        }
    }
}

fn emit(out: &mut String, event: &Value) {
    use std::fmt::Write;
    let _ = write!(
        out,
        "event: {}\ndata: {event}\n\n",
        event["type"].as_str().expect("event type")
    );
}

impl Reply {
    /// Encode one event from the same native turn as complete SSE records.
    ///
    /// # Errors
    /// Rejects additional events after completion.
    pub fn encode(&mut self, event: Event) -> Result<Vec<u8>, Error> {
        if self.usage.is_some() {
            return Err(Error::Response);
        }
        let mut out = String::new();
        let mut initial = self.message();
        let mut terminal = None;
        let mut block = match event {
            Event::Text(text) => json!({"type":"text","text":text}),
            Event::Done { block, usage } => {
                if !self.started {
                    initial["usage"] = usage.clone();
                }
                terminal = Some(usage);
                block.unwrap_or(Value::Null)
            }
        };
        let reason = terminal.as_ref().map(|_| self.finish(&mut block));
        let tool = block["type"] == "tool_use";
        if !self.started {
            emit(&mut out, &json!({"type":"message_start","message":initial}));
            let start = if tool {
                json!({"type":"tool_use","id":block["id"],"name":block["name"],"input":{}})
            } else {
                json!({"type":"text","text":""})
            };
            emit(
                &mut out,
                &json!({"type":"content_block_start","index":0,"content_block":start}),
            );
            self.started = true;
        }
        if !block.is_null() {
            let delta = if tool {
                json!({"type":"input_json_delta","partial_json":block["input"].to_string()})
            } else {
                json!({"type":"text_delta","text":block["text"]})
            };
            emit(
                &mut out,
                &json!({"type":"content_block_delta","index":0,"delta":delta}),
            );
        }
        if let Some(usage) = terminal {
            let mut counts = Usage::default();
            counts.observe(&usage);
            self.usage = Some(counts);
            emit(&mut out, &json!({"type":"content_block_stop","index":0}));
            emit(
                &mut out,
                &json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":null},"usage":usage}),
            );
            emit(&mut out, &json!({"type":"message_stop"}));
        }
        Ok(out.into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::Decoder;
    #[test]
    fn text_deltas_preserve_one_message_and_terminal_usage() {
        let mut reply = Reply::new("acme").unwrap();
        let mut decoder = Decoder::default();
        let mut result = String::new();
        for event in [
            Event::Text("one".into()),
            Event::Text("two".into()),
            Event::Done {
                block: None,
                usage: json!({"input_tokens":4,"output_tokens":2}),
            },
        ] {
            let bytes = reply.encode(event).unwrap();
            result.push_str(&String::from_utf8(decoder.feed(&bytes)).unwrap());
        }
        assert_eq!(result.matches("event: message_start").count(), 1);
        assert_eq!(result.matches("event: content_block_delta").count(), 2);
        assert!(result.find("one").unwrap() < result.find("two").unwrap());
        assert!(decoder.complete && !decoder.failed);
        assert_eq!(reply.usage(), Some(decoder.usage));
        assert_eq!(decoder.usage.output, Some(2));
    }

    #[test]
    fn tool_reply_has_an_independent_identity_and_one_terminal_event() {
        let mut reply = Reply::new("acme").unwrap();
        let done = || Event::Done {
            block: Some(json!({"type":"tool_use","name":"read","input":{"path":"file"}})),
            usage: json!({"input_tokens":3,"output_tokens":1}),
        };
        let result = reply.encode(done()).unwrap();
        let mut decoder = Decoder::default();
        let s = String::from_utf8(decoder.feed(&result)).unwrap();
        assert!(decoder.complete && !decoder.failed);
        assert!(s.contains("toolu_") && s.contains("input_json_delta"));
        assert_eq!(reply.usage(), Some(decoder.usage));
        assert_eq!(decoder.usage.input, Some(3));
        assert!(reply.encode(done()).is_err());
    }
}
