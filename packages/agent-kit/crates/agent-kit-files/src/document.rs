//! Configuration entry edits and shared validation across host formats.
mod json;
#[cfg(test)]
mod tests;
mod toml;
mod yaml;

pub use json::list_item;
pub use json::{parse_json_object, parse_json_value};

use crate::{Error, Format, Result};
use serde_json::Value;
use std::rc::Rc;

/// Recovery guidance for a configuration document that contains Git markers.
pub const GIT_CONFLICT_MESSAGE: &str =
    "Unresolved Git conflict markers. Resolve the conflict and retry.";

/// The one-based opening line of the first complete Git conflict block.
/// Checks column-zero markers of equal width, including diff3 and zdiff3
/// blocks. Callers pass their already-read, bounded document after parsing
/// fails. The result contains no branch names or document values.
#[must_use]
pub fn git_conflict_line(text: &str) -> Option<usize> {
    let marker = |line: &str, prefix| {
        let rest = line.trim_start_matches(prefix);
        let width = line.len() - rest.len();
        (width > 0 && (rest.is_empty() || rest.starts_with(' '))).then_some(width)
    };
    let mut opening = None;
    let mut separated = false;
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        if let Some(width) = marker(line, '<') {
            opening = Some((index + 1, width));
            separated = false;
        } else if let Some((start, width)) = opening {
            if line.len() == width && line.bytes().all(|byte| byte == b'=') {
                separated = true;
            } else if separated && marker(line, '>') == Some(width) {
                return Some(start);
            }
        }
    }
    None
}

pub struct Prepared {
    /// Shared with the command's file snapshot rather than copied.
    source: Rc<str>,
    parsed: Parsed,
}

#[cfg(feature = "edit-counts")]
thread_local! {
    static EDITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn count_edit() {
    #[cfg(feature = "edit-counts")]
    EDITS.with(|edits| edits.set(edits.get() + 1));
}

/// Complete edited documents produced on this thread, for work-count regressions.
#[cfg(feature = "edit-counts")]
#[must_use]
pub fn edits() -> usize {
    EDITS.with(std::cell::Cell::get)
}

enum Parsed {
    Json(json::Node),
    Toml(toml_edit::DocumentMut),
    Yaml(Value),
}

impl Prepared {
    /// # Errors
    /// Rejects invalid configuration for the selected format.
    pub fn parse(source: impl Into<Rc<str>>, format: Format) -> Result<Self> {
        let source = source.into();
        let parsed = match format {
            Format::Json | Format::Jsonc => {
                Parsed::Json(json::parse(&source, format == Format::Json)?)
            }
            Format::Toml => Parsed::Toml(
                source
                    .parse()
                    .map_err(|_| Error::invalid("Invalid TOML configuration"))?,
            ),
            Format::Yaml => Parsed::Yaml(
                serde_saphyr::from_str(&source)
                    .map_err(|_| Error::invalid("Invalid YAML configuration"))?,
            ),
        };
        Ok(Self { source, parsed })
    }

    /// # Errors
    /// Rejects ambiguous entries and values the selected format cannot represent.
    pub fn edit(
        &self,
        key: &str,
        name: &str,
        desired: Option<&Value>,
    ) -> Result<(Option<Value>, String)> {
        self.edit_path(&[key], name, desired)
    }

    /// The current named entry, with the same validation as [`Self::edit`] but
    /// without producing an edited document.
    ///
    /// # Errors
    /// Rejects an invalid collection or an ambiguous entry.
    pub fn entry(&self, key: &str, name: &str) -> Result<Option<Value>> {
        match &self.parsed {
            Parsed::Json(root) => json::entry(root, key, name),
            Parsed::Toml(document) => toml::entry(document, key, name),
            Parsed::Yaml(root) => yaml::entry(root, key, name),
        }
    }

    /// Read and validate the current `permissions.allow` rules.
    ///
    /// # Errors
    /// Rejects non-JSON documents and malformed permission lists.
    pub fn allowed(&self) -> Result<Vec<String>> {
        let Parsed::Json(root) = &self.parsed else {
            return Err(Error::invalid(
                "Permission rules require JSON configuration",
            ));
        };
        json::permission_rules(root, "allow")
    }

    /// # Errors
    /// Rejects invalid permission settings or unsupported formats.
    pub fn plan_allow_list(
        &self,
        remove: &[String],
        add: &[String],
    ) -> Result<(Vec<String>, Option<Vec<String>>)> {
        let current = self.allowed()?;
        let updated = updated_permission_rules(&current, remove, add);
        Ok((current, updated))
    }

    /// Render changed settings fields together against the original ranges.
    ///
    /// # Errors
    /// Rejects invalid settings or edits that cannot preserve the document structure.
    pub fn edit_settings(
        &self,
        rules: Option<(&str, &[String])>,
        hooks: Option<(&str, &[Value])>,
    ) -> Result<String> {
        count_edit();
        let Parsed::Json(root) = &self.parsed else {
            return Err(Error::invalid("Claude settings require JSON configuration"));
        };
        json::edit_settings(&self.source, root, rules, hooks)
    }

    /// # Errors
    /// Rejects invalid paths, ambiguous entries and unsupported values.
    pub fn edit_path(
        &self,
        path: &[&str],
        name: &str,
        desired: Option<&Value>,
    ) -> Result<(Option<Value>, String)> {
        count_edit();
        match (&self.parsed, path) {
            (Parsed::Json(root), _) => json::edit(&self.source, root, path, name, desired),
            (Parsed::Toml(document), [key]) => {
                toml::edit(&self.source, document, key, name, desired)
            }
            (Parsed::Yaml(root), [key]) => yaml::edit(&self.source, root, key, name, desired),
            _ => Err(Error::invalid(
                "Nested entry paths are supported only in JSON configuration",
            )),
        }
    }

    fn permission_list(
        &self,
        decision: &str,
        remove: &[String],
        add: &[String],
    ) -> Result<(Vec<String>, String)> {
        let Parsed::Json(root) = &self.parsed else {
            return Err(Error::invalid(
                "Permission rules require JSON configuration",
            ));
        };
        let current = json::permission_rules(root, decision)?;
        let updated = updated_permission_rules(&current, remove, add);
        let edited = self.edit_settings(updated.as_deref().map(|rules| (decision, rules)), None)?;
        Ok((current, edited))
    }

    /// The groups under `hooks.<event>`: JSON hook files, or Codex's inline
    /// TOML `[[hooks.<event>]]` tables, which are read but never edited.
    ///
    /// # Errors
    /// Rejects malformed hook settings or unsupported document formats.
    pub fn hook_groups(&self, event: &str) -> Result<Vec<Value>> {
        match &self.parsed {
            Parsed::Json(root) => json::hook_groups(root, event),
            Parsed::Toml(document) => toml::hook_groups(document, event),
            Parsed::Yaml(_) => Err(Error::invalid("Hooks require JSON configuration")),
        }
    }
}

/// Replace or remove one named entry, returning its previous value and edited text.
///
/// # Errors
/// Returns an error for malformed or ambiguous configuration or unsupported values.
pub fn edit(
    source: &str,
    format: Format,
    key: &str,
    name: &str,
    desired: Option<&Value>,
) -> Result<(Option<Value>, String)> {
    Prepared::parse(source, format)?.edit(key, name, desired)
}

/// Edit `name` in the object at `path` (one key per level), creating missing
/// levels only when writing. Other bytes, including comments, are kept.
///
/// # Errors
/// Returns an error for malformed or ambiguous configuration, unsupported values,
/// or nested paths in formats other than JSON/JSONC.
pub fn edit_path(
    source: &str,
    format: Format,
    path: &[&str],
    name: &str,
    desired: Option<&Value>,
) -> Result<(Option<Value>, String)> {
    Prepared::parse(source, format)?.edit_path(path, name, desired)
}

/// Add or remove `group` in the hook list `hooks.<event>` of a JSON settings
/// document, keeping every other byte. Groups match by value. Returns whether
/// the group was present and the edited document.
///
/// # Errors
/// Returns an error for malformed or ambiguous JSON, a non-object root or hooks
/// member, or a selected event that is not a list.
pub fn hook_group(
    source: &str,
    event: &str,
    group: &Value,
    present: bool,
) -> Result<(bool, String)> {
    let document = Prepared::parse(source, Format::Json)?;
    let mut groups = document.hook_groups(event)?;
    let was = groups.contains(group);
    if was == present {
        return Ok((was, source.into()));
    }
    if present {
        groups.push(group.clone());
    } else {
        groups.retain(|value| value != group);
    }
    let edited = document.edit_settings(None, Some((event, &groups)))?;
    Ok((was, edited))
}

/// Edit the string list at `permissions.allow`, keeping every other byte.
/// Returns the current list and the document after removing `remove` and
/// appending the missing entries of `add`.
///
/// # Errors
/// Returns an error for malformed or ambiguous JSON, a non-object root or
/// permissions member, or an allow list containing non-string values.
pub fn allow_list(
    source: &str,
    remove: &[String],
    add: &[String],
) -> Result<(Vec<String>, String)> {
    permission_list(source, "allow", remove, add)
}

/// Read or edit an exact Claude Code permission list. Unrelated rules and
/// settings are preserved.
///
/// # Errors
/// Returns an error for malformed JSON, unsupported decisions, or a selected
/// permission list that is not a string list.
pub fn permission_list(
    source: &str,
    decision: &str,
    remove: &[String],
    add: &[String],
) -> Result<(Vec<String>, String)> {
    validate_permission_decision(decision)?;
    Prepared::parse(source, Format::Json)?.permission_list(decision, remove, add)
}

/// Read Claude Code permission lists from one strict JSON document.
/// Returns the requested decisions in order, with empty lists for absent fields.
///
/// # Errors
/// Returns an error for malformed JSON, unsupported decisions, or a selected
/// permission list that is not a list of strings.
pub fn read_permission_lists<'a>(
    source: &str,
    decisions: &[&'a str],
) -> Result<Vec<(&'a str, Vec<String>)>> {
    let root = json::parse(source, true)?;
    decisions
        .iter()
        .map(|&decision| {
            validate_permission_decision(decision)?;
            Ok((decision, json::permission_rules(&root, decision)?))
        })
        .collect()
}

fn validate_permission_decision(decision: &str) -> Result<()> {
    if matches!(decision, "deny" | "ask" | "allow") {
        Ok(())
    } else {
        Err(Error::invalid("Unknown permission list"))
    }
}

fn updated_permission_rules(
    current: &[String],
    remove: &[String],
    add: &[String],
) -> Option<Vec<String>> {
    let mut after: Vec<String> = current
        .iter()
        .filter(|rule| !remove.contains(rule))
        .cloned()
        .collect();
    for rule in add {
        if !after.contains(rule) {
            after.push(rule.clone());
        }
    }
    (after != current).then_some(after)
}
