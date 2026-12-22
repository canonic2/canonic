//! The hook cannot attest what a running Codex session has loaded. Keep a
//! bounded superset of the owned rules it could retain, for refusal only.
use super::{Error, Plan, codex_path, files};
use crate::review::{Context, storage::Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

const KEY: &str = "retained_codex_prefixes";
const VERSION: u32 = 2;
const MAX_BYTES: usize = 128 * 1024;
/// The digest of the rules file Shield last wrote, which tells it apart from
/// one a person changed since.
const WRITTEN: &str = "written_codex_rules";

/// Whether `rules` is exactly the file Shield last wrote.
pub(super) fn wrote(operator: &Value, rules: &str) -> bool {
    operator[WRITTEN] == crate::policy::fingerprint(rules.as_bytes())
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retained {
    pub(crate) patterns: BTreeSet<Vec<Vec<String>>>,
    pub(crate) unverified: bool,
}

/// The stored form. Its version keeps 0.77 readers, which refuse unknown
/// fields, failing closed instead of misreading a converted record.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    patterns: BTreeSet<Vec<Vec<String>>>,
    unverified: bool,
}

impl Retained {
    pub(crate) fn read(root: &Path, operator: &Value) -> Self {
        if let Some(value) = operator.get(KEY) {
            return Self::decode(value).unwrap_or_else(Self::unverified);
        }
        match super::registration(operator) {
            Ok(registered) if registered.as_ref().is_none_or(|r| !r.covers("codex")) => {
                Self::default()
            }
            // Shield records each projection before it writes one, so with no
            // record only the file can describe an earlier projection. A
            // missing file grants nothing; unreadable content stays unknown.
            Ok(_) => match codex_path().map(|path| files::read(root, path)) {
                None | Some(Ok(None)) => Self::default(),
                Some(Ok(Some(source))) => {
                    generated_patterns(&source).map_or_else(Self::unverified, |patterns| Self {
                        patterns,
                        unverified: false,
                    })
                }
                Some(Err(_)) => Self::unverified(),
            },
            Err(_) => Self::unverified(),
        }
    }

    /// Shield 0.77 wrote a versionless record and marked an enrolled checkout
    /// without a prefix file as unverified, which refused every incomplete
    /// Codex request for good. Its unverified records cannot say why, and that
    /// one is the state 0.77 produced from every earlier explicit enrollment,
    /// so convert them to the patterns they kept, which were none.
    fn decode(value: &Value) -> Option<Self> {
        if value.get("version").is_none() {
            let legacy = Self::deserialize(value).ok()?;
            return Some(if legacy.unverified {
                Self::default()
            } else {
                legacy
            });
        }
        Record::deserialize(value)
            .ok()
            .filter(|record| record.version == VERSION)
            .map(|record| Self {
                patterns: record.patterns,
                unverified: record.unverified,
            })
    }

    fn encode(self) -> Value {
        let Self {
            patterns,
            unverified,
        } = self;
        serde_json::to_value(Record {
            version: VERSION,
            patterns,
            unverified,
        })
        .expect("prefix record serializes")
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
        let next = retained.encode();
        let digest = |rules: &String| crate::policy::fingerprint(rules.as_bytes());
        let written = change.map(|change| json!(change.after.as_ref().map(digest)));
        if state.operator[KEY] == next
            && written
                .as_ref()
                .is_none_or(|written| state.operator[WRITTEN] == *written)
        {
            return Ok(false);
        }
        state.operator[KEY] = next;
        if let Some(written) = written {
            state.operator[WRITTEN] = written;
        }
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
pub(super) fn generated_patterns(source: &str) -> Option<BTreeSet<Vec<Vec<String>>>> {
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
        if pattern.is_empty() || pattern.iter().any(Vec::is_empty) {
            return None;
        }
        patterns.insert(pattern);
    }
    Some(patterns)
}
