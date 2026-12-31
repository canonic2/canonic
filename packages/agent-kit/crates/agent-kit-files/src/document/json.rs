//! JSON and JSONC parsing, validation and byte-preserving edits.
use crate::{Error, Result};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeSet, ops::Range};

/// Parse one strict JSON object, rejecting comments, trailing commas, and duplicate keys.
///
/// # Errors
/// Rejects invalid JSON or a non-object root.
pub fn parse_json_object(source: &str) -> Result<Value> {
    parse_json_value(source, true)
}

/// Parse one JSON object, or JSONC when `strict` is false, rejecting
/// duplicate keys.
///
/// # Errors
/// Rejects input outside the selected JSON dialect.
pub fn parse_json_value(source: &str, strict: bool) -> Result<Value> {
    parse(source, strict).map(|root| root.to_value())
}

pub(super) struct Node {
    value: Value,
    range: Range<usize>,
    members: Vec<Member>,
    elements: Vec<Node>,
    depth: usize,
}

impl Node {
    fn to_value(&self) -> Value {
        match &self.value {
            Value::Object(_) => self
                .members
                .iter()
                .map(|m| (m.key.clone(), m.node.to_value()))
                .collect::<serde_json::Map<_, _>>()
                .into(),
            Value::Array(_) => Value::Array(self.elements.iter().map(Self::to_value).collect()),
            value => value.clone(),
        }
    }
}
struct Member {
    key: String,
    start: usize,
    node: Node,
    comma: Option<usize>,
}
pub(super) fn parse(source: &str, strict: bool) -> Result<Node> {
    let mut parser = Parser {
        source,
        position: 0,
        strict,
    };
    let root = parser.node(0)?;
    parser.skip()?;
    if parser.position != source.len() || !root.value.is_object() {
        return Err(Error::invalid("Host configuration must be one JSON object"));
    }
    Ok(root)
}

struct Parser<'a> {
    source: &'a str,
    position: usize,
    strict: bool,
}
impl Parser<'_> {
    fn byte(&self) -> Option<u8> {
        self.source.as_bytes().get(self.position).copied()
    }
    fn skip(&mut self) -> Result<()> {
        loop {
            while self.byte().is_some_and(|b| b.is_ascii_whitespace()) {
                if self.strict && !self.byte().is_some_and(|b| b" \t\r\n".contains(&b)) {
                    return Err(Error::invalid("Invalid JSON whitespace"));
                }
                self.position += 1;
            }
            if self.source[self.position..].starts_with("//") {
                if self.strict {
                    return Err(Error::invalid("Comments require JSONC"));
                }
                while self.byte().is_some_and(|b| b != b'\n') {
                    self.position += 1;
                }
            } else if self.source[self.position..].starts_with("/*") {
                if self.strict {
                    return Err(Error::invalid("Comments require JSONC"));
                }
                let end = self.source[self.position + 2..]
                    .find("*/")
                    .ok_or_else(|| Error::invalid("Unclosed JSON comment"))?;
                self.position += end + 4;
            } else {
                return Ok(());
            }
        }
    }
    fn string(&mut self) -> Result<String> {
        let start = self.position;
        self.position += 1;
        while let Some(byte) = self.byte() {
            self.position += 1;
            if byte == b'\\' {
                if self.byte().is_none() {
                    break;
                }
                self.position += 1;
            } else if byte == b'"' {
                return serde_json::from_str(&self.source[start..self.position])
                    .map_err(|_| Error::invalid("Invalid JSON string"));
            }
        }
        Err(Error::invalid("Unclosed JSON string"))
    }
    fn node(&mut self, depth: usize) -> Result<Node> {
        if depth > 128 {
            return Err(Error::invalid("JSON nesting limit exceeded"));
        }
        self.skip()?;
        let start = self.position;
        let mut members = Vec::new();
        let mut elements = Vec::new();
        let value = match self.byte() {
            Some(b'{') => {
                self.position += 1;
                self.skip()?;
                let mut keys = BTreeSet::new();
                while self.byte() != Some(b'}') {
                    if self.byte() != Some(b'"') {
                        return Err(Error::invalid("Expected JSON object key"));
                    }
                    let member_start = self.position;
                    let key = self.string()?;
                    self.skip()?;
                    if self.byte() != Some(b':') {
                        return Err(Error::invalid("Expected JSON colon"));
                    }
                    self.position += 1;
                    let node = self.node(depth + 1)?;
                    if !keys.insert(key.clone()) {
                        return Err(Error::invalid("Duplicate JSON key"));
                    }
                    self.skip()?;
                    let comma = if self.byte() == Some(b',') {
                        let index = self.position;
                        self.position += 1;
                        self.skip()?;
                        if self.strict && self.byte() == Some(b'}') {
                            return Err(Error::invalid("Trailing commas require JSONC"));
                        }
                        Some(index)
                    } else {
                        None
                    };
                    members.push(Member {
                        key,
                        start: member_start,
                        node,
                        comma,
                    });
                    if comma.is_none() && self.byte() != Some(b'}') {
                        return Err(Error::invalid("Expected JSON comma"));
                    }
                }
                self.position += 1;
                Value::Object(serde_json::Map::new())
            }
            Some(b'[') => {
                self.position += 1;
                self.skip()?;
                while self.byte() != Some(b']') {
                    elements.push(self.node(depth + 1)?);
                    self.skip()?;
                    if self.byte() == Some(b',') {
                        self.position += 1;
                        self.skip()?;
                        if self.strict && self.byte() == Some(b']') {
                            return Err(Error::invalid("Trailing commas require JSONC"));
                        }
                    } else if self.byte() != Some(b']') {
                        return Err(Error::invalid("Expected JSON array comma"));
                    }
                }
                self.position += 1;
                Value::Array(Vec::new())
            }
            Some(b'"') => Value::String(self.string()?),
            Some(_) => {
                while self
                    .byte()
                    .is_some_and(|b| !b.is_ascii_whitespace() && !b",}]/".contains(&b))
                {
                    self.position += 1;
                }
                serde_json::from_str(&self.source[start..self.position])
                    .map_err(|_| Error::invalid("Invalid JSON value"))?
            }
            None => return Err(Error::invalid("Incomplete JSON document")),
        };
        Ok(Node {
            value,
            range: start..self.position,
            members,
            elements,
            depth,
        })
    }
}

pub(super) fn entry(root: &Node, key: &str, name: &str) -> Result<Option<Value>> {
    Ok(group_at(root, &[key])?
        .ok()
        .and_then(|group| group.members.iter().find(|m| m.key == name))
        .map(|entry| entry.node.to_value()))
}

pub(super) fn hook_groups(root: &Node, event: &str) -> Result<Vec<Value>> {
    let list_error = || Error::invalid(format!("Hooks for {event} must be a list"));
    let Some(hooks) = root.members.iter().find(|m| m.key == "hooks") else {
        return Ok(Vec::new());
    };
    if !hooks.node.value.is_object() {
        return Err(Error::invalid("Hooks must be an object of event lists"));
    }
    match hooks.node.members.iter().find(|m| m.key == event) {
        Some(list) if list.node.value.is_array() => {
            Ok(list.node.elements.iter().map(Node::to_value).collect())
        }
        Some(_) => Err(list_error()),
        None => Ok(Vec::new()),
    }
}

pub(super) fn permission_rules(root: &Node, decision: &str) -> Result<Vec<String>> {
    let permissions = root.members.iter().find(|m| m.key == "permissions");
    let list = permissions.and_then(|p| p.node.members.iter().find(|m| m.key == decision));
    if permissions.is_some_and(|p| !p.node.value.is_object()) {
        return Err(Error::invalid("Permissions must be an object"));
    }
    match list {
        Some(list) => serde_json::from_value(list.node.to_value())
            .map_err(|_| Error::invalid("Permission rules must be a list of strings")),
        None => Ok(Vec::new()),
    }
}

struct JsonWrite<'a> {
    object: &'a Node,
    key: &'a str,
    value: Value,
}

impl<'a> JsonWrite<'a> {
    fn field(root: &'a Node, parent: &'a str, key: &'a str, value: Value) -> Result<Self> {
        Ok(match group_at(root, &[parent])? {
            Ok(object) => Self { object, key, value },
            Err(_) => Self {
                object: root,
                key: parent,
                value: serde_json::json!({key: value}),
            },
        })
    }
}

type TextEdit = (Range<usize>, String);

pub(super) fn edit_settings(
    source: &str,
    root: &Node,
    rules: Option<(&str, &[String])>,
    hooks: Option<(&str, &[Value])>,
) -> Result<String> {
    let mut writes = Vec::new();
    if let Some((decision, rules)) = rules {
        writes.push(JsonWrite::field(
            root,
            "permissions",
            decision,
            serde_json::json!(rules),
        )?);
    }
    if let Some((event, groups)) = hooks {
        writes.push(JsonWrite::field(
            root,
            "hooks",
            event,
            serde_json::json!(groups),
        )?);
    }
    let mut edits = Vec::new();
    if let [first, second] = writes.as_slice()
        && std::ptr::eq(first.object, second.object)
    {
        // Both parents are absent. Append them together at the root.
        append_members(
            source,
            first.object,
            &[(first.key, &first.value), (second.key, &second.value)],
            &mut edits,
        )?;
    } else {
        for write in writes {
            if let Some(entry) = write
                .object
                .members
                .iter()
                .find(|member| member.key == write.key)
            {
                edits.push((
                    entry.node.range.clone(),
                    serde_json::to_string_pretty(&write.value)
                        .expect("serializing a JSON value cannot fail"),
                ));
            } else {
                append_members(
                    source,
                    write.object,
                    &[(write.key, &write.value)],
                    &mut edits,
                )?;
            }
        }
    }
    Ok(apply_text_edits(source, edits))
}

fn apply_text_edits(source: &str, mut edits: Vec<TextEdit>) -> String {
    // Preserve the comma before a member inserted at the same byte.
    edits.sort_by_key(|(range, _)| range.start);
    let capacity = edits.iter().fold(source.len(), |len, (range, text)| {
        len - range.len() + text.len()
    });
    let mut result = String::with_capacity(capacity);
    let mut cursor = 0;
    for (range, text) in edits {
        result.push_str(&source[cursor..range.start]);
        result.push_str(&text);
        cursor = range.end;
    }
    result.push_str(&source[cursor..]);
    result
}

fn insert(source: &str, object: &Node, name: &str, value: &Value) -> Result<String> {
    let mut edits = Vec::new();
    append_members(source, object, &[(name, value)], &mut edits)?;
    Ok(apply_text_edits(source, edits))
}

fn append_members(
    source: &str,
    object: &Node,
    members: &[(&str, &Value)],
    edits: &mut Vec<TextEdit>,
) -> Result<()> {
    if !object.value.is_object() {
        return Err(Error::invalid("MCP server collection must be an object"));
    }
    let unit = source
        .lines()
        .filter_map(|line| {
            let indent = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
            (!indent.is_empty() && line.trim_start().starts_with('"')).then_some(indent)
        })
        .min_by_key(|indent| indent.len())
        .unwrap_or("  ");
    let parent_indent = unit.repeat(object.depth);
    let child_indent = object
        .members
        .iter()
        .find_map(|member| {
            let line = source[..member.start].rsplit('\n').next()?;
            (line.chars().all(|c| c == ' ' || c == '\t') && !line.is_empty()).then_some(line)
        })
        .map_or_else(|| format!("{parent_indent}{unit}"), str::to_owned);
    let closing = object.range.end - 1;
    let line_start = source[..closing].rfind('\n').map_or(0, |index| index + 1);
    let own_line = source[line_start..closing]
        .chars()
        .all(|c| c == ' ' || c == '\t');
    let position = if own_line { line_start } else { closing };
    let prefix = if position > 0 && source.as_bytes()[position - 1] == b'\n' {
        ""
    } else {
        "\n"
    };
    let suffix = if own_line { "" } else { &parent_indent };
    let mut new = prefix.to_owned();
    for (index, (name, value)) in members.iter().enumerate() {
        if index > 0 {
            new.push_str(",\n");
        }
        let mut bytes = Vec::new();
        let mut serializer = serde_json::Serializer::with_formatter(
            &mut bytes,
            serde_json::ser::PrettyFormatter::with_indent(unit.as_bytes()),
        );
        value
            .serialize(&mut serializer)
            .map_err(|e| Error::invalid(e.to_string()))?;
        let encoded = String::from_utf8(bytes).map_err(|e| Error::invalid(e.to_string()))?;
        let encoded = encoded.replace('\n', &format!("\n{child_indent}"));
        new.push_str(&child_indent);
        new.push_str(&serde_json::to_string(name).expect("serializing a string cannot fail"));
        new.push_str(": ");
        new.push_str(&encoded);
    }
    new.push('\n');
    new.push_str(suffix);
    if let Some(last) = object.members.last()
        && last.comma.is_none()
    {
        let end = last.node.range.end;
        edits.push((end..end, ",".into()));
    }
    edits.push((position..position, new));
    Ok(())
}

/// Add or remove `item` in the top-level string list `key` of a JSON object.
/// Returns whether the item was present and the edited document.
///
/// # Errors
/// Returns an error for malformed or ambiguous JSON, a non-object root, or a
/// selected member that is not a list of strings.
pub fn list_item(source: &str, key: &str, item: &str, present: bool) -> Result<(bool, String)> {
    let root = parse(source, true)?;
    let member = root.members.iter().find(|m| m.key == key);
    let current: Vec<String> = match member {
        Some(member) => serde_json::from_value(member.node.to_value())
            .map_err(|_| Error::invalid(format!("{key} must be a list of strings")))?,
        None => Vec::new(),
    };
    let was = current.iter().any(|value| value == item);
    if was == present {
        return Ok((was, source.into()));
    }
    let mut after: Vec<String> = current
        .iter()
        .filter(|value| *value != item)
        .cloned()
        .collect();
    if present {
        after.push(item.to_owned());
    }
    let list = serde_json::json!(after);
    let (_, edited) = edit(source, &root, &[], key, Some(&list))?;
    Ok((was, edited))
}

pub(super) fn edit(
    source: &str,
    root: &Node,
    path: &[&str],
    name: &str,
    desired: Option<&Value>,
) -> Result<(Option<Value>, String)> {
    let group = match group_at(root, path)? {
        Ok(group) => group,
        Err((depth, parent)) => {
            // Create the missing levels around the new entry.
            let Some(value) = desired else {
                return Ok((None, source.into()));
            };
            let nested = path[depth + 1..].iter().rev().fold(
                serde_json::json!({name: value}),
                |inner, key| serde_json::json!({*key: inner}),
            );
            return Ok((None, insert(source, parent, path[depth], &nested)?));
        }
    };
    let Some((index, entry)) = group
        .members
        .iter()
        .enumerate()
        .find(|(_, m)| m.key == name)
    else {
        return Ok((
            None,
            match desired {
                Some(value) => insert(source, group, name, value)?,
                None => source.into(),
            },
        ));
    };
    let before = entry.node.to_value();
    if desired == Some(&before) {
        return Ok((Some(before), source.into()));
    }
    let mut result = source.to_string();
    if let Some(value) = desired {
        result.replace_range(
            entry.node.range.clone(),
            &serde_json::to_string_pretty(value).expect("serializing a JSON value cannot fail"),
        );
    } else {
        if let Some(comma) = entry.comma {
            result.remove(comma);
        }
        result.replace_range(entry.start..entry.node.range.end, "");
        if entry.comma.is_none()
            && index > 0
            && let Some(comma) = group.members[index - 1].comma
        {
            result.remove(comma);
        }
    }
    Ok((Some(before), result))
}

/// The object at `path`, or the depth and parent object of its first missing level.
fn group_at<'a>(
    root: &'a Node,
    path: &[&str],
) -> Result<std::result::Result<&'a Node, (usize, &'a Node)>> {
    let mut group = root;
    for (depth, key) in path.iter().enumerate() {
        let Some(member) = group.members.iter().find(|m| m.key == *key) else {
            return Ok(Err((depth, group)));
        };
        if !member.node.value.is_object() {
            return Err(Error::invalid("MCP server collection must be an object"));
        }
        group = &member.node;
    }
    Ok(Ok(group))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Format,
        document::{Parsed, Prepared},
    };

    #[test]
    fn prepared_json_retains_each_payload_once_and_preserves_nested_arrays() {
        fn payload_bytes(node: &Node) -> usize {
            fn value_bytes(value: &Value) -> usize {
                match value {
                    Value::String(text) => text.len(),
                    Value::Object(map) => map.values().map(value_bytes).sum(),
                    Value::Array(values) => values.iter().map(value_bytes).sum(),
                    _ => 0,
                }
            }
            value_bytes(&node.value)
                + node
                    .members
                    .iter()
                    .map(|m| payload_bytes(&m.node))
                    .sum::<usize>()
                + node.elements.iter().map(payload_bytes).sum::<usize>()
        }
        for depth in [1, 32] {
            let payload = "x".repeat(256 * 1024);
            let mut history = serde_json::json!([{"payload": payload}]);
            for _ in 0..depth {
                history = serde_json::json!({"nested": history});
            }
            let value = serde_json::json!({"history": history, "mcpServers": {"acme": {"args": ["serve", "with space"]}}});
            let prepared = Prepared::parse(value.to_string(), Format::Json).unwrap();
            let Parsed::Json(root) = &prepared.parsed else {
                panic!("JSON tree expected");
            };
            assert_eq!(
                payload_bytes(root),
                256 * 1024 + "serve".len() + "with space".len()
            );
            assert_eq!(root.to_value(), value);
            let (previous, edited) = prepared
                .edit(
                    "mcpServers",
                    "acme",
                    Some(&serde_json::json!({"command":"acme"})),
                )
                .unwrap();
            assert_eq!(previous, Some(value["mcpServers"]["acme"].clone()));
            let edited: Value = serde_json::from_str(&edited).unwrap();
            assert_eq!(edited["history"], value["history"]);
        }
    }
}
