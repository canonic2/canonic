//! Formatting-preserving TOML tables and values.
use crate::{Error, Result};
use serde_json::Value;

pub(super) fn hook_groups(document: &toml_edit::DocumentMut, event: &str) -> Result<Vec<Value>> {
    let Some(item) = document.get("hooks").and_then(|hooks| hooks.get(event)) else {
        return Ok(Vec::new());
    };
    let Value::Array(groups) = toml_item(item, 0)? else {
        return Err(Error::invalid(format!("Hooks for {event} must be a list")));
    };
    Ok(groups)
}

pub(super) fn entry(
    document: &toml_edit::DocumentMut,
    key: &str,
    name: &str,
) -> Result<Option<Value>> {
    document
        .get(key)
        .and_then(|g| g.get(name))
        .map(|entry| {
            toml_object(
                entry
                    .as_table_like()
                    .ok_or_else(|| Error::invalid("MCP server must be a TOML table"))?,
                0,
            )
        })
        .transpose()
}

pub(super) fn edit(
    source: &str,
    document: &toml_edit::DocumentMut,
    key: &str,
    name: &str,
    desired: Option<&Value>,
) -> Result<(Option<Value>, String)> {
    use toml_edit::{Item, Table, value};
    let before = entry(document, key, name)?;
    if before.as_ref() == desired {
        return Ok((before, source.into()));
    }
    if document.get(key).is_some_and(|g| !g.is_table_like()) {
        return Err(Error::invalid("MCP collection must be a TOML table"));
    }
    let mut document = document.clone();
    if let Some(desired) = desired {
        if document.get(key).is_none() {
            document[key] = Item::Table(Table::new());
        }
        let mut table = Table::new();
        for (key, v) in desired
            .as_object()
            .ok_or_else(|| Error::invalid("Expected MCP object"))?
        {
            table[key] = match v {
                // Per-tool settings read best as one inline table per line.
                Value::Object(map) => {
                    let mut nested = Table::new();
                    for (key, v) in map {
                        nested[key] = value(toml_value(v)?);
                    }
                    Item::Table(nested)
                }
                v => value(toml_value(v)?),
            };
        }
        if let Some(inline) = document.get_mut(key).and_then(Item::as_inline_table_mut) {
            // An inline collection can only hold inline tables, at every depth.
            inline.insert(name, toml_value(desired)?);
        } else {
            document[key][name] = Item::Table(table);
        }
    } else if let Some(group) = document.get_mut(key).and_then(Item::as_table_like_mut) {
        group.remove(name);
    }
    Ok((before, document.to_string()))
}

/// Read an owned server table, including Codex's per-tool settings.
fn toml_object(table: &dyn toml_edit::TableLike, depth: usize) -> Result<Value> {
    if depth > 2 {
        return Err(Error::invalid(
            "Unsupported nested MCP settings; resolve the conflicting entry manually",
        ));
    }
    let mut map = serde_json::Map::new();
    for (key, item) in table.iter() {
        let converted = if let Some(nested) = item.as_table_like() {
            toml_object(nested, depth + 1)?
        } else if let Some(v) = item.as_value() {
            json_value(v, depth)?
        } else {
            return Err(Error::invalid(
                "Unsupported MCP settings; resolve the conflicting entry manually",
            ));
        };
        map.insert(key.into(), converted);
    }
    Ok(Value::Object(map))
}

fn json_value(v: &toml_edit::Value, depth: usize) -> Result<Value> {
    Ok(if let Some(text) = v.as_str() {
        Value::String(text.into())
    } else if let Some(boolean) = v.as_bool() {
        Value::Bool(boolean)
    } else if let Some(integer) = v.as_integer() {
        Value::from(integer)
    } else if let Some(array) = v.as_array() {
        Value::Array(
            array
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(|s| Value::String(s.into()))
                        .ok_or_else(|| Error::invalid("Unsupported MCP array value"))
                })
                .collect::<Result<_>>()?,
        )
    } else if let Some(inline) = v.as_inline_table() {
        toml_object(inline, depth + 1)?
    } else {
        return Err(Error::invalid(
            "Unsupported MCP settings; resolve the conflicting entry manually",
        ));
    })
}

/// A bounded TOML item as JSON, including arrays of tables, for reading hook
/// groups. Floats and datetimes are not part of the hook subset and refuse.
fn toml_item(item: &toml_edit::Item, depth: usize) -> Result<Value> {
    use toml_edit::Item;
    if depth > 4 {
        return Err(Error::invalid("Unsupported nested TOML hooks"));
    }
    let table = |table: &dyn toml_edit::TableLike| -> Result<Value> {
        table
            .iter()
            .map(|(key, item)| Ok((key.to_owned(), toml_item(item, depth + 1)?)))
            .collect::<Result<serde_json::Map<_, _>>>()
            .map(Value::Object)
    };
    match item {
        Item::None => Ok(Value::Null),
        Item::Table(t) => table(t),
        Item::ArrayOfTables(tables) => tables
            .iter()
            .map(|t| table(t))
            .collect::<Result<_>>()
            .map(Value::Array),
        Item::Value(v) => {
            if let Some(text) = v.as_str() {
                Ok(Value::String(text.into()))
            } else if let Some(boolean) = v.as_bool() {
                Ok(Value::Bool(boolean))
            } else if let Some(integer) = v.as_integer() {
                Ok(Value::from(integer))
            } else if let Some(array) = v.as_array() {
                array
                    .iter()
                    .map(|v| toml_item(&Item::Value(v.clone()), depth + 1))
                    .collect::<Result<_>>()
                    .map(Value::Array)
            } else if let Some(inline) = v.as_inline_table() {
                table(inline)
            } else {
                Err(Error::invalid("Unsupported TOML hook value"))
            }
        }
    }
}

fn toml_value(v: &Value) -> Result<toml_edit::Value> {
    Ok(match v {
        Value::String(s) => s.as_str().into(),
        Value::Bool(b) => (*b).into(),
        Value::Number(n) => n
            .as_i64()
            .ok_or_else(|| Error::invalid("Unsupported generated TOML number"))?
            .into(),
        Value::Array(values) => {
            let mut array = toml_edit::Array::new();
            for v in values {
                array.push(
                    v.as_str()
                        .ok_or_else(|| Error::invalid("Expected string argument"))?,
                );
            }
            array.into()
        }
        Value::Object(map) => {
            let mut table = toml_edit::InlineTable::new();
            for (key, v) in map {
                table.insert(key.as_str(), toml_value(v)?);
            }
            table.into()
        }
        Value::Null => return Err(Error::invalid("Unsupported generated TOML value")),
    })
}
