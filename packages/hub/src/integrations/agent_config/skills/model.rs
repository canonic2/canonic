//! Skill authoring schema and developer settings, independent of host formats.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Values {
    #[serde(default)]
    pub(crate) values: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    #[serde(default)]
    pub(crate) values: BTreeMap<String, Value>,
    pub(crate) enabled: Option<bool>,
    pub(crate) agents: Option<Vec<String>>,
    pub(crate) packages: Option<Vec<String>>,
    pub(crate) description: Option<String>,
    pub(crate) license: Option<String>,
    pub(crate) compatibility: Option<String>,
    pub(crate) metadata: Option<BTreeMap<String, String>>,
    pub(crate) invocation: Option<InvocationOverride>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct InvocationOverride {
    pub(crate) automatic: Option<bool>,
    pub(crate) user: Option<bool>,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Invocation {
    #[serde(default = "yes")]
    pub(crate) automatic: bool,
    #[serde(default = "yes")]
    pub(crate) user: bool,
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
pub(crate) struct Variable {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) description: Option<String>,
    pub(crate) default: Option<Value>,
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
pub(crate) enum ArgumentMode {
    #[default]
    Native,
    Context,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Arguments {
    #[serde(default)]
    pub(crate) mode: ArgumentMode,
    #[serde(default)]
    pub(crate) items: Vec<Argument>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Argument {
    pub(crate) name: String,
    pub(crate) description: String,
    #[serde(default)]
    pub(crate) required: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Extension {
    #[serde(default = "yes")]
    pub(crate) required: bool,
    pub(crate) metadata: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct FilePlan {
    pub(crate) source: String,
    pub(crate) destination: Option<String>,
    pub(crate) when: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum Copy {
    Path(String),
    Plan(FilePlan),
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Files {
    #[serde(default)]
    pub(crate) copy: Vec<Copy>,
    #[serde(default)]
    pub(crate) render: Vec<FilePlan>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub(crate) schema_version: u32,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) license: Option<String>,
    pub(crate) compatibility: Option<String>,
    #[serde(default)]
    pub(crate) metadata: BTreeMap<String, String>,
    #[serde(default = "yes")]
    pub(crate) enabled: bool,
    pub(crate) agents: Option<Vec<String>>,
    pub(crate) packages: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) invocation: Invocation,
    #[serde(default)]
    pub(crate) variables: BTreeMap<String, Variable>,
    #[serde(default)]
    pub(crate) arguments: Arguments,
    #[serde(default)]
    pub(crate) files: Files,
    #[serde(default)]
    pub(crate) extensions: BTreeMap<String, Extension>,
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
