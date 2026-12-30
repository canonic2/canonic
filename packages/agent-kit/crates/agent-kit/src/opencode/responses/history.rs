use super::{Error, nonblank};
use serde_json::{Map, Value, json};

pub(super) struct History {
    pub(super) id: String,
    scope: String,
    settings: Map<String, Value>,
    items: Vec<Value>,
}

impl History {
    pub(super) fn new(scope: &str, request: &Value, input: &[Value]) -> Self {
        let mut settings = Map::new();
        if let Some(fields) = request.as_object() {
            for (key, value) in fields {
                match key.as_str() {
                    "type" | "input" | "previous_response_id" => continue,
                    "max_output_tokens" => settings.insert(key.clone(), Value::Bool(true)),
                    _ => settings.insert(key.clone(), value.clone()),
                };
            }
        }
        Self {
            id: String::new(),
            scope: scope.into(),
            settings,
            items: input.iter().cloned().map(normalize).collect(),
        }
    }

    pub(super) fn prefix(&self, next: &Self) -> Option<usize> {
        (self.scope == next.scope
            && self.settings == next.settings
            && self.items.len() < next.items.len()
            && next.items.starts_with(&self.items))
        .then_some(self.items.len())
    }

    pub(super) fn complete(
        mut self,
        id: &str,
        response: &Value,
        emitted: Vec<Value>,
    ) -> Result<Self, Error> {
        self.id = id.into();
        let output = match response.get("output") {
            Some(Value::Array(final_items)) if !final_items.is_empty() => {
                let mut by_id = std::collections::BTreeMap::new();
                for item in &emitted {
                    if item["type"] == "reasoning"
                        && let Some(key) = nonblank(&item["id"])
                    {
                        by_id.entry(key).or_insert(item);
                    }
                }
                final_items
                    .iter()
                    .map(|item| {
                        if item["type"] == "reasoning"
                            && let Some(original) =
                                nonblank(&item["id"]).and_then(|key| by_id.get(key))
                        {
                            return (**original).clone();
                        }
                        item.clone()
                    })
                    .collect()
            }
            None | Some(Value::Array(_)) => emitted,
            _ => return Err(Error::Event),
        };
        for item in output {
            if !item.is_object() {
                return Err(Error::Event);
            }
            self.items.push(normalize(item));
        }
        Ok(self)
    }
}

// Compare replayed content independently of response-only IDs, annotations
// and token scores. Preserve unknown parts and all user input verbatim.
fn normalize(mut value: Value) -> Value {
    let Some(fields) = value.as_object_mut() else {
        return value;
    };
    let keys: &[&str] = match fields.get("type").and_then(Value::as_str) {
        Some("message") if fields.get("role").and_then(Value::as_str) == Some("assistant") => {
            if let Some(parts) = fields.get_mut("content").and_then(Value::as_array_mut) {
                for part in parts {
                    if part["type"] == "output_text"
                        && let Some(text) = part.as_object_mut()
                    {
                        text.retain(|key, _| matches!(key.as_str(), "type" | "text"));
                    }
                }
            }
            &["role", "content", "phase"]
        }
        Some("function_call") => {
            if let Some(args) = fields.get_mut("arguments") {
                if let Some(decoded) = args
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                {
                    *args = json!(["decoded", decoded]);
                } else {
                    *args = json!(["raw", args]);
                }
            }
            &["call_id", "name", "arguments"]
        }
        Some("custom_tool_call") => &["call_id", "name", "input"],
        Some("reasoning") => &["summary", "encrypted_content"],
        _ => return value,
    };
    fields.retain(|key, _| key == "type" || keys.contains(&key.as_str()));
    value
}
