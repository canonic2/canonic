//! Validate and compile accessibility queries once per search or polling loop.
use super::{canonical_role, summary};
use canonic_driver_kit_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Query {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<TextMatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<TextMatch>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextMatch {
    pub text: String,
    pub mode: String,
    #[serde(default)]
    pub case_sensitive: bool,
}

enum Matcher {
    Literal {
        needle: String,
        case_sensitive: bool,
        exact: bool,
    },
    Regex(regex::Regex),
}

impl TextMatch {
    fn prepare(&self) -> Result<Matcher> {
        if self.text.len() > 8192 {
            return Err(Error::invalid("Query text exceeds 8192 bytes"));
        }
        match self.mode.as_str() {
            "exact" | "substring" => Ok(Matcher::Literal {
                needle: if self.case_sensitive {
                    self.text.clone()
                } else {
                    self.text.to_lowercase()
                },
                case_sensitive: self.case_sensitive,
                exact: self.mode == "exact",
            }),
            "regex" => {
                if self.text.len() > 256 {
                    return Err(Error::invalid("Regex patterns have a 256-byte limit"));
                }
                regex::RegexBuilder::new(&self.text)
                    .case_insensitive(!self.case_sensitive)
                    .size_limit(262_144)
                    .dfa_size_limit(1_048_576)
                    .build()
                    .map(Matcher::Regex)
                    .map_err(|_| Error::invalid("Invalid or oversized regex pattern"))
            }
            _ => Err(Error::invalid(
                "Supported text modes are exact, substring and regex",
            )),
        }
    }

    /// # Errors
    /// Rejects unsupported text modes and invalid or oversized patterns.
    pub fn validate(&self) -> Result<()> {
        self.prepare().map(drop)
    }

    /// Match an observed prefix. A missing suffix may make the result unknown.
    ///
    /// # Errors
    /// Rejects unsupported text modes and invalid or oversized patterns.
    pub fn matches_observed(&self, value: &str, truncated: bool) -> Result<Option<bool>> {
        Ok(self.prepare()?.observed(value, truncated))
    }
}

impl Matcher {
    fn observed(&self, value: &str, truncated: bool) -> Option<bool> {
        match self {
            Self::Regex(regex) => (!truncated).then(|| regex.is_match(value)),
            Self::Literal {
                needle,
                case_sensitive,
                exact,
            } => {
                let value = if *case_sensitive {
                    Cow::Borrowed(value)
                } else {
                    Cow::Owned(value.to_lowercase())
                };
                if *exact {
                    if truncated {
                        return (needle.chars().count() <= value.chars().count()).then_some(false);
                    }
                    Some(value.as_ref() == needle.as_str())
                } else {
                    let found = value.contains(needle);
                    (found || !truncated).then_some(found)
                }
            }
        }
    }
}

/// A validated query with reusable literal and regular expression matchers.
pub struct PreparedQuery {
    identifier: Option<String>,
    role: Option<String>,
    label: Option<Matcher>,
    value: Option<Matcher>,
}

impl Query {
    /// Prepare once when checking many nodes or successive observations.
    ///
    /// # Errors
    /// Rejects a missing criterion, empty identity or invalid matcher.
    pub fn prepare(&self) -> Result<PreparedQuery> {
        if self.identifier.is_none()
            && self.role.is_none()
            && self.label.is_none()
            && self.value.is_none()
        {
            return Err(Error::invalid("Provide at least one element criterion"));
        }
        if self.identifier.as_deref() == Some("") || self.role.as_deref() == Some("") {
            return Err(Error::invalid(
                "Element identifier and role must be nonempty",
            ));
        }
        Ok(PreparedQuery {
            identifier: self.identifier.clone(),
            role: self.role.clone(),
            label: self.label.as_ref().map(TextMatch::prepare).transpose()?,
            value: self.value.as_ref().map(TextMatch::prepare).transpose()?,
        })
    }

    /// # Errors
    /// Rejects invalid queries before any observation.
    pub fn validate(&self) -> Result<()> {
        self.prepare().map(drop)
    }

    /// # Errors
    /// Rejects invalid queries. Only a definite match returns true.
    pub fn matches_node(&self, node: &Value) -> Result<bool> {
        Ok(self.prepare()?.matches_node(node))
    }

    /// # Errors
    /// Rejects invalid queries and limits outside `1..=200`.
    pub fn find(&self, root: &Value, limit: usize) -> Result<Value> {
        self.prepare()?.find(root, limit)
    }

    pub(crate) fn find_matches(&self, root: &Value, limit: usize) -> Result<(Vec<Value>, bool)> {
        self.prepare()?.find_matches(root, limit)
    }
}

impl PreparedQuery {
    /// True only when the available evidence proves a match.
    #[must_use]
    pub fn matches_node(&self, node: &Value) -> bool {
        self.observed(node) == Some(true)
    }

    /// Returns `None` when a truncated property could change the decision.
    #[must_use]
    pub fn observed(&self, node: &Value) -> Option<bool> {
        let text = |field: &str| node[field].as_str().unwrap_or_default();
        if let Some(role) = &self.role
            && canonical_role(text("role")) != canonical_role(role)
            && text("nativeRole") != role
            && text("nativeRole").strip_prefix("AX") != Some(role)
            && text("role").strip_prefix("AX") != Some(role)
        {
            return Some(false);
        }
        let identifier = self.identifier.as_ref().map_or(Some(true), |id| {
            let prefix = text("identifier");
            if node["identifierTruncated"] == true {
                (!id.starts_with(prefix) || id == prefix).then_some(false)
            } else {
                Some(prefix == id)
            }
        });
        if identifier == Some(false) {
            return Some(false);
        }
        let label = self.label.as_ref().map_or(Some(true), |matcher| {
            matcher.observed(text("label"), node["labelTruncated"] == true)
        });
        let value = self.value.as_ref().map_or(Some(true), |matcher| {
            if node["secure"] == true {
                Some(false)
            } else {
                matcher.observed(text("value"), node["valueTruncated"] == true)
            }
        });
        if label == Some(false) || value == Some(false) {
            Some(false)
        } else {
            identifier.and(label).and(value)
        }
    }

    /// # Errors
    /// Rejects invalid node data and limits outside `1..=200`.
    pub fn find(&self, root: &Value, limit: usize) -> Result<Value> {
        let (matches, truncated) = self.find_matches(root, limit)?;
        Ok(json!({"matches":matches,"truncated":truncated}))
    }

    pub(crate) fn find_matches(&self, root: &Value, limit: usize) -> Result<(Vec<Value>, bool)> {
        if !(1..=200).contains(&limit) {
            return Err(Error::invalid("Provide a query criterion and limit 1..200"));
        }
        let mut matches = Vec::new();
        let mut truncated = false;
        let mut summary_bytes = 0;
        for node in super::walk(root) {
            let observed = self.observed(node);
            truncated |= observed.is_none();
            if observed == Some(true) {
                if matches.len() == limit {
                    truncated = true;
                    break;
                }
                let result = summary(node)?;
                let size = serde_json::to_vec(&result)
                    .map_err(|_| Error::new("INTERNAL", "Cannot encode query summary"))?
                    .len();
                if summary_bytes + size > 60000 {
                    truncated = true;
                    break;
                }
                summary_bytes += size;
                matches.push(result);
            }
        }
        Ok((matches, truncated))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_queries_reuse_patterns_and_preserve_inconclusive_evidence() {
        let mut query: Query = serde_json::from_value(json!({
            "role":"button", "label":{"text":"^acme [0-9]+$","mode":"regex"}
        }))
        .unwrap();
        let prepared = query.prepare().unwrap();
        for label in ["Acme 1", "ACME 22"] {
            let mut node = json!({"role":"AXButton","label":label});
            assert!(prepared.matches_node(&node));
            node["labelTruncated"] = json!(true);
            assert!(!prepared.matches_node(&node));
            assert_eq!(prepared.find(&node, 1).unwrap()["truncated"], true);
            node["role"] = json!("text_field");
            assert_eq!(prepared.find(&node, 1).unwrap()["truncated"], false);
        }
        query.label.as_mut().unwrap().text = "(".into();
        assert!(query.prepare().is_err());
        assert!(Query::default().matches_node(&json!({})).is_err());
        for invalid in [json!({"role":""}), json!({"identifier":""})] {
            let query: Query = serde_json::from_value(invalid).unwrap();
            assert!(query.validate().is_err());
        }
    }

    #[test]
    fn queries_preserve_ambiguity_and_signal_truncation() {
        let query: Query =
            serde_json::from_value(json!({"label":{"text":"acme","mode":"substring"}})).unwrap();
        let result = query
            .find(
                &json!({"children":[{"label":"Acme one"},{"label":"ACME two"}]}),
                20,
            )
            .unwrap();
        assert_eq!(result["matches"].as_array().unwrap().len(), 2);
        assert_eq!(
            query
                .find(
                    &json!({"children":[{"label":"Acme one"},{"label":"Acme two"}]}),
                    1
                )
                .unwrap()["truncated"],
            true
        );
    }
}
