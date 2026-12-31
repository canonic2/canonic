//! Canonical definition changes. A replacement retains its original slot.
use super::{Deserialize, Invalid, Serialize, Value, label};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    pub(super) after: u64,
    pub(super) add: Vec<Value>,
    pub(super) remove: Vec<String>,
}

pub(super) fn name(tool: &Value) -> Result<&str, Invalid> {
    let key = tool["name"].as_str().ok_or(Invalid)?;
    label(key)?;
    Ok(key)
}

pub(super) fn validate(tools: &[Value]) -> Result<(), Invalid> {
    let mut names = BTreeSet::new();
    for tool in tools {
        if !names.insert(name(tool)?) {
            return Err(Invalid);
        }
    }
    Ok(())
}

pub(super) fn validate_history(
    first: u64,
    base: &[Value],
    changes: &[Change],
) -> Result<(), Invalid> {
    validate(base)?;
    let mut tools = base
        .iter()
        .map(|v| Ok((name(v)?, v)))
        .collect::<Result<BTreeMap<_, _>, Invalid>>()?;
    let mut lower = Some(first);
    for c in changes {
        if lower.is_none_or(|n| c.after < n) || (c.add.is_empty() && c.remove.is_empty()) {
            return Err(Invalid);
        }
        lower = c.after.checked_add(1);
        validate(&c.add)?;
        let removed = c.remove.iter().map(String::as_str).collect::<BTreeSet<_>>();
        for key in &c.remove {
            tools.remove(key.as_str()).ok_or(Invalid)?;
        }
        for tool in &c.add {
            let key = name(tool)?;
            if removed.contains(key) || tools.insert(key, tool) == Some(tool) {
                return Err(Invalid);
            }
        }
    }
    Ok(())
}

impl Change {
    pub(super) fn between(
        after: u64,
        base: &[Value],
        previous: &[Self],
        current: &[Value],
    ) -> Result<Option<Self>, Invalid> {
        let mut earlier = BTreeMap::new();
        let mut order = 0;
        for (remove, add) in std::iter::once((&[][..], base)).chain(
            previous
                .iter()
                .map(|c| (c.remove.as_slice(), c.add.as_slice())),
        ) {
            for key in remove {
                earlier.remove(key.as_str());
            }
            for tool in add {
                let slot = earlier.entry(name(tool)?).or_insert((order, tool));
                slot.1 = tool;
                order += 1;
            }
        }
        let mut add = Vec::new();
        for tool in current {
            if earlier
                .remove(name(tool)?)
                .is_none_or(|(_, old)| old != tool)
            {
                add.push(tool.clone());
            }
        }
        let mut dropped = earlier.into_iter().collect::<Vec<_>>();
        dropped.sort_unstable_by_key(|(_, (position, _))| *position);
        let remove = dropped
            .into_iter()
            .map(|(key, _)| key.to_owned())
            .collect::<Vec<_>>();
        Ok((!add.is_empty() || !remove.is_empty()).then_some(Self { after, add, remove }))
    }
}
