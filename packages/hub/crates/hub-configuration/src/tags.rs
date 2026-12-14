//! Bounded trace labels accepted in project configuration.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MAX_TAGS: usize = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "BTreeMap<String, String>")]
pub struct Tags(BTreeMap<String, String>);

impl Tags {
    /// Borrow the validated tag entries.
    #[must_use]
    pub fn as_map(&self) -> &BTreeMap<String, String> {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn with_fallbacks(
        mut self,
        inherited: Option<&Self>,
        defaults: Option<&Self>,
    ) -> (Self, usize) {
        let mut omitted = std::collections::BTreeSet::new();
        for (key, value) in inherited
            .into_iter()
            .chain(defaults)
            .flat_map(|tags| &tags.0)
        {
            if self.0.contains_key(key) {
                continue;
            }
            if self.0.len() == MAX_TAGS {
                omitted.insert(key);
            } else {
                self.0.insert(key.clone(), value.clone());
            }
        }
        (self, omitted.len())
    }
}

impl TryFrom<BTreeMap<String, String>> for Tags {
    type Error = &'static str;

    fn try_from(values: BTreeMap<String, String>) -> std::result::Result<Self, Self::Error> {
        if values.len() > MAX_TAGS || !values.iter().all(|(key, value)| label(key) && label(value))
        {
            return Err("Trace tags require at most 16 keys with short identifier keys and values");
        }
        Ok(Self(values))
    }
}

fn label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}
