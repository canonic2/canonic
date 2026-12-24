//! Decode bounded native result envelopes for display. Never infer tool
//! authorization or the identity of a provider from a presentation label.
use super::{MESSAGE, MESSAGE_LIMIT};
use serde_json::Value;

fn recognized(name: &str) -> bool {
    if name == "execute" {
        return true;
    }
    let name = name.trim();
    let name = name
        .rsplit_once(char::is_whitespace)
        .filter(|(_, s)| s.eq_ignore_ascii_case("complete") || s.eq_ignore_ascii_case("completed"))
        .map_or(name, |(base, _)| base.trim_end());
    if name == MESSAGE {
        return true;
    }
    let Some(prefix) = name.strip_suffix(MESSAGE) else {
        return false;
    };
    let prefix = prefix.to_ascii_lowercase();
    let aliases = [
        "t3-code",
        "t3_code",
        "t3code",
        "t3-code-direct",
        "t3_code_direct",
    ];
    if let Some(server) = prefix.strip_prefix("mcp__") {
        return server
            .strip_suffix("__")
            .is_some_and(|s| aliases.contains(&s));
    }
    if let Some(server) = prefix.strip_suffix(['.', ':', '/'])
        && aliases.contains(&server)
    {
        return true;
    }
    if let Some(server) = prefix.trim_end().strip_suffix('·') {
        return aliases.contains(&server.trim_end());
    }
    if prefix.starts_with("t3-code-") && prefix.ends_with('_') {
        return true;
    }
    let prefix = ["mcp--", "mcp-", "mcp_"]
        .iter()
        .find_map(|s| prefix.strip_prefix(*s))
        .unwrap_or(&prefix);
    let Some(server) = prefix
        .strip_suffix("__")
        .or_else(|| prefix.strip_suffix(['-', '_', '.', ':', '/', ' ']))
    else {
        return false;
    };
    matches!(server, "t3-code" | "t3_code" | "t3code" | "t3 code")
}

struct Reader {
    bytes: usize,
    nodes: usize,
    // The first data object wins. Later blocks can still report failure.
    found: bool,
    data: Option<String>,
}

impl Reader {
    fn visit(&mut self, value: &Value, depth: u8) -> Option<()> {
        if depth > 4 {
            return None;
        }
        self.nodes = self.nodes.checked_sub(1)?;
        match value {
            Value::String(raw) => self.decode(raw, depth),
            Value::Array(blocks) => {
                if blocks.len() > 32 {
                    return None;
                }
                for block in blocks {
                    let text = &block["text"];
                    self.visit(text.get("text").unwrap_or(text), depth + 1)?;
                }
                Some(())
            }
            Value::Object(_) => {
                if value["isError"] == true
                    || value["is_error"] == true
                    || value["_tag"] == "OrchestratorMcpFailure"
                    || !value["error"].is_null()
                {
                    return None;
                }
                for key in ["structuredContent", "content"] {
                    if !value[key].is_null() {
                        return self.visit(&value[key], depth + 1);
                    }
                }
                if let Some((_, result)) = value["output"]
                    .as_str()
                    .and_then(|s| s.split_once("\nCommand output:\n"))
                {
                    return self.decode(result, depth + 1);
                }
                if !self.found {
                    self.found = true;
                    self.data = value["sentMessage"]
                        .as_str()
                        .filter(|s| {
                            !s.trim().is_empty() && s.encode_utf16().count() <= MESSAGE_LIMIT
                        })
                        .map(str::to_owned);
                }
                Some(())
            }
            _ => Some(()),
        }
    }

    fn decode(&mut self, raw: &str, depth: u8) -> Option<()> {
        self.bytes = self.bytes.checked_sub(raw.len())?;
        if raw.trim_start().starts_with(['{', '[', '"'])
            && let Ok(value) = serde_json::from_str(raw)
        {
            self.visit(&value, depth + 1)?;
        }
        Some(())
    }
}

pub(super) fn message(name: &str, value: &Value) -> Option<String> {
    if !recognized(name) {
        return None;
    }
    let mut reader = Reader {
        bytes: 16_384,
        nodes: 128,
        found: false,
        data: None,
    };
    reader.visit(value, 0)?;
    reader.data
}
