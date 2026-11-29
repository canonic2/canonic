//! Text for configuration reviews and results. Render every reviewed field;
//! privacy projection belongs to the producer, before either text or JSON.

use serde_json::Value;
use std::fmt::Write;

pub(crate) fn render(value: &Value) -> String {
    let mut out = String::new();
    fields(&mut out, value, 0);
    out.trim_end().to_owned()
}

fn fields(out: &mut String, value: &Value, indent: usize) {
    let pad = " ".repeat(indent);
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                if value.is_object() || value.is_array() {
                    let _ = writeln!(out, "{pad}{name}:");
                    fields_value(out, value, indent + 2);
                } else {
                    let _ = writeln!(out, "{pad}{name}: {}", scalar(value));
                }
            }
        }
        _ => fields_value(out, value, indent),
    }
}

fn fields_value(out: &mut String, value: &Value, indent: usize) {
    let pad = " ".repeat(indent);
    match value {
        Value::Array(items) if !items.is_empty() => {
            for item in items {
                if item.is_object() || item.is_array() {
                    let _ = writeln!(out, "{pad}-");
                    fields(out, item, indent + 2);
                } else {
                    let _ = writeln!(out, "{pad}- {}", scalar(item));
                }
            }
        }
        Value::Array(_) => {
            let _ = writeln!(out, "{pad}none");
        }
        Value::Object(items) if items.is_empty() => {
            let _ = writeln!(out, "{pad}none");
        }
        Value::Object(_) => fields(out, value, indent),
        _ => {
            let _ = writeln!(out, "{pad}{}", scalar(value));
        }
    }
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text
            .chars()
            .flat_map(|c| {
                if c.is_control() {
                    c.escape_default().collect::<Vec<_>>()
                } else {
                    vec![c]
                }
            })
            .collect(),
        Value::Null => "none".into(),
        _ => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_reviews_keep_actions_destinations_and_launch_arguments() {
        let review = json!({"applied":false,"entries":[{
            "action":"add","destination":".mcp.json","alias":"acme",
            "entry":{"command":"acme","args":["serve","--stdio"],"env":{"ACME_MODE":"shared"}}
        }],"notes":["Reload the agent"],"local_layer":"absent"});
        let text = render(&review);
        for expected in [
            "action: add",
            "destination: .mcp.json",
            "alias: acme",
            "command: acme",
            "- --stdio",
            "Reload the agent",
            "local_layer: absent",
            "ACME_MODE: shared",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(serde_json::from_str::<Value>(&text).is_err());
        assert_eq!(scalar(&json!("acme\u{1b}[31m\n")), "acme\\u{1b}[31m\\n");
    }
}
