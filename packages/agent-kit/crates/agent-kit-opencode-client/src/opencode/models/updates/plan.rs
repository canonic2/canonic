//! Decide how much of a declaration timeline can stay in place.
use super::super::compatibility::ToolUpdate;
use super::{
    Invalid, Projection, Value,
    change::{name, validate},
    label,
};
use std::collections::{BTreeMap, BTreeSet};

/// A proposed in-place change. Check whether the route accepts each
/// definition and the surrounding message sequence before returning true.
pub struct Placement<'a> {
    pub index: usize,
    pub added: &'a [Value],
    pub removed: &'a [&'a Value],
}

fn expand(
    tool: &Value,
    prefix: &str,
    level: u8,
    emit: &mut impl FnMut(&Value, String),
) -> Result<(), Invalid> {
    let id = format!("{prefix}{}", name(tool)?);
    if tool["type"] == "namespace" {
        let children = tool["tools"].as_array().ok_or(Invalid)?;
        let next = level.checked_sub(1).ok_or(Invalid)?;
        validate(children)?;
        let prefix = format!("{id}_");
        for child in children {
            expand(child, &prefix, next, emit)?;
        }
    } else {
        emit(tool, id);
    }
    Ok(())
}

/// Lower namespace paths to underscore-separated leaf names.
///
/// # Errors
/// Rejects name collisions, missing names, malformed namespaces or more
/// than 32 nested namespaces. Apply the same names to the dispatch map.
pub fn flatten(tools: &[Value]) -> Result<Vec<Value>, Invalid> {
    validate(tools)?;
    let mut result = Vec::new();
    for tool in tools {
        expand(tool, "", 32, &mut |v, id| {
            let mut leaf = v.clone();
            leaf["name"] = id.into();
            result.push(leaf);
        })?;
    }
    validate(&result)?;
    Ok(result)
}

fn leaves(tools: &[Value]) -> Result<BTreeSet<String>, Invalid> {
    validate(tools)?;
    let mut names = BTreeSet::new();
    let mut unique = true;
    for tool in tools {
        expand(tool, "", 32, &mut |_, id| unique &= names.insert(id))?;
    }
    if !unique {
        return Err(Invalid);
    }
    Ok(names)
}

struct Delta<'a> {
    add: &'a [Value],
    remove: BTreeSet<&'a str>,
}

fn entries<'a>(input: &'a Value, key: &str) -> Result<&'a [Value], Invalid> {
    match input.get(key) {
        None => Ok(&[]),
        Some(Value::Array(v)) => Ok(v),
        _ => Err(Invalid),
    }
}

impl<'a> Delta<'a> {
    fn parse(input: &'a Value) -> Result<Self, Invalid> {
        let fields = input.as_object().ok_or(Invalid)?;
        if fields.keys().any(|k| k != "add" && k != "remove") {
            return Err(Invalid);
        }
        let add = entries(input, "add")?;
        validate(add)?;
        let mut remove = BTreeSet::new();
        for value in entries(input, "remove")? {
            let key = value.as_str().ok_or(Invalid)?;
            label(key)?;
            remove.insert(key);
        }
        Ok(Self { add, remove })
    }

    fn merge<'b>(&self, before: &'b [Value]) -> Result<(Vec<Value>, Vec<&'b Value>), Invalid> {
        let mut insertions = self
            .add
            .iter()
            .map(|v| Ok((name(v)?, v)))
            .collect::<Result<BTreeMap<_, _>, Invalid>>()?;
        let mut removed = Vec::new();
        let mut tools = Vec::new();
        for old in before {
            let key = name(old)?;
            if self.remove.contains(key) {
                if !insertions.contains_key(key) {
                    removed.push(old);
                }
            } else {
                tools.push(insertions.remove(key).unwrap_or(old).clone());
            }
        }
        for addition in self.add {
            if insertions.contains_key(name(addition)?) {
                tools.push(addition.clone());
            }
        }
        Ok((tools, removed))
    }
}

impl Projection {
    /// Use only update kinds supported by both model and protocol. A
    /// placement rejected by the host folds that change and every earlier
    /// change into the initial tools. An empty set folds all changes. No
    /// additional message text is produced. Review before sending.
    ///
    /// # Errors
    /// Rejects malformed markers and conflicting definition names.
    pub fn plan(
        &self,
        kinds: &[ToolUpdate],
        mut place: impl FnMut(Placement<'_>) -> bool,
    ) -> Result<Self, Invalid> {
        let mut tools = self.tools.clone();
        let mut names = leaves(&tools)?;
        let mut declared = tools
            .iter()
            .map(|v| name(v).map(str::to_owned))
            .collect::<Result<BTreeSet<_>, _>>()?;
        let mut baseline = tools.clone();
        let mut keep = BTreeMap::new();
        let mut started = false;
        for (index, msg) in self.messages.iter().enumerate() {
            if msg["role"].as_str().ok_or(Invalid)? != "system" {
                started = true;
                continue;
            }
            let Some(input) = msg.get("tools") else {
                continue;
            };
            let delta = Delta::parse(input)?;
            let (updated, removed) = delta.merge(&tools)?;
            let next = leaves(&updated)?;
            let mut eligible = started
                && ((removed.is_empty() && names.is_subset(&next))
                    || kinds.contains(&ToolUpdate::Remove));
            for tool in delta.add {
                let kind = if declared.insert(name(tool)?.to_owned()) {
                    ToolUpdate::Add
                } else {
                    ToolUpdate::Replace
                };
                eligible &= kinds.contains(&kind);
            }
            if eligible
                && place(Placement {
                    index,
                    added: delta.add,
                    removed: &removed,
                })
            {
                if !delta.add.is_empty() || !removed.is_empty() {
                    keep.insert(index,serde_json::json!({"add":delta.add,"remove":removed.iter().map(|v|&v["name"]).collect::<Vec<_>>()}));
                }
            } else {
                keep.clear();
                baseline.clone_from(&updated);
            }
            tools = updated;
            names = next;
        }
        let mut messages = Vec::new();
        for (index, mut msg) in self.messages.iter().cloned().enumerate() {
            if msg["role"] == "system" && msg.get("tools").is_some() {
                if let Some(change) = keep.remove(&index) {
                    msg["tools"] = change;
                } else {
                    if msg["content"].as_array().is_some_and(Vec::is_empty) {
                        continue;
                    }
                    msg.as_object_mut().ok_or(Invalid)?.remove("tools");
                }
            }
            messages.push(msg);
        }
        Ok(Self {
            tools: baseline,
            messages,
            replayed: self.replayed,
        })
    }
}
