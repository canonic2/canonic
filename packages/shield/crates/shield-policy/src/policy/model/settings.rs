//! Pack setting declarations, typed values, setup wording and `when` activation tests.
pub mod executables;
pub(crate) mod order;

use crate::policy::{
    Error,
    rules::{patterns, selectors},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_SETTINGS: usize = 64;
const MAX_TESTS: usize = 16;
const MAX_MEMBERS: usize = 256;

/// Value type of a pack setting.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Choice,
    String,
    List,
    Boolean,
    Path,
}

/// Layer setup suggests for a value.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Layer {
    Project,
    Local,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Within {
    Project,
    Anywhere,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Suggestion {
    pub file: String,
    pub value: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Items {
    #[serde(rename = "type")]
    kind: Kind,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    values: Option<Vec<String>>,
    #[serde(
        default,
        rename = "match",
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    matcher: Option<Value>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    max_length: Option<usize>,
}

/// A typed setting declared by a pack and bound by each project selection.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    #[serde(rename = "type")]
    pub kind: Kind,
    pub description: String,
    /// A short heading that gathers related settings in setup and inspection.
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub group: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub default: Option<Value>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    required: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    layer: Option<Layer>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub suggest: Option<Vec<Suggestion>>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub discover: Option<Vec<executables::Candidate>>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) values: Option<Vec<String>>,
    #[serde(
        default,
        rename = "match",
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    matcher: Option<Value>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    max_length: Option<usize>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    items: Option<Items>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    min_items: Option<usize>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    max_items: Option<usize>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    within: Option<Within>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub setup: Option<Setup>,
}

/// Pack-authored wording for a setting's setup question.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub question: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub unset: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub value: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub placeholder: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub ask_when: Option<Vec<Test>>,
}

#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Validate a pack's declarations, including defaults and suggestions.
pub(crate) fn validate(declarations: &BTreeMap<String, Declaration>) -> Result<(), Error> {
    if declarations.len() > MAX_SETTINGS {
        return Err(Error::Limit);
    }
    for (name, declaration) in declarations {
        if !valid_name(name) {
            return Err(Error::Contract("invalid setting name"));
        }
        declaration.validate()?;
        if let Some(setup) = &declaration.setup {
            setup.validate(name, declaration, declarations)?;
        }
    }
    Ok(())
}

/// Require `ask_when` tests to name only settings declared before their own,
/// in the pack's source `order`, so answers never depend on later questions.
pub(crate) fn validate_order(
    declarations: &BTreeMap<String, Declaration>,
    order: &[String],
) -> Result<(), Error> {
    for (position, name) in order.iter().enumerate() {
        let tests = declarations
            .get(name)
            .and_then(|d| d.setup.as_ref())
            .and_then(|s| s.ask_when.as_deref())
            .unwrap_or_default();
        if tests
            .iter()
            .any(|test| !order[..position].iter().any(|n| n == test.setting()))
        {
            return Err(Error::Contract(
                "ask_when tests only settings declared earlier",
            ));
        }
    }
    Ok(())
}

impl Setup {
    fn validate(
        &self,
        name: &str,
        declaration: &Declaration,
        declarations: &BTreeMap<String, Declaration>,
    ) -> Result<(), Error> {
        for (text, max) in [
            (&self.question, 256),
            (&self.unset, 64),
            (&self.value, 64),
            (&self.placeholder, 128),
        ] {
            if text
                .as_ref()
                .is_some_and(|t| t.trim().is_empty() || t.len() > max || t.contains('\0'))
            {
                return Err(Error::Contract("invalid setting setup text"));
            }
        }
        if (self.value.is_some() || self.placeholder.is_some()) && !declaration.typed() {
            return Err(Error::Contract(
                "setup value and placeholder apply to typed settings",
            ));
        }
        if self.unset.is_some() && declaration.required() {
            return Err(Error::Contract("required settings cannot be left unset"));
        }
        if let Some(placeholder) = &self.placeholder
            && crate::evidence::redact(&mut json!(placeholder))
        {
            return Err(Error::Contract(
                "setting placeholders cannot contain credentials",
            ));
        }
        if let Some(tests) = &self.ask_when {
            if declaration.required() {
                return Err(Error::Contract(
                    "ask_when needs an optional setting or a default",
                ));
            }
            if tests.iter().any(|test| test.setting() == name) {
                return Err(Error::Contract("ask_when cannot test its own setting"));
            }
            validate_tests(tests, declarations)?;
        }
        Ok(())
    }
}

impl Declaration {
    /// Whether activation refuses while the setting has no value.
    #[must_use]
    pub fn required(&self) -> bool {
        self.required == Some(true) && self.default.is_none()
    }

    /// Whether setup answers it by typing: strings, paths and free-text lists.
    #[must_use]
    pub fn typed(&self) -> bool {
        match self.kind {
            Kind::String | Kind::Path => true,
            Kind::List => self.items.as_ref().is_some_and(|i| i.kind == Kind::String),
            Kind::Choice | Kind::Boolean => false,
        }
    }

    /// The layer setup suggests, project unless declared local.
    #[must_use]
    pub fn layer(&self) -> Layer {
        self.layer.unwrap_or(Layer::Project)
    }

    /// Lists of discovered or explicitly configured absolute executable paths.
    #[must_use]
    pub fn executable_paths(&self) -> bool {
        self.kind == Kind::List && self.discover.is_some()
    }

    fn validate(&self) -> Result<(), Error> {
        if let Some(candidates) = &self.discover {
            if !matches!(self.kind, Kind::String | Kind::List)
                || self.layer() != Layer::Local
                || candidates.is_empty()
                || candidates.len() > 16
            {
                return Err(Error::Contract(
                    "executable discovery requires 1-16 candidates on a local string or executable path list",
                ));
            }
            if self.executable_paths()
                && (self
                    .items
                    .as_ref()
                    .is_none_or(|items| items.kind != Kind::String)
                    || self.default.is_some()
                    || self.suggest.is_some())
            {
                return Err(Error::Contract(
                    "executable path lists require string items and cannot declare defaults or file suggestions",
                ));
            }
            for candidate in candidates {
                if matches!(candidate, executables::Candidate::PathSearch { .. })
                    && !self.executable_paths()
                {
                    return Err(Error::Contract(
                        "PATH discovery requires an executable path list",
                    ));
                }
                candidate.validate()?;
            }
        }
        if self.description.trim().is_empty() || self.description.len() > 512 {
            return Err(Error::Contract("invalid setting description"));
        }
        if self
            .group
            .as_ref()
            .is_some_and(|g| g.trim().is_empty() || g.len() > 64 || g.contains(['\0', '\n']))
        {
            return Err(Error::Contract("invalid setting group"));
        }
        let only = |present: bool, kind: bool| {
            if present && !kind {
                Err(Error::Contract("setting field does not apply to its type"))
            } else {
                Ok(())
            }
        };
        only(self.values.is_some(), self.kind == Kind::Choice)?;
        only(
            self.matcher.is_some() || self.max_length.is_some(),
            self.kind == Kind::String,
        )?;
        only(
            self.items.is_some() || self.min_items.is_some() || self.max_items.is_some(),
            self.kind == Kind::List,
        )?;
        only(self.within.is_some(), self.kind == Kind::Path)?;
        match self.kind {
            Kind::Choice => members(self.values.as_ref())?,
            Kind::String => text_constraints(self.matcher.as_ref(), self.max_length)?,
            Kind::List => {
                let items = self
                    .items
                    .as_ref()
                    .ok_or(Error::Contract("list settings declare items"))?;
                match items.kind {
                    Kind::Choice if items.matcher.is_none() && items.max_length.is_none() => {
                        members(items.values.as_ref())?;
                    }
                    Kind::String if items.values.is_none() => {
                        text_constraints(items.matcher.as_ref(), items.max_length)?;
                    }
                    _ => return Err(Error::Contract("list items are choice or string")),
                }
                let (min, max) = self.bounds();
                if !(1..=MAX_MEMBERS).contains(&min)
                    || !(1..=MAX_MEMBERS).contains(&max)
                    || min > max
                {
                    return Err(Error::Contract("invalid list bounds"));
                }
            }
            Kind::Boolean | Kind::Path => {}
        }
        if let Some(default) = &self.default {
            self.check(default)?;
        }
        let suggestions = self.suggest.as_deref().unwrap_or_default();
        if suggestions.len() > 16 {
            return Err(Error::Limit);
        }
        for suggestion in suggestions {
            relative_path(&suggestion.file)?;
            self.check(&suggestion.value)?;
        }
        Ok(())
    }

    /// The most items a value may hold: a list's `max_items`, otherwise one.
    #[must_use]
    pub fn max_items(&self) -> usize {
        if self.kind == Kind::List {
            self.bounds().1
        } else {
            1
        }
    }

    fn bounds(&self) -> (usize, usize) {
        (
            self.min_items.unwrap_or(1),
            self.max_items.unwrap_or(MAX_MEMBERS),
        )
    }

    /// Validate one bound value against the declared type and constraints.
    ///
    /// Values name things; recognized credentials are refused, never stored.
    ///
    /// # Errors
    /// Returns an error when the value violates its declaration.
    pub fn check(&self, value: &Value) -> Result<(), Error> {
        match self.kind {
            Kind::Choice => choice(self.values.as_deref().unwrap_or_default(), value)?,
            Kind::String => string(value, self.matcher.as_ref(), self.max_length)?,
            Kind::Boolean => {
                if !value.is_boolean() {
                    return Err(Error::Contract("setting value has the wrong type"));
                }
            }
            Kind::Path => {
                let path = value
                    .as_str()
                    .ok_or(Error::Contract("setting value has the wrong type"))?;
                if path.len() > 4096 {
                    return Err(Error::Contract("setting value is too long"));
                }
                if std::path::Path::new(path).is_absolute() {
                    if self.within != Some(Within::Anywhere) {
                        return Err(Error::Contract("path setting must stay in the project"));
                    }
                    normalized(absolute_body(path))?;
                } else {
                    if !project_relative(path) {
                        return Err(Error::Contract("path setting must stay in the project"));
                    }
                    normalized(path)?;
                }
            }
            Kind::List => {
                let value = self.normalize(value);
                let items = value
                    .as_array()
                    .ok_or(Error::Contract("setting value has the wrong type"))?;
                let (min, max) = self.bounds();
                if items.len() < min || items.len() > max {
                    return Err(Error::Contract("list value is outside its bounds"));
                }
                let mut seen = BTreeSet::new();
                for item in items {
                    self.check_list_item(item)?;
                    if !seen.insert(item.as_str()) {
                        return Err(Error::Contract("list value has duplicate items"));
                    }
                }
            }
        }
        if crate::evidence::redact(&mut value.clone()) {
            return Err(Error::Contract("setting values cannot contain credentials"));
        }
        Ok(())
    }

    ///
    /// # Errors
    /// Returns an error when the value violates the declared item constraints.
    pub fn check_list_item(&self, item: &Value) -> Result<(), Error> {
        let declared = self.items.as_ref().ok_or(Error::Syntax)?;
        if declared.kind == Kind::Choice {
            return choice(declared.values.as_deref().unwrap_or_default(), item);
        }
        string(item, declared.matcher.as_ref(), declared.max_length)?;
        if self.executable_paths()
            && !item.as_str().is_some_and(|path| {
                !path.contains(['\r', '\n']) && std::path::Path::new(path).is_absolute()
            })
        {
            return Err(Error::Contract("executable paths must be absolute"));
        }
        Ok(())
    }

    /// The value in its declared shape: a list item written alone, such as a
    /// binding made before the setting became a list, is a one-item list.
    #[must_use]
    pub fn normalize(&self, value: &Value) -> Value {
        match (self.kind, value) {
            (Kind::List, Value::String(_)) => json!([value]),
            _ => value.clone(),
        }
    }

    /// Selector denoted by a value, or None for booleans.
    pub(crate) fn selector(&self, value: &Value) -> Option<Value> {
        match self.kind {
            Kind::Choice | Kind::String => Some(value.clone()),
            Kind::List => Some(json!({"one_of": value})),
            Kind::Path => value.as_str().map(|path| {
                if std::path::Path::new(path).is_absolute() {
                    json!({"root":"absolute","path":path})
                } else {
                    json!({"root":"project","path":path})
                }
            }),
            Kind::Boolean => None,
        }
    }

    /// Parse operator text into a checked value: `true`/`false` for booleans; a
    /// JSON array, or comma-separated items, for lists; text otherwise.
    ///
    /// # Errors
    /// Returns an error when the text does not parse as the declared type.
    pub fn parse(&self, text: &str) -> Result<Value, Error> {
        let value = match self.kind {
            Kind::Boolean => match text {
                "true" => json!(true),
                "false" => json!(false),
                _ => return Err(Error::Contract("boolean values are true or false")),
            },
            Kind::List if text.trim_start().starts_with('[') => {
                serde_json::from_str(text).map_err(|_| Error::Contract("invalid JSON list"))?
            }
            Kind::List => json!(
                text.split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .collect::<Vec<_>>()
            ),
            Kind::Choice | Kind::String | Kind::Path => json!(text),
        };
        self.check(&value)?;
        Ok(value)
    }

    /// Choice values, or a list's choice items, for setup prompts.
    #[must_use]
    pub fn choices(&self) -> Option<&[String]> {
        match self.kind {
            Kind::Choice => self.values.as_deref(),
            Kind::List => self.items.as_ref().and_then(|i| i.values.as_deref()),
            _ => None,
        }
    }

    /// Pattern capabilities that the declared constraints use.
    pub(crate) fn capabilities(&self, result: &mut BTreeSet<String>) {
        let item = self.items.as_ref().and_then(|i| i.matcher.as_ref());
        for selector in self.matcher.iter().chain(item) {
            let inner = selector.get("not");
            if inner.is_some() {
                result.insert(crate::policy::rules::NEGATED_SELECTORS.into());
            }
            if inner.unwrap_or(selector).get("ignore_case").is_some() {
                result.insert(crate::policy::rules::IGNORE_CASE_SELECTORS.into());
            }
            for (kind, capability) in [("regex", "regex-v1"), ("glob", "glob-v1")] {
                if selector.get(kind).or_else(|| inner?.get(kind)).is_some() {
                    result.insert(capability.into());
                }
            }
        }
    }

    /// A representative value used to validate references before any binding.
    pub(crate) fn sample(&self) -> Value {
        if let Some(default) = &self.default {
            return default.clone();
        }
        match self.kind {
            Kind::Choice => json!(self.values.as_ref().and_then(|v| v.first())),
            Kind::String | Kind::Path => json!("sample"),
            Kind::List => {
                let items = self.items.as_ref();
                let item = items
                    .and_then(|i| i.values.as_ref())
                    .and_then(|v| v.first())
                    .map_or_else(|| json!("sample"), |v| json!(v));
                json!([item])
            }
            Kind::Boolean => json!(true),
        }
    }
}

/// Text form of a value for templates: lists join with ", ".
pub fn render(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn members(values: Option<&Vec<String>>) -> Result<(), Error> {
    let values = values.ok_or(Error::Contract("choice settings declare values"))?;
    if values.is_empty() || values.len() > MAX_MEMBERS {
        return Err(Error::Contract("choice values must contain 1-256 entries"));
    }
    let mut seen = BTreeSet::new();
    for value in values {
        selectors::literal(value, true)?;
        if value.len() > 1024 || !seen.insert(value) {
            return Err(Error::Contract(
                "choice values must be distinct and bounded",
            ));
        }
    }
    Ok(())
}

fn text_constraints(matcher: Option<&Value>, max_length: Option<usize>) -> Result<(), Error> {
    if max_length.is_some_and(|max| !(1..=1024).contains(&max)) {
        return Err(Error::Contract("invalid setting max_length"));
    }
    if let Some(selector) = matcher {
        selectors::text(selector, false)?;
        patterns::Store::default().collect(&json!({ "match": selector }), "argv")?;
    }
    Ok(())
}

fn choice(values: &[String], value: &Value) -> Result<(), Error> {
    if value
        .as_str()
        .is_some_and(|v| values.iter().any(|choice| choice == v))
    {
        Ok(())
    } else {
        Err(Error::Contract("setting value is not a declared choice"))
    }
}

fn string(value: &Value, matcher: Option<&Value>, max_length: Option<usize>) -> Result<(), Error> {
    let text = value
        .as_str()
        .ok_or(Error::Contract("setting value has the wrong type"))?;
    if text.is_empty() || text.contains('\0') || text.len() > max_length.unwrap_or(256) {
        return Err(Error::Contract("setting text is empty or too long"));
    }
    if let Some(selector) = matcher {
        let mut store = patterns::Store::default();
        store.collect(&json!({ "match": selector }), "argv")?;
        if !selectors::matches(selector, text, &store)? {
            return Err(Error::Contract("setting value does not satisfy its match"));
        }
    }
    Ok(())
}

fn normalized(path: &str) -> Result<(), Error> {
    if path.is_empty()
        || path.contains('\0')
        || path
            .split(|character| character == '/' || (cfg!(windows) && character == '\\'))
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(Error::Contract("path settings are normalized paths"));
    }
    Ok(())
}

fn absolute_body(path: &str) -> &str {
    #[cfg(windows)]
    let path = match std::path::Path::new(path).components().next() {
        Some(std::path::Component::Prefix(prefix)) => path
            .strip_prefix(prefix.as_os_str().to_str().unwrap_or_default())
            .unwrap_or(path),
        _ => path,
    };
    path.trim_start_matches(|character| character == '/' || (cfg!(windows) && character == '\\'))
}

fn project_relative(path: &str) -> bool {
    let path = std::path::Path::new(path);
    !path.has_root()
        && !path
            .components()
            .any(|component| matches!(component, std::path::Component::Prefix(_)))
}

fn relative_path(path: &str) -> Result<(), Error> {
    if path.len() > 4096 || !project_relative(path) {
        return Err(Error::Contract("suggestion files are project-relative"));
    }
    normalized(path)
}

#[cfg(all(test, windows))]
mod windows_paths {
    use super::*;

    #[test]
    fn windows_settings_reject_relative_escape_and_accept_native_absolute_paths() {
        let project: Declaration =
            serde_json::from_value(json!({"type":"path","description":"Acme input"})).unwrap();
        let anywhere: Declaration = serde_json::from_value(
            json!({"type":"path","description":"Acme input","within":"anywhere"}),
        )
        .unwrap();
        for path in [
            r"..\secret",
            r"src\..\secret",
            r"src\.\file",
            r"C:secret",
            r"\secret",
            r"C:\Acme\input",
            r"\\server\share\input",
        ] {
            assert!(project.check(&json!(path)).is_err(), "{path}");
            assert!(relative_path(path).is_err(), "{path}");
        }
        for path in [r"src\file", "src/file"] {
            assert!(project.check(&json!(path)).is_ok(), "{path}");
        }
        for path in [r"C:\Acme\input", r"\\server\share\input"] {
            assert!(anywhere.check(&json!(path)).is_ok(), "{path}");
        }
        assert!(anywhere.check(&json!(r"C:\Acme\..\secret")).is_err());
    }
}

/// One `when` test on a setting of the owning pack.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Test {
    setting: String,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    set: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    equals: Option<Value>,
    #[serde(
        default,
        rename = "in",
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    within: Option<Vec<Value>>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    not_in: Option<Vec<Value>>,
    #[serde(
        default,
        deserialize_with = "crate::policy::rules::present",
        skip_serializing_if = "Option::is_none"
    )]
    contains: Option<Value>,
}

/// Validate an entry's `when` tests against the pack's declarations.
pub(crate) fn validate_tests(
    tests: &[Test],
    declarations: &BTreeMap<String, Declaration>,
) -> Result<(), Error> {
    if tests.is_empty() || tests.len() > MAX_TESTS {
        return Err(Error::Contract("when requires 1-16 tests"));
    }
    for test in tests {
        let declaration = declarations
            .get(&test.setting)
            .ok_or(Error::Contract("when names an undeclared setting"))?;
        let operators = [
            test.set.is_some(),
            test.equals.is_some(),
            test.within.is_some(),
            test.not_in.is_some(),
            test.contains.is_some(),
        ];
        if operators.iter().filter(|present| **present).count() != 1 {
            return Err(Error::Contract("each when test has exactly one operator"));
        }
        if let Some(value) = &test.equals {
            // A binding may write one list item alone, but `equals` compares
            // the whole list: a lone item would never match and silently
            // disable what the test guards.
            if declaration.kind == Kind::List && !value.is_array() {
                return Err(Error::Contract("equals on a list setting takes a list"));
            }
            declaration.check(value)?;
        }
        for values in [&test.within, &test.not_in].into_iter().flatten() {
            if !matches!(declaration.kind, Kind::Choice | Kind::String) {
                return Err(Error::Contract(
                    "in and not_in test choice or string values",
                ));
            }
            if values.is_empty() || values.len() > MAX_MEMBERS {
                return Err(Error::Contract("in and not_in list 1-256 values"));
            }
            for value in values {
                declaration.check(value)?;
            }
        }
        if let Some(item) = &test.contains {
            if declaration.kind != Kind::List {
                return Err(Error::Contract("contains tests list settings"));
            }
            declaration.check(&json!([item]))?;
        }
    }
    Ok(())
}

impl Test {
    /// Whether this test holds for the resolved value; unset fails all but `set: false`.
    #[must_use]
    pub fn holds(&self, value: Option<&Value>) -> bool {
        if let Some(set) = self.set {
            return value.is_some() == set;
        }
        let Some(value) = value else {
            return false;
        };
        if let Some(expected) = &self.equals {
            return expected == value;
        }
        if let Some(values) = &self.within {
            return values.contains(value);
        }
        if let Some(values) = &self.not_in {
            return !values.contains(value);
        }
        if let Some(item) = &self.contains {
            // Resolution stores every list value as an array.
            return value.as_array().is_some_and(|items| items.contains(item));
        }
        false
    }

    #[must_use]
    pub fn setting(&self) -> &str {
        &self.setting
    }
}

/// Source features a substitution used, for the capability inventory.
#[derive(Clone, Copy, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent capability flags that are OR-ed across substitutions"
)]
pub(crate) struct Usage {
    /// A `split` component projection (`setting-parts-v1`).
    pub(crate) parts: bool,
    /// A `prefix` assembled from literal and setting parts (`setting-prefixes-v1`).
    pub(crate) prefixes: bool,
    /// An `exact` text assembled from literal and setting parts (`setting-exact-parts-v1`).
    pub(crate) exact_parts: bool,
    /// A `regex` assembled from fragments and escaped setting values (`setting-regex-parts-v1`).
    pub(crate) regex_parts: bool,
    /// A `requires_any` branch repeated per list item (`setting-list-branches-v1`).
    pub(crate) list_branches: bool,
}

impl std::ops::BitOrAssign for Usage {
    fn bitor_assign(&mut self, other: Self) {
        self.parts |= other.parts;
        self.prefixes |= other.prefixes;
        self.exact_parts |= other.exact_parts;
        self.regex_parts |= other.regex_parts;
        self.list_branches |= other.list_branches;
    }
}

/// Message for a projection of a list outside a `requires_any` branch.
const LIST_PROJECTION: &str = "split, prefix and exact parts take a string or choice setting, or a list setting inside a precondition's requires_any branch";

const MAX_PREFIX_PARTS: usize = 16;

/// The mutable part list of a joined text selector, with its kind.
fn joined_parts(value: &mut Value) -> Option<(&'static str, &mut Vec<Value>)> {
    let (kind, _) = joined_operand(value)?;
    Some((kind, value.get_mut(kind)?.as_array_mut()?))
}

/// A reference is one atom even beside a quantifier. Disable extended mode
/// within it so spaces in the setting remain significant.
fn regex_atom(selector: &Value) -> Result<String, Error> {
    let items = selector
        .get("one_of")
        .and_then(Value::as_array)
        .map_or_else(|| std::slice::from_ref(selector), Vec::as_slice);
    let alternatives = items
        .iter()
        .map(|item| item.as_str().map(regex_syntax::escape))
        .collect::<Option<Vec<_>>>()
        .ok_or(Error::Contract(
            "regex parts need text settings or lists of text",
        ))?;
    Ok(format!("(?-x:{})", alternatives.join("|")))
}

/// Join selector parts before ordinary pattern validation and compilation.
/// Unset references stay in place so the entry becomes inactive.
fn substitute_joined(
    value: &mut Value,
    domain: &str,
    resolve: &dyn Fn(&str) -> Result<Option<Value>, Error>,
    unset: &mut BTreeSet<String>,
    sample: bool,
) -> Result<Option<Usage>, Error> {
    let Some((kind, parts)) = joined_parts(value) else {
        return Ok(None);
    };
    let mut usage = Usage {
        prefixes: kind == "prefix",
        exact_parts: kind == "exact",
        regex_parts: kind == "regex",
        ..Usage::default()
    };
    if parts.is_empty() || parts.len() > MAX_PREFIX_PARTS {
        return Err(Error::Contract("joined selectors list 1-16 parts"));
    }
    if !parts.iter().any(|part| reference(part).is_some()) {
        return Err(Error::Contract("joined selectors need a setting reference"));
    }
    let mut pending = false;
    for part in parts.iter_mut() {
        if part.is_string() {
            continue;
        }
        let Some(name) = reference(part).map(str::to_owned) else {
            return Err(Error::Contract(
                "selector parts are text or setting references",
            ));
        };
        usage.parts |= substitute(part, domain, resolve, unset, sample)?.parts;
        if usage.regex_parts && !unset.contains(&name) {
            *part = Value::String(regex_atom(part)?);
        }
        if part.is_string() {
            continue;
        }
        if !unset.contains(&name) {
            return Err(Error::Contract(LIST_PROJECTION));
        }
        pending = true;
    }
    if pending {
        return Ok(Some(usage));
    }
    let joined: String = parts.iter().filter_map(Value::as_str).collect();
    selectors::literal(&joined, true)?;
    *value = json!({ kind: joined });
    if usage.regex_parts && sample {
        // Preparation compiles bound expressions; without this, a malformed one
        // would pass source validation while its settings are unset.
        patterns::Store::default().collect(value, "argv")?;
    }
    Ok(Some(usage))
}

/// Replace setting selectors, recording unset names and returning the source
/// features used. Unset selectors remain in place so the caller can treat the
/// whole entry as inactive. Sample resolution checks the projection's shape and
/// type without requiring representative text to split.
pub(crate) fn substitute(
    value: &mut Value,
    domain: &str,
    resolve: &dyn Fn(&str) -> Result<Option<Value>, Error>,
    unset: &mut BTreeSet<String>,
    sample: bool,
) -> Result<Usage, Error> {
    if optional_reference(value).is_some() {
        return Err(Error::Contract(
            "unset: any must be an option value's whole match",
        ));
    }
    if let Some(usage) = substitute_joined(value, domain, resolve, unset, sample)? {
        return Ok(usage);
    }
    if let Some(name) = reference(value) {
        let name = name.to_owned();
        let part = part(value)?;
        match resolve(&name)? {
            Some(selector) => {
                *value = if let Some((separator, index)) = &part {
                    let text = selector.as_str().ok_or(Error::Contract(LIST_PROJECTION))?;
                    let projected = if sample {
                        "sample"
                    } else {
                        text.split(separator.as_str())
                            .nth(*index)
                            .filter(|part| !part.is_empty())
                            .ok_or(Error::Contract("setting part is missing or empty"))?
                    };
                    json!(projected)
                } else {
                    selector
                }
            }
            None => {
                unset.insert(name);
            }
        }
        return Ok(Usage {
            parts: part.is_some(),
            ..Usage::default()
        });
    }
    let mut usage = Usage::default();
    match value {
        Value::Object(fields) => {
            for (key, child) in fields {
                if key == "graphql" {
                    for selector in crate::graphql::selectors_mut(child) {
                        usage |= substitute(selector, domain, resolve, unset, sample)?;
                    }
                } else if key == "environment" {
                    for selector in selectors::environment_selectors_mut(child) {
                        usage |= substitute(selector, domain, resolve, unset, sample)?;
                    }
                } else if FIELD_MAPS.contains(&key.as_str())
                    && let Some(predicates) = child.as_object_mut()
                {
                    for predicate in predicates.values_mut().filter(|p| !typed_literal(p)) {
                        usage |= substitute(predicate, domain, resolve, unset, sample)?;
                    }
                } else if !(["exact", "input", "context"].contains(&key.as_str())
                    || domain == "mcp" && key == "arguments")
                {
                    usage |= substitute(child, domain, resolve, unset, sample)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                usage |= substitute(item, domain, resolve, unset, sample)?;
            }
        }
        _ => {}
    }
    Ok(usage)
}

/// Names referenced through `{setting}` selectors, without changing the tree.
pub(crate) fn references(value: &Value, domain: &str, names: &mut BTreeSet<String>) {
    walk(value, domain, &mut |node| {
        let name = reference(node).or_else(|| optional_reference(node));
        names.extend(name.map(str::to_owned));
        // The walk skips `exact` operands, which are typed literals; joined
        // parts are read here so their references bind.
        let parts = joined_operand(node).map(|(_, parts)| parts);
        if let Some(parts) = parts {
            names.extend(parts.iter().filter_map(reference).map(str::to_owned));
        }
        name.is_some() || parts.is_some()
    });
}

/// A `prefix`, `exact` or `regex` text selector whose operand lists parts, with
/// its kind. A typed `exact` value, such as an MCP field's literal array, is
/// parts only when it references a setting.
fn joined_operand(node: &Value) -> Option<(&'static str, &Vec<Value>)> {
    let fields = node.as_object().filter(|fields| fields.len() == 1)?;
    for kind in ["prefix", "regex"] {
        if let Some(parts) = fields.get(kind).and_then(Value::as_array) {
            return Some((kind, parts));
        }
    }
    fields
        .get("exact")
        .and_then(Value::as_array)
        .filter(|parts| parts.iter().any(|part| reference(part).is_some()))
        .map(|parts| ("exact", parts))
}

/// Names a tree projects through a `split` or as a joined `prefix` or `exact`
/// part: the references that need one text value, so a list must bind per item.
pub(crate) fn projections(value: &Value, domain: &str, names: &mut BTreeSet<String>) {
    walk(value, domain, &mut |node| {
        if let Some(name) = reference(node) {
            if node.get("split").is_some() {
                names.insert(name.to_owned());
            }
            return true;
        }
        let Some((kind, parts)) = joined_operand(node) else {
            return false;
        };
        // A regex can match different list items at different positions
        // in one argument. Only explicit projections need per-item branches.
        names.extend(
            parts
                .iter()
                .filter(|part| kind != "regex" || part.get("split").is_some())
                .filter_map(reference)
                .map(str::to_owned),
        );
        true
    });
}

/// Visit every selector position of a predicate tree that may hold a setting
/// reference; `visit` returns true when it consumed the node.
fn walk(value: &Value, domain: &str, visit: &mut dyn FnMut(&Value) -> bool) {
    if visit(value) {
        return;
    }
    match value {
        Value::Object(fields) => {
            for (key, child) in fields {
                if key == "graphql" {
                    for selector in crate::graphql::selectors(child) {
                        walk(selector, domain, visit);
                    }
                } else if key == "environment" {
                    for selector in selectors::environment_selectors(child) {
                        walk(selector, domain, visit);
                    }
                } else if FIELD_MAPS.contains(&key.as_str())
                    && let Some(predicates) = child.as_object()
                {
                    for predicate in predicates.values().filter(|p| !typed_literal(p)) {
                        walk(predicate, domain, visit);
                    }
                } else if !(["exact", "input", "context"].contains(&key.as_str())
                    || domain == "mcp" && key == "arguments")
                {
                    walk(child, domain, visit);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                walk(item, domain, visit);
            }
        }
        _ => {}
    }
}

/// Keys whose maps hold MCP and web field predicates, keyed by JSON pointer.
const FIELD_MAPS: [&str; 3] = ["fields", "connection", "request_fields"];

/// A field predicate whose `exact` value, alone or under `not`, is a typed
/// JSON literal. Its arrays are compared as written, so `{setting: …}` inside one
/// must not be read as a joined `exact` part list.
fn typed_literal(predicate: &Value) -> bool {
    predicate.get("exact").is_some() || predicate.get("not").is_some()
}

fn reference(value: &Value) -> Option<&str> {
    let fields = value.as_object()?;
    if fields.len() == 1 || (fields.len() == 2 && fields.contains_key("split")) {
        fields.get("setting")?.as_str()
    } else {
        None
    }
}

/// A bounded literal projection, resolved once while preparing a pack binding.
fn part(value: &Value) -> Result<Option<(String, usize)>, Error> {
    let Some(split) = value.get("split") else {
        return Ok(None);
    };
    let fields = split
        .as_object()
        .ok_or(Error::Contract("split requires separator and index"))?;
    let separator = fields
        .get("separator")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 16 && !s.contains('\0'))
        .ok_or(Error::Contract(
            "split separator must contain 1-16 bytes without NUL",
        ))?;
    let index = fields
        .get("index")
        .and_then(Value::as_u64)
        .filter(|index| *index < 16)
        .ok_or(Error::Contract("split index must be 0-15"))?;
    if fields.len() != 2 {
        return Err(Error::Contract("split requires only separator and index"));
    }
    Ok(Some((
        separator.to_owned(),
        usize::try_from(index).map_err(|_| Error::Limit)?,
    )))
}

/// The setting named by `{setting: name, unset: ...}`, an option value match that
/// states what an unset setting means. Only `unset: any` is valid.
pub(crate) fn optional_reference(value: &Value) -> Option<&str> {
    let fields = value.as_object()?;
    if fields.len() == 2 && fields.contains_key("unset") {
        fields.get("setting")?.as_str()
    } else {
        None
    }
}
