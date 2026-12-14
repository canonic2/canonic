//! Skill authoring schema and developer settings, independent of host formats.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Values {
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    pub enabled: Option<bool>,
    pub agents: Option<Vec<String>>,
    pub packages: Option<Vec<String>>,
    pub description: Option<String>,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: Option<BTreeMap<String, String>>,
    pub invocation: Option<InvocationOverride>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InvocationOverride {
    pub automatic: Option<bool>,
    pub user: Option<bool>,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    #[serde(default = "yes")]
    pub automatic: bool,
    #[serde(default = "yes")]
    pub user: bool,
}

impl Default for Invocation {
    fn default() -> Self {
        Self {
            automatic: true,
            user: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Variable {
    #[serde(rename = "type")]
    pub kind: String,
    pub description: Option<String>,
    pub default: Option<Value>,
}

impl Variable {
    pub(crate) fn accepts(&self, value: &Value) -> bool {
        match self.kind.as_str() {
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "number" => value.is_number(),
            "list(string)" => value
                .as_array()
                .is_some_and(|v| v.iter().all(Value::is_string)),
            "list(boolean)" => value
                .as_array()
                .is_some_and(|v| v.iter().all(Value::is_boolean)),
            "list(number)" => value
                .as_array()
                .is_some_and(|v| v.iter().all(Value::is_number)),
            "map(string)" => value
                .as_object()
                .is_some_and(|v| v.values().all(Value::is_string)),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ArgumentMode {
    #[default]
    Native,
    Context,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Arguments {
    #[serde(default)]
    pub mode: ArgumentMode,
    #[serde(default)]
    pub items: Vec<Argument>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Argument {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub required: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    #[serde(default = "yes")]
    pub required: bool,
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FilePlan {
    pub source: String,
    pub destination: Option<String>,
    pub when: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Copy {
    Path(String),
    Plan(FilePlan),
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Files {
    #[serde(default)]
    pub copy: Vec<Copy>,
    #[serde(default)]
    pub render: Vec<FilePlan>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub agents: Option<Vec<String>>,
    pub packages: Option<Vec<String>>,
    #[serde(default)]
    pub invocation: Invocation,
    #[serde(default)]
    pub variables: BTreeMap<String, Variable>,
    #[serde(default)]
    pub arguments: Arguments,
    #[serde(default)]
    pub files: Files,
    #[serde(default)]
    pub extensions: BTreeMap<String, Extension>,
}

impl Manifest {
    pub(crate) fn apply(&mut self, settings: &Settings) {
        if let Some(v) = settings.enabled {
            self.enabled = v;
        }
        if let Some(v) = &settings.agents {
            self.agents = Some(v.clone());
        }
        if let Some(v) = &settings.packages {
            self.packages = Some(v.clone());
        }
        if let Some(v) = &settings.description {
            self.description.clone_from(v);
        }
        if let Some(v) = &settings.license {
            self.license = Some(v.clone());
        }
        if let Some(v) = &settings.compatibility {
            self.compatibility = Some(v.clone());
        }
        if let Some(v) = &settings.metadata {
            self.metadata.clone_from(v);
        }
        if let Some(v) = &settings.invocation {
            if let Some(v) = v.automatic {
                self.invocation.automatic = v;
            }
            if let Some(v) = v.user {
                self.invocation.user = v;
            }
        }
    }
}
