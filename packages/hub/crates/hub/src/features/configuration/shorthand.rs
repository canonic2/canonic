//! Normalize project configuration shorthand before typed validation.

use super::{Error, clear_provenance, pointer, source_of};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn process_kind(service: &Map<String, Value>) -> Option<&'static str> {
    (service.contains_key("command") && !service.contains_key("files")).then_some("process")
}

pub(super) fn normalize(
    document: &mut Value,
    provenance: &mut BTreeMap<String, String>,
) -> Result<(), Error> {
    let commands: BTreeSet<_> = document["commands"]
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
        .cloned()
        .collect();
    for section in ["services", "commands"] {
        for (name, value) in document
            .get_mut(section)
            .and_then(Value::as_object_mut)
            .into_iter()
            .flatten()
        {
            let Some(value) = value.as_object_mut() else {
                continue;
            };
            if section == "services" {
                service(value);
            }
            let Some(list) = value.get("depends_on").and_then(Value::as_array) else {
                continue;
            };
            let field = format!("/{section}/{}/depends_on", pointer(name));
            let file = source_of(provenance, &field).to_owned();
            let mut edges = Map::new();
            for (index, dependency) in list.iter().enumerate() {
                let path = format!("{field}/{index}");
                let target = dependency.as_str().ok_or_else(|| {
                    Error::new(
                        source_of(provenance, &path),
                        &path,
                        "expected a target name",
                    )
                })?;
                let condition = if commands.contains(target) {
                    "completed"
                } else {
                    "ready"
                };
                if edges.insert(target.to_owned(), json!(condition)).is_some() {
                    return Err(Error::new(&file, &path, "duplicate dependency"));
                }
            }
            clear_provenance(provenance, &field);
            let edges = Value::Object(edges);
            super::provenance_of(&edges, &field, &file, provenance);
            value.insert("depends_on".into(), edges);
        }
    }
    Ok(())
}

fn service(value: &mut Map<String, Value>) {
    if !value.contains_key("kind")
        && let Some(kind) = process_kind(value)
    {
        value.insert("kind".into(), json!(kind));
    }
    if let Some(ready) = value.get("ready") {
        if ready == false {
            value.remove("ready");
        }
    } else if let Some((port, _)) = value
        .get("ports")
        .and_then(Value::as_object)
        .filter(|ports| ports.len() == 1)
        .and_then(|ports| ports.iter().next())
        .filter(|(_, declaration)| {
            declaration
                .as_object()
                .is_some_and(|declaration| !declaration.contains_key("protocol"))
        })
    {
        value.insert("ready".into(), json!({"tcp":{"port":port}}));
    }
}
