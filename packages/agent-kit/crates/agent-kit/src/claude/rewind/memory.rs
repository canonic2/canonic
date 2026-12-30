//! Plan reversals without opening a path named by provider output.
use super::{Error, Limits, Result, Value, id, optional, scan};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// A candidate change. Verify the destination and its current contents
/// under the same lock as the host's conditional update.
pub struct Restore {
    path: PathBuf,
    expected: String,
    prior: Option<String>,
}

/// Sensitive content for the authorized host only.
#[derive(PartialEq, Eq)]
pub enum Action<'a> {
    Remove,
    Replace(&'a str),
}

impl Restore {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return no action for a missing file or a later writer's change.
    /// Only Claude's modification stamp inside front matter may differ.
    #[must_use]
    pub fn action(&self, current: Option<&str>) -> Option<Action<'_>> {
        same(current?, &self.expected).then(|| {
            self.prior
                .as_deref()
                .map_or(Action::Remove, Action::Replace)
        })
    }
}

fn same(left: &str, right: &str) -> bool {
    fn parts(value: &str) -> Option<(&str, &str)> {
        let rest = value.strip_prefix("---\n")?;
        let (header, content) = rest.split_once("\n---")?;
        (content.is_empty() || content.starts_with('\n')).then_some((header, content))
    }
    fn stamp(line: &str) -> &str {
        if line
            .trim_start_matches([' ', '\t'])
            .starts_with("modified:")
        {
            ""
        } else {
            line
        }
    }
    if left == right {
        return true;
    }
    let (Some((a, body)), Some((b, other))) = (parts(left), parts(right)) else {
        return false;
    };
    body == other && a.split('\n').map(stamp).eq(b.split('\n').map(stamp))
}

fn charge(budget: &mut usize, n: usize) -> Result<()> {
    *budget = budget.checked_sub(n).ok_or(Error::Limit)?;
    Ok(())
}

fn write(path: &Path, result: &Value, budget: &mut usize) -> Result<Restore> {
    let prior = match result.get("originalFile") {
        Some(Value::String(s)) => Some(s.as_str()),
        Some(Value::Null) => None,
        _ => return Err(Error::Invalid),
    };
    charge(budget, path.as_os_str().len())?;
    charge(budget, prior.map_or(0, str::len))?;
    let expected = if let Some(text) = result.get("content") {
        let value = text.as_str().ok_or(Error::Invalid)?;
        charge(budget, value.len())?;
        value.to_owned()
    } else {
        let before = prior.ok_or(Error::Invalid)?;
        let old = result["oldString"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(Error::Invalid)?;
        let new = result["newString"].as_str().ok_or(Error::Invalid)?;
        let all = match result.get("replaceAll") {
            Some(Value::Bool(value)) => *value,
            None => false,
            _ => return Err(Error::Invalid),
        };
        let count = before
            .matches(old)
            .take(if all { usize::MAX } else { 1 })
            .count();
        if count == 0 {
            return Err(Error::Invalid);
        }
        let length = (before.len() - count * old.len())
            .checked_add(count.checked_mul(new.len()).ok_or(Error::Limit)?)
            .ok_or(Error::Limit)?;
        charge(budget, length)?;
        before.replacen(old, new, count)
    };
    Ok(Restore {
        path: path.to_owned(),
        expected,
        prior: prior.map(str::to_owned),
    })
}

struct Entry {
    parent: Option<String>,
    change: Option<Restore>,
}

#[derive(Default)]
struct Chain {
    rows: BTreeMap<String, Entry>,
    last: Option<String>,
}

impl Chain {
    fn push(
        &mut self,
        uuid: &str,
        row: &Value,
        admit: &impl Fn(&Path) -> bool,
        budget: &mut usize,
    ) -> Result<()> {
        let result = &row["toolUseResult"];
        let change = match result["filePath"].as_str().map(Path::new) {
            Some(path)
                if admit(path)
                    && (result.get("originalFile").is_some()
                        || result.get("content").is_some()
                        || result.get("oldString").is_some()) =>
            {
                Some(write(path, result, budget)?)
            }
            _ => None,
        };
        let parent = optional(row, "parentUuid")?
            .or(optional(row, "logicalParentUuid")?)
            .map(str::to_owned);
        if self
            .rows
            .insert(uuid.to_owned(), Entry { parent, change })
            .is_some()
        {
            return Err(Error::Invalid);
        }
        self.last = Some(uuid.to_owned());
        Ok(())
    }

    fn plan(mut self, head: Option<&str>, cursor: Option<&str>) -> Result<Vec<Restore>> {
        let mut current = head.map(str::to_owned).or(self.last);
        let mut plans = BTreeMap::<PathBuf, Restore>::new();
        let mut blocked = BTreeSet::new();
        while current.as_deref() != cursor {
            let uuid = current.ok_or(Error::Unreachable)?;
            let entry = self.rows.remove(&uuid).ok_or(Error::Unreachable)?;
            current = entry.parent;
            let Some(change) = entry.change else {
                continue;
            };
            if blocked.contains(&change.path) {
                continue;
            }
            if let Some(later) = plans.get_mut(&change.path) {
                if later
                    .prior
                    .as_deref()
                    .is_some_and(|value| same(value, &change.expected))
                {
                    later.prior = change.prior;
                } else {
                    // The newer change captured an intervening writer. Stop there.
                    blocked.insert(change.path);
                }
            } else {
                plans.insert(change.path.clone(), change);
            }
        }
        Ok(plans.into_values().collect())
    }
}

/// Plan undo of authorized note writes on one active branch, excluding
/// the cursor itself. Use `None` for the session start or the latest head.
/// The path predicate is for classification only. Never treat provider
/// paths as authority. Recheck the exact destination before a write.
///
/// # Errors
/// Rejects conflicting evidence, truncated ancestry, cycles, malformed
/// writes, unreadable input and budget overflow. No file is modified.
pub fn memory(
    input: &mut (impl Read + Seek),
    session: &str,
    head: Option<&str>,
    cursor: Option<&str>,
    limits: Limits,
    admit: impl Fn(&Path) -> bool,
) -> Result<Vec<Restore>> {
    let head = head.map(id).transpose()?;
    let cursor = cursor.map(id).transpose()?;
    let end = input.seek(SeekFrom::End(0))?;
    let mut collect = |start| {
        let mut chain = Chain::default();
        let mut budget = limits.memory_bytes;
        scan(input, session, limits, end, start, |uuid, row| {
            chain.push(uuid, row, &admit, &mut budget)
        })?;
        chain.plan(head, cursor)
    };
    let start = end.saturating_sub(limits.tail);
    if cursor.is_some() && start > 0 && limits.tail > 0 {
        match collect(start) {
            Err(Error::Unreachable) => {}
            other => return other,
        }
    }
    collect(0)
}
