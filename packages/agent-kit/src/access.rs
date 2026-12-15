//! Owned directory-access entries in native agent settings.
//!
//! A product grants an agent working in one folder access to other absolute
//! folders by adding entries to the agent's own project settings: a string
//! list (Claude Code, Codex, Gemini CLI) or an allow map keyed by a path
//! pattern (`OpenCode`). The caller keeps the set of entries it added and passes
//! it back on the next merge. A merge adds missing selected roots, withdraws
//! one occurrence of each previously owned root no longer selected, and never
//! adopts, rewrites or removes an entry it did not add. Malformed settings are
//! refused rather than replaced.
use crate::{Error, Format, Result};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};

/// Absolute folders, as UTF-8 strings.
pub type Roots = BTreeSet<String>;

/// The most roots one destination accepts from a product.
pub const MAX_ROOTS: usize = 64;

/// How a destination stores one root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// One string item per root in a list.
    List,
    /// One map entry per root, keyed by the root followed by `suffix`, with
    /// the value `"allow"`.
    AllowMap {
        /// Appended to the root to form the entry's key, such as `/**`.
        suffix: &'static str,
    },
}

/// Where an agent reads additional directories from its project settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Destination {
    /// The agent ID, such as `claude`.
    pub agent: &'static str,
    /// The project-relative settings file.
    pub file: &'static str,
    pub format: Format,
    /// The objects holding `key`, one key per level from the document root.
    pub table: &'static [&'static str],
    /// The member holding the roots.
    pub key: &'static str,
    pub shape: Shape,
    /// Edit only an existing `OpenCode` 1.x document. `OpenCode` 2.x allows
    /// external directories by default and reads a different permission
    /// format, so a missing file or a 2.x document is left alone.
    pub opencode_v1_only: bool,
}

/// Project-level directory-access destinations, one per agent that has one.
/// GitHub Copilot CLI has no project setting, and its `--add-dir` also
/// trusts the folder's skills and agents; Antigravity CLI has no workspace
/// setting. Neither has a destination.
pub const DESTINATIONS: &[Destination] = &[
    Destination {
        agent: "claude",
        file: ".claude/settings.local.json",
        format: Format::Json,
        table: &["permissions"],
        key: "additionalDirectories",
        shape: Shape::List,
        opencode_v1_only: false,
    },
    Destination {
        agent: "codex",
        file: ".codex/config.toml",
        format: Format::Toml,
        table: &["sandbox_workspace_write"],
        key: "writable_roots",
        shape: Shape::List,
        opencode_v1_only: false,
    },
    Destination {
        agent: "gemini",
        file: ".gemini/settings.json",
        format: Format::Jsonc,
        table: &["context"],
        key: "includeDirectories",
        shape: Shape::List,
        opencode_v1_only: false,
    },
    Destination {
        agent: "opencode",
        file: "opencode.json",
        format: Format::Jsonc,
        table: &["permission"],
        key: "external_directory",
        shape: Shape::AllowMap { suffix: "/**" },
        opencode_v1_only: true,
    },
];

/// The project-level directory-access destination of `agent`, if it has one.
#[must_use]
pub fn destination(agent: &str) -> Option<&'static Destination> {
    DESTINATIONS.iter().find(|d| d.agent == agent)
}

/// The outcome of [`merge`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merged {
    /// The document after the merge; `None` when there was none and nothing
    /// needed adding.
    pub source: Option<String>,
    /// The selected roots this caller owns afterwards: those it added now and
    /// those it owned before that are still present.
    pub owned: Roots,
    /// Whether `source` differs from the input.
    pub changed: bool,
}

/// Check that `root` is a normalized absolute UTF-8 folder path within the
/// bounds a destination accepts.
///
/// # Errors
/// Returns an error for a relative path, `.` or `..` components, a trailing
/// separator, NUL, or a path longer than 4096 bytes.
pub fn validate_root(root: &str) -> Result<()> {
    let path = Path::new(root);
    // `Path::components` drops interior `.` segments, so check the text too.
    let normalized = path
        .components()
        .all(|c| !matches!(c, Component::CurDir | Component::ParentDir))
        && root
            .split(['/', std::path::MAIN_SEPARATOR])
            .skip(1)
            .all(|segment| !matches!(segment, "." | ".."));
    if !path.is_absolute()
        || !normalized
        || root.len() > 4096
        || root.contains('\0')
        || (root.len() > 1 && root.ends_with(std::path::MAIN_SEPARATOR))
    {
        return Err(Error::invalid(
            "A directory-access root must be a normalized absolute path",
        ));
    }
    Ok(())
}

/// Keep only the outermost of `roots`: a root inside another selected root
/// is already covered by it. Never adds a common parent.
#[must_use]
pub fn collapse(roots: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = roots.into_iter().collect();
    roots.sort_by_key(|root| root.components().count());
    let mut kept: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !kept.iter().any(|outer| root.starts_with(outer)) {
            kept.push(root);
        }
    }
    kept.sort();
    kept
}

/// The roots `destination` holds in `source`, in document order, including
/// entries other writers added.
///
/// # Errors
/// Returns an error when the document or the selected member is malformed.
pub fn present(destination: &Destination, source: Option<&str>) -> Result<Vec<String>> {
    let Some(source) = source else {
        return Ok(Vec::new());
    };
    Ok(Current::read(destination, source)?.roots(destination))
}

/// Whether every root in `owned` is present in `source`.
///
/// # Errors
/// Returns an error when the document or the selected member is malformed.
pub fn holds(destination: &Destination, source: Option<&str>, owned: &Roots) -> Result<bool> {
    let present = present(destination, source)?;
    Ok(owned.iter().all(|root| present.contains(root)))
}

/// Add each root of `selected` missing from `source`, and withdraw one
/// occurrence of each root of `previous` that `selected` no longer holds.
/// `previous` is the set this caller owned. Entries it never owned stay, even
/// when they match a selected or withdrawn root, and a matching entry that is
/// already present is not adopted.
///
/// # Errors
/// Returns an error for invalid roots, more than [`MAX_ROOTS`] roots, or
/// malformed settings: invalid JSON or TOML, a non-object table, a non-list
/// or non-string list, or an allow map holding non-string decisions.
pub fn merge(
    destination: &Destination,
    source: Option<&str>,
    previous: &Roots,
    selected: &Roots,
) -> Result<Merged> {
    for root in previous.iter().chain(selected) {
        validate_root(root)?;
    }
    if previous.len() > MAX_ROOTS || selected.len() > MAX_ROOTS {
        return Err(Error::invalid("Too many directory-access roots"));
    }
    let unchanged = |owned| Merged {
        source: source.map(str::to_owned),
        owned,
        changed: false,
    };
    if destination.opencode_v1_only && !opencode_v1(destination, source)? {
        // Nothing to grant on 2.x; ownership of entries in a document that
        // became 2.x is dropped with no edit, as 2.x does not read them.
        return Ok(unchanged(Roots::new()));
    }
    let current = match source {
        Some(source) => Current::read(destination, source)?,
        None if selected.is_empty() => return Ok(unchanged(Roots::new())),
        None => Current::Empty,
    };
    let mut entries = current.entries();
    // An ungrantable root is withdrawn like an unselected one, so an entry
    // added earlier never stays behind unowned.
    let selected: Roots = selected
        .iter()
        .filter(|root| grantable(destination, &entries, root))
        .cloned()
        .collect();
    let mut owned = Roots::new();
    let mut changed = false;
    for root in previous.difference(&selected) {
        let key = entry_key(destination, root);
        // Remove the last occurrence: an earlier duplicate is another writer's.
        if let Some(index) = entries.iter().rposition(|entry| entry.owned_form(&key)) {
            entries.remove(index);
            changed = true;
        }
    }
    for root in &selected {
        let key = entry_key(destination, root);
        match entries.iter().find(|entry| entry.key == key) {
            None => {
                entries.push(Entry::allowed(key));
                owned.insert(root.clone());
                changed = true;
            }
            Some(entry) if previous.contains(root) && entry.owned_form(&key) => {
                owned.insert(root.clone());
            }
            Some(_) => {}
        }
    }
    if !changed {
        return Ok(unchanged(owned));
    }
    // Changed and now empty means this caller's withdrawal emptied the member
    // (an addition would have left an entry), so the member goes with it. A
    // member that was already empty is left alone above.
    let source = if entries.is_empty() {
        let removed = current.remove(destination, source.unwrap_or_default())?;
        without_empty_table(destination, removed)?
    } else {
        current.write(destination, source.unwrap_or_default(), &entries)?
    };
    Ok(Merged {
        source: Some(source),
        owned,
        changed: true,
    })
}

/// `source` without the destination's member, so the rest of a document can
/// be compared or reconciled on its own. `None` stays `None`.
///
/// # Errors
/// Returns an error when the document or the selected member is malformed.
pub fn without(destination: &Destination, source: Option<&str>) -> Result<Option<String>> {
    let Some(source) = source else {
        return Ok(None);
    };
    let current = Current::read(destination, source)?;
    current.remove(destination, source).map(Some)
}

/// `source` with the destination's member replaced by the one `from` holds,
/// or removed when `from` holds none. A missing `source` gains a document only
/// when `from` holds the member.
///
/// # Errors
/// Returns an error when either document or its member is malformed.
pub fn with_member_of(
    destination: &Destination,
    source: Option<&str>,
    from: Option<&str>,
) -> Result<Option<String>> {
    let member = match from {
        Some(from) => Current::read(destination, from)?.member(),
        None => None,
    };
    match (source, member) {
        (None, None) => Ok(None),
        (Some(source), None) => without(destination, Some(source)),
        (source, Some(entries)) => {
            let text = source.unwrap_or_default();
            let current = match source {
                Some(source) => Current::read(destination, source)?,
                None => Current::Empty,
            };
            current.write(destination, text, &entries).map(Some)
        }
    }
}

/// Whether `source` is an existing `OpenCode` 1.x document: not missing, and
/// neither a 2.x `mcp.servers` map nor a 2.x `permissions` rule list.
fn opencode_v1(destination: &Destination, source: Option<&str>) -> Result<bool> {
    let Some(source) = source.filter(|source| !source.trim().is_empty()) else {
        return Ok(false);
    };
    let root = crate::document::parse_json_value(source, destination.format == Format::Json)?;
    Ok(!root.get("permissions").is_some_and(Value::is_array)
        && !crate::entries::opencode_v2_file(source, destination.format)?)
}

/// Whether `root` can be granted in `destination` without widening access.
///
/// An allow map is a list of path patterns where the last match wins, and a
/// granted entry goes last. A root whose name holds a pattern character
/// would match sibling folders, and granting a root that holds an earlier
/// non-`allow` entry of another writer would override that exclusion; both
/// are left ungranted. A list destination names folders literally.
fn grantable(destination: &Destination, entries: &[Entry], root: &str) -> bool {
    match destination.shape {
        Shape::List => true,
        Shape::AllowMap { .. } => {
            let inside = format!("{root}/");
            !root.contains(['*', '?', '[', ']', '{', '}'])
                && !entries.iter().any(|entry| {
                    entry.key.starts_with(&inside)
                        && entry
                            .decision
                            .as_ref()
                            .is_some_and(|decision| decision != "allow")
                })
        }
    }
}

/// The entry text that stands for `root` in `destination`.
fn entry_key(destination: &Destination, root: &str) -> String {
    match destination.shape {
        Shape::List => root.to_owned(),
        Shape::AllowMap { suffix } => format!("{root}{suffix}"),
    }
}

/// One list item, or one allow-map entry with its decision.
#[derive(Clone, Debug)]
struct Entry {
    key: String,
    decision: Option<Value>,
}

impl Entry {
    fn allowed(key: String) -> Self {
        Self {
            key,
            decision: None,
        }
    }

    /// Whether this is `key` in the form this module writes. A map entry
    /// whose decision another writer changed is no longer that form.
    fn owned_form(&self, key: &str) -> bool {
        self.key == key
            && self
                .decision
                .as_ref()
                .is_none_or(|decision| decision == "allow")
    }
}

/// `source` without the destination's innermost table when removing the
/// member left it empty, so a withdrawal that emptied the member leaves no
/// `{}` or bare `[table]` behind. A table holding anything else stays.
fn without_empty_table(destination: &Destination, source: String) -> Result<String> {
    let Some((name, parents)) = destination.table.split_last() else {
        return Ok(source);
    };
    match destination.format {
        Format::Toml => {
            let mut document: toml_edit::DocumentMut = source
                .parse()
                .map_err(|_| Error::invalid("Invalid TOML configuration"))?;
            let empty = document
                .get(name)
                .and_then(toml_edit::Item::as_table_like)
                .is_some_and(toml_edit::TableLike::is_empty);
            if parents.is_empty() && empty {
                document.remove(name);
                return Ok(document.to_string());
            }
            Ok(source)
        }
        Format::Json | Format::Jsonc => {
            let root =
                crate::document::parse_json_value(&source, destination.format == Format::Json)?;
            let table = destination
                .table
                .iter()
                .try_fold(&root, |value, key| value.get(*key));
            if table
                .and_then(Value::as_object)
                .is_some_and(serde_json::Map::is_empty)
            {
                return crate::document::edit_path(
                    &source,
                    destination.format,
                    parents,
                    name,
                    None,
                )
                .map(|(_, edited)| edited);
            }
            Ok(source)
        }
        Format::Yaml => Ok(source),
    }
}

/// A parsed document and the selected member's current entries, `None` when
/// the member is absent.
enum Current {
    Empty,
    Json(Option<Vec<Entry>>),
    Toml(toml_edit::DocumentMut, Option<Vec<Entry>>),
}

impl Current {
    fn read(destination: &Destination, source: &str) -> Result<Self> {
        match destination.format {
            Format::Json | Format::Jsonc => {
                let root = if source.trim().is_empty() {
                    Value::Object(serde_json::Map::new())
                } else {
                    crate::document::parse_json_value(source, destination.format == Format::Json)?
                };
                Ok(Self::Json(json_entries(destination, &root)?))
            }
            Format::Toml => {
                let document: toml_edit::DocumentMut = source
                    .parse()
                    .map_err(|_| Error::invalid("Invalid TOML configuration"))?;
                let entries = toml_entries(destination, &document)?;
                Ok(Self::Toml(document, entries))
            }
            Format::Yaml => Err(Error::invalid(
                "Directory access is not supported in YAML configuration",
            )),
        }
    }

    fn member(&self) -> Option<Vec<Entry>> {
        match self {
            Self::Empty => None,
            Self::Json(entries) | Self::Toml(_, entries) => entries.clone(),
        }
    }

    fn entries(&self) -> Vec<Entry> {
        self.member().unwrap_or_default()
    }

    /// `source` without the member; unchanged when it is absent.
    fn remove(&self, destination: &Destination, source: &str) -> Result<String> {
        match self {
            Self::Empty | Self::Json(None) | Self::Toml(_, None) => Ok(source.to_owned()),
            Self::Json(Some(_)) => crate::document::edit_path(
                source,
                destination.format,
                destination.table,
                destination.key,
                None,
            )
            .map(|(_, edited)| edited),
            Self::Toml(document, Some(_)) => {
                let mut document = document.clone();
                if let Some(table) = destination
                    .table
                    .first()
                    .and_then(|name| document.get_mut(name))
                    .and_then(toml_edit::Item::as_table_like_mut)
                {
                    table.remove(destination.key);
                }
                Ok(document.to_string())
            }
        }
    }

    fn roots(&self, destination: &Destination) -> Vec<String> {
        self.entries()
            .into_iter()
            .filter_map(|entry| match destination.shape {
                Shape::List => Some(entry.key),
                Shape::AllowMap { suffix } => entry
                    .owned_form(&entry.key)
                    .then(|| entry.key.strip_suffix(suffix).map(str::to_owned))
                    .flatten(),
            })
            .collect()
    }

    fn write(&self, destination: &Destination, source: &str, entries: &[Entry]) -> Result<String> {
        if let (Shape::AllowMap { .. }, Self::Empty | Self::Json(_)) = (destination.shape, self) {
            return self.write_map_entries(destination, source, entries);
        }
        let value = match destination.shape {
            Shape::List => Value::Array(
                entries
                    .iter()
                    .map(|entry| Value::String(entry.key.clone()))
                    .collect(),
            ),
            Shape::AllowMap { .. } => Value::Object(
                entries
                    .iter()
                    .map(|entry| {
                        (
                            entry.key.clone(),
                            entry
                                .decision
                                .clone()
                                .unwrap_or_else(|| Value::String("allow".into())),
                        )
                    })
                    .collect(),
            ),
        };
        match self {
            Self::Toml(document, _) => toml_write(destination, document, &value),
            Self::Empty if destination.format == Format::Toml => {
                toml_write(destination, &toml_edit::DocumentMut::new(), &value)
            }
            Self::Empty | Self::Json(_) => {
                let source = if source.trim().is_empty() {
                    "{}\n"
                } else {
                    source
                };
                crate::document::edit_path(
                    source,
                    destination.format,
                    destination.table,
                    destination.key,
                    Some(&value),
                )
                .map(|(_, edited)| edited)
            }
        }
    }
}

impl Current {
    /// Edits a JSON allow map one entry at a time: removed entries are cut
    /// and new ones appended, so every other entry keeps its text and its
    /// position. Rewriting the whole map would sort its keys and change
    /// which pattern matches last.
    fn write_map_entries(
        &self,
        destination: &Destination,
        source: &str,
        entries: &[Entry],
    ) -> Result<String> {
        let before = self.entries();
        let path: Vec<&str> = destination
            .table
            .iter()
            .copied()
            .chain([destination.key])
            .collect();
        let mut edited = if source.trim().is_empty() {
            "{}\n".to_owned()
        } else {
            source.to_owned()
        };
        let removed = before
            .iter()
            .filter(|old| !entries.iter().any(|entry| entry.key == old.key))
            .map(|old| (old.key.as_str(), None));
        let allow = Value::String("allow".into());
        let added = entries
            .iter()
            .filter(|entry| !before.iter().any(|old| old.key == entry.key))
            .map(|entry| {
                (
                    entry.key.as_str(),
                    Some(entry.decision.as_ref().unwrap_or(&allow)),
                )
            });
        for (key, value) in removed.chain(added) {
            edited = crate::document::edit_path(&edited, destination.format, &path, key, value)?.1;
        }
        Ok(edited)
    }
}

fn malformed(destination: &Destination) -> Error {
    let shape = match destination.shape {
        Shape::List => "a list of strings",
        Shape::AllowMap { .. } => "an object of string decisions",
    };
    Error::invalid(format!(
        "{}.{} in {} must be {shape}; repair it before directory access can be published",
        destination.table.join("."),
        destination.key,
        destination.file
    ))
}

fn json_entries(destination: &Destination, root: &Value) -> Result<Option<Vec<Entry>>> {
    let mut object = root;
    for key in destination.table {
        if !object.is_object() {
            return Err(table_error(destination));
        }
        match object.get(*key) {
            Some(child) => object = child,
            None => return Ok(None),
        }
    }
    if !object.is_object() {
        return Err(table_error(destination));
    }
    let Some(member) = object.get(destination.key) else {
        return Ok(None);
    };
    let entries: Result<Vec<Entry>> = match (destination.shape, member) {
        (Shape::List, Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(|key| Entry::allowed(key.to_owned()))
                    .ok_or_else(|| malformed(destination))
            })
            .collect(),
        (Shape::AllowMap { .. }, Value::Object(map)) => map
            .iter()
            .map(|(key, decision)| {
                decision
                    .is_string()
                    .then(|| Entry {
                        key: key.clone(),
                        decision: Some(decision.clone()),
                    })
                    .ok_or_else(|| malformed(destination))
            })
            .collect(),
        _ => Err(malformed(destination)),
    };
    entries.map(Some)
}

fn table_error(destination: &Destination) -> Error {
    Error::invalid(format!(
        "{} and its parents in {} must be objects",
        destination.table.join("."),
        destination.file
    ))
}

fn toml_table<'a>(
    destination: &Destination,
    document: &'a toml_edit::DocumentMut,
) -> Result<Option<&'a dyn toml_edit::TableLike>> {
    let [name] = destination.table else {
        return Err(Error::invalid(
            "Nested directory-access tables are supported only in JSON configuration",
        ));
    };
    document
        .get(name)
        .map(|item| item.as_table_like().ok_or_else(|| table_error(destination)))
        .transpose()
}

fn toml_entries(
    destination: &Destination,
    document: &toml_edit::DocumentMut,
) -> Result<Option<Vec<Entry>>> {
    if destination.shape != Shape::List {
        return Err(Error::invalid(
            "Directory-access maps are supported only in JSON configuration",
        ));
    }
    let Some(table) = toml_table(destination, document)? else {
        return Ok(None);
    };
    let Some(item) = table.get(destination.key) else {
        return Ok(None);
    };
    item.as_array()
        .ok_or_else(|| malformed(destination))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(|key| Entry::allowed(key.to_owned()))
                .ok_or_else(|| malformed(destination))
        })
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

fn toml_write(
    destination: &Destination,
    document: &toml_edit::DocumentMut,
    value: &Value,
) -> Result<String> {
    use toml_edit::{Array, Item, Table};
    let [name] = destination.table else {
        return Err(Error::invalid(
            "Nested directory-access tables are supported only in JSON configuration",
        ));
    };
    let mut document = document.clone();
    if document.get(name).is_none() {
        document[*name] = Item::Table(Table::new());
    }
    let table = document[*name]
        .as_table_like_mut()
        .ok_or_else(|| table_error(destination))?;
    let items = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    // Rebuild an existing array in place, keeping its decoration.
    if let Some(array) = table.get_mut(destination.key).and_then(Item::as_array_mut) {
        array.clear();
        for item in items {
            array.push(item);
        }
    } else {
        let mut array = Array::new();
        for item in items {
            array.push(item);
        }
        table.insert(destination.key, toml_edit::value(array));
    }
    Ok(document.to_string())
}

#[cfg(all(test, unix))]
mod tests;
