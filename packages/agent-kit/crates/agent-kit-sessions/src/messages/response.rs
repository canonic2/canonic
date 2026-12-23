//! Bounded Messages response decoding. Rebuild SSE records to discard fields
//! such as id, retry, comments and diagnostics. Unknown event types fail closed.
use super::Usage;
use serde_json::Value;

const MAX_EVENT: usize = 1024 * 1024;
pub const MAX_BODY: usize = 16 * 1024 * 1024;
pub const SAFE_ERROR: &[u8] = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"Upstream stream failed\"}}\n\n";

fn retain(value: &mut Value, fields: &[&str]) -> Option<()> {
    value
        .as_object_mut()?
        .retain(|name, _| fields.contains(&name.as_str()));
    Some(())
}

// Provider diagnostics and session/account metadata are not model output.
// Preserve the Messages envelope and explicit content only.
fn counts(value: &mut Value) -> Option<()> {
    retain(
        value,
        &[
            "input_tokens",
            "output_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ],
    )?;
    value
        .as_object_mut()?
        .retain(|_, count| count.is_u64() || count.is_null());
    Some(())
}

fn message(value: &mut Value) -> Option<()> {
    retain(
        value,
        &[
            "type",
            "id",
            "role",
            "content",
            "model",
            "stop_reason",
            "stop_sequence",
            "usage",
        ],
    )?;
    if let Some(usage) = value.get_mut("usage") {
        counts(usage)?;
    }
    Some(())
}

fn envelope(value: &mut Value, kind: &str) -> Option<()> {
    let fields: &[&str] = match kind {
        "message_start" => &["type", "message"],
        "message_delta" => &["type", "delta", "usage"],
        "content_block_start" => &["type", "index", "content_block"],
        "content_block_delta" => &["type", "index", "delta"],
        "content_block_stop" => &["type", "index"],
        _ => &["type"],
    };
    retain(value, fields)?;
    if kind == "message_start" {
        message(value.get_mut("message")?)?;
    }
    if kind == "message_delta" {
        if let Some(usage) = value.get_mut("usage") {
            counts(usage)?;
        }
        if let Some(delta) = value.get_mut("delta") {
            retain(delta, &["stop_reason", "stop_sequence"])?;
        }
    }
    Some(())
}

#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
    bytes: usize,
    started: bool,
    pub complete: bool,
    pub failed: bool,
    pub usage: Usage,
}

impl Decoder {
    /// Decode a bounded JSON message, retaining only the public envelope.
    pub fn json(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        if bytes.len() > MAX_BODY {
            return None;
        }
        let mut value: Value = serde_json::from_slice(bytes).ok()?;
        if value["type"] != "message" || value.get("error").is_some() {
            return None;
        }
        self.usage.observe(&value["usage"]);
        message(&mut value)?;
        self.complete = true;
        serde_json::to_vec(&value).ok()
    }

    /// Return complete records only. Partial UTF-8 and CRLF may span frames.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut output = Vec::new();
        self.bytes = self.bytes.saturating_add(bytes.len());
        for line in bytes.split_inclusive(|b| *b == b'\n') {
            if self.complete || self.failed {
                break;
            }
            if self.bytes > MAX_BODY || self.pending.len() + line.len() > MAX_EVENT {
                self.failed = true;
                output.extend(SAFE_ERROR);
                break;
            }
            self.pending.extend(line);
            if self.pending.ends_with(b"\n\n") || self.pending.ends_with(b"\n\r\n") {
                if self.event(&mut output).is_none() {
                    self.failed = true;
                    output.extend(SAFE_ERROR);
                }
                self.pending.clear();
            }
        }
        output
    }

    fn event(&mut self, out: &mut Vec<u8>) -> Option<()> {
        let text = std::str::from_utf8(&self.pending).ok()?;
        let mut event = None;
        let mut data = String::new();
        for line in text.lines() {
            if let Some(name) = line.strip_prefix("event:") {
                if event.replace(name.trim()).is_some() {
                    return None;
                }
            } else if let Some(part) = line.strip_prefix("data:") {
                data.push_str(part);
                data.push('\n');
            }
        }
        if data.is_empty() && event.is_none() {
            return Some(());
        }
        let mut value: Value = serde_json::from_str(&data).ok()?;
        let kind = value["type"].as_str()?.to_owned();
        if event.is_some_and(|s| s != kind) || value.get("error").is_some() {
            return None;
        }
        match kind.as_str() {
            "ping" => (),
            "message_start" if !self.started => {
                self.started = true;
                self.usage.observe(&value["message"]["usage"]);
            }
            "message_delta" if self.started => self.usage.observe(&value["usage"]),
            "content_block_start" | "content_block_delta" | "content_block_stop"
                if self.started => {}
            "message_stop" if self.started => self.complete = true,
            _ => return None,
        }
        envelope(&mut value, &kind)?;
        out.extend_from_slice(b"event: ");
        out.extend_from_slice(kind.as_bytes());
        out.extend_from_slice(b"\ndata: ");
        serde_json::to_writer(&mut *out, &value).ok()?;
        out.extend_from_slice(b"\n\n");
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cumulative_counts_and_split_records() {
        let events = concat!(
            "event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":9,\"output_tokens\":1,\"cache_read_input_tokens\":7}}}\r\n\r\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"é\"}}\n\n",
            "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4}}\n\n",
            "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":5}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        for chunk in [1, 2, 7, events.len()] {
            let mut decoder = Decoder::default();
            let result: Vec<u8> = events
                .as_bytes()
                .chunks(chunk)
                .flat_map(|part| decoder.feed(part))
                .collect();
            assert!(decoder.complete && !decoder.failed);
            assert_eq!(
                decoder.usage,
                Usage {
                    input: Some(9),
                    output: Some(5),
                    cache_read: Some(7),
                    cache_write: None
                }
            );
            assert!(String::from_utf8(result).expect("text").contains('é'));
        }
    }

    #[test]
    fn fail_closed_on_bad_or_oversize_events() {
        for bytes in [
            &b"event: error\ndata: {\"type\":\"error\",\"message\":\"private\"}\n\n"[..],
            b"event: error\ndata: {\"type\":\"ping\"}\n\n",
            b"data: invalid\n\n",
            b"data: {\"type\":\"unrecognized\"}\n\n",
            b"data: {\"type\":\"message_stop\"}\n\n",
            &vec![b'x'; MAX_EVENT + 1],
        ] {
            let mut decoder = Decoder::default();
            assert_eq!(decoder.feed(bytes), SAFE_ERROR);
            assert!(decoder.failed && !decoder.complete);
            assert_eq!(decoder.feed(b"data: private\n\n"), Vec::<u8>::new());
        }
    }

    #[test]
    fn json_usage_and_embedded_error() {
        let mut decoder = Decoder::default();
        assert!(
            decoder
                .json(br#"{"type":"error","error":"private"}"#)
                .is_none()
        );
        assert!(decoder.json(br#"{"type":"message","usage":{"input_tokens":9,"output_tokens":3,"cache_creation_input_tokens":5}}"#).is_some());
        assert_eq!(
            decoder.usage,
            Usage {
                input: Some(9),
                output: Some(3),
                cache_write: Some(5),
                cache_read: None
            }
        );
    }
    #[test]
    fn provider_session_metadata_is_not_part_of_client_envelopes() {
        let body=br#"{"type":"message","session_id":"PRIVATE_SESSION","metadata":{"account":"PRIVATE_ACCOUNT"},"diagnostics":"PRIVATE_DIAGNOSTIC","content":[{"type":"text","text":"CHOSEN_PROVIDER_REPLY"}],"usage":{"input_tokens":9,"session_id":"PRIVATE_USAGE"}}"#;
        let result = Decoder::default().json(body).expect("message");
        let text = String::from_utf8(result).expect("text");
        assert!(!text.contains("PRIVATE_"));
        assert!(text.contains("CHOSEN_PROVIDER_REPLY"));
        let mut decoder = Decoder::default();
        let result=decoder.feed(b"data: {\"type\":\"message_start\",\"session_id\":\"PRIVATE_ROOT\",\"message\":{\"metadata\":{\"account\":\"PRIVATE_ACCOUNT\"},\"usage\":{\"input_tokens\":1,\"session_id\":\"PRIVATE_USAGE\"}}}\n\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"session_id\":\"PRIVATE_DELTA\"},\"usage\":{\"output_tokens\":1}}\n\ndata: {\"type\":\"message_stop\",\"session_id\":\"PRIVATE_END\"}\n\n");
        assert!(decoder.complete && !decoder.failed);
        assert!(
            !String::from_utf8(result)
                .expect("text")
                .contains("PRIVATE_")
        );
    }
}
