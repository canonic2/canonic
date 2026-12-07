//! The hook cannot attest what a running Codex session has loaded. Keep a
//! bounded superset of the owned rules it could retain, for refusal only.
use super::{Error, Plan, codex_path, files};
use crate::review::{Context, storage::Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

const KEY: &str = "retained_codex_prefixes";
const MAX_BYTES: usize = 128 * 1024;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retained {
    pub(crate) patterns: BTreeSet<Vec<Vec<String>>>,
    pub(crate) unverified: bool,
}

impl Retained {
    pub(crate) fn read(root: &Path, operator: &Value) -> Self {
        if let Some(value) = operator.get(KEY) {
            return Self::deserialize(value).unwrap_or_else(|_| Self::unverified());
        }
        match super::registration(operator) {
            Ok(registered) if registered.as_ref().is_none_or(|r| !r.covers("codex")) => {
                Self::default()
            }
            Ok(_) => {
                // An enrolled checkout can have an older live Codex session,
                // even if a prior migration already removed the file.
                let observed = codex_path().and_then(|path| files::read(root, path).ok().flatten());
                observed
                    .as_deref()
                    .and_then(generated_patterns)
                    .map_or_else(Self::unverified, |patterns| Self {
                        patterns,
                        unverified: false,
                    })
            }
            Err(_) => Self::unverified(),
        }
    }

    fn unverified() -> Self {
        Self {
            unverified: true,
            ..Self::default()
        }
    }
}

/// Keep both sides before altering the file. An interrupted write can leave
/// fewer grants than this record guards, but never more.
pub(in crate::review) fn retain(
    context: &Context,
    changes: &[files::Change],
    scope: Option<&Plan>,
) -> Result<(), Error> {
    let change = changes
        .iter()
        .find(|change| Some(change.path.as_str()) == codex_path());
    if change.is_none() && !scope.is_some_and(|plan| plan.affects("codex")) {
        return Ok(());
    }
    let root = Path::new(&context.project_root);
    let store = Store::open(root)?;
    let initial =
        scope.is_some_and(|plan| plan.previous.as_ref().is_none_or(|r| !r.covers("codex")));
    store.update_checkpoint_if_changed(context, &|| Ok(()), |state| {
        let mut retained = if initial && state.operator.get(KEY).is_none() {
            Retained::default()
        } else {
            Retained::read(root, &state.operator)
        };
        for source in change
            .into_iter()
            .flat_map(|change| [change.before.as_deref(), change.after.as_deref()])
            .flatten()
        {
            if let Some(patterns) = generated_patterns(source) {
                retained.patterns.extend(patterns);
            } else {
                retained.unverified = true;
            }
        }
        if crate::json::encoded_len(&retained).map_or(true, |bytes| bytes > MAX_BYTES) {
            retained.unverified = true;
        }
        if retained.unverified {
            retained.patterns.clear();
        }
        let next = serde_json::to_value(retained).expect("prefix record serializes");
        if state.operator[KEY] == next {
            return Ok(false);
        }
        state.operator[KEY] = next;
        Ok(true)
    })?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Position {
    Literal(String),
    Alternatives(Vec<String>),
}

/// Read only the literal Starlark subset Shield renders. Unknown content is
/// a reason to keep guarding handoff after repair, never a source of permission.
fn generated_patterns(source: &str) -> Option<BTreeSet<Vec<Vec<String>>>> {
    let mut lines = source
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'));
    let mut patterns = BTreeSet::new();
    while let Some(start) = lines.next() {
        if start != "prefix_rule(" {
            return None;
        }
        let pattern = lines
            .next()?
            .strip_prefix("    pattern = ")?
            .strip_suffix(',')?;
        let pattern: Vec<Position> = serde_json::from_str(pattern).ok()?;
        if lines.next()? != "    decision = \"allow\"," {
            return None;
        }
        let justification = lines
            .next()?
            .strip_prefix("    justification = ")?
            .strip_suffix(',')?;
        serde_json::from_str::<String>(justification).ok()?;
        let examples = lines
            .next()?
            .strip_prefix("    match = ")?
            .strip_suffix(',')?;
        serde_json::from_str::<Vec<Vec<String>>>(examples).ok()?;
        if lines.next()? != ")" {
            return None;
        }
        let pattern: Vec<Vec<String>> = pattern
            .into_iter()
            .map(|position| match position {
                Position::Literal(token) => vec![token],
                Position::Alternatives(tokens) => tokens,
            })
            .collect();
        if pattern.len() < 2 || pattern.iter().any(Vec::is_empty) {
            return None;
        }
        patterns.insert(pattern);
    }
    Some(patterns)
}
