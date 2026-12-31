//! YAML entries use JSON-compatible values for publication.
use crate::{Error, Result};
use serde_json::Value;

pub(super) fn entry(root: &Value, key: &str, name: &str) -> Result<Option<Value>> {
    let object = root
        .as_object()
        .ok_or_else(|| Error::invalid("YAML configuration must be an object"))?;
    let Some(group) = object.get(key) else {
        return Ok(None);
    };
    Ok(group
        .as_object()
        .ok_or_else(|| Error::invalid("YAML extensions must be a mapping"))?
        .get(name)
        .cloned())
}

pub(super) fn edit(
    source: &str,
    root: &Value,
    key: &str,
    name: &str,
    desired: Option<&Value>,
) -> Result<(Option<Value>, String)> {
    // Validate and compare before cloning the whole document.
    let before = entry(root, key, name)?;
    if before.as_ref() == desired {
        return Ok((before, source.into()));
    }
    let mut root = root.clone();
    let group = root
        .as_object_mut()
        .and_then(|object| {
            object
                .entry(key)
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
        })
        .expect("entry validated the root and collection");
    if let Some(desired) = desired {
        group.insert(name.into(), desired.clone());
    } else {
        group.remove(name);
    }
    // JSON is a YAML subset. Preserve all unrelated values, without needing a
    // second YAML serializer; the review explicitly reports this normalization.
    Ok((
        before,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&root).expect("serializing a JSON value cannot fail")
        ),
    ))
}
