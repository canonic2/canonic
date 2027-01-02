//! Versioned workflow documents and their preflight checks.
mod step;
use crate::action::{AgentSource, Capability, Resources, Target};
use crate::agent;
use crate::template::{Names, identifier};
use crate::yaml;
use canonic_workflow_kit_core::check_inputs;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use serde_saphyr::Spanned;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
pub(crate) use step::{Block, Kind, Step};

/// Parse and binding failures carry a source line without reproducing the input.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {message}")]
pub struct Error {
    pub line: usize,
    pub message: String,
}

impl Error {
    pub(crate) fn at(line: usize, message: impl Into<String>) -> Self {
        Self {
            line: line.max(1),
            message: message.into(),
        }
    }
    pub(crate) fn document(message: impl Into<String>) -> Self {
        Self::at(1, message)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Type {
    String,
    Integer,
    Number,
    Boolean,
    Object,
    Array,
    Null,
    Any,
}

impl Type {
    /// The name a document uses for this type.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Object => "object",
            Self::Array => "array",
            Self::Null => "null",
            Self::Any => "any",
        }
    }

    #[must_use]
    pub fn accepts(self, value: &Value) -> bool {
        match self {
            Self::String => value.is_string(),
            Self::Integer => value.is_i64() || value.is_u64(),
            Self::Number => value.is_number(),
            Self::Boolean => value.is_boolean(),
            Self::Object => value.is_object(),
            Self::Array => value.is_array(),
            Self::Null => value.is_null(),
            Self::Any => true,
        }
    }
}

/// Parse a present field even when its value is explicitly null.
pub(crate) fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    #[serde(rename = "type")]
    pub kind: Type,
    #[serde(default, deserialize_with = "present")]
    pub default: Option<Value>,
    #[serde(default)]
    pub description: String,
}

/// An inert registration request. Parsing or running a workflow never starts
/// a listener, installs a schedule or grants access to a webhook.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Schedule(String),
    Event(String),
    Webhook(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    inputs: Inputs,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    connections: Vec<String>,
    #[serde(default)]
    secrets: Vec<String>,
    #[serde(default)]
    agents: BTreeMap<String, Value>,
    #[serde(default)]
    triggers: Vec<Trigger>,
    #[serde(default, rename = "use")]
    fixtures: Vec<String>,
    #[serde(default, deserialize_with = "present")]
    permissions: Option<Vec<Capability>>,
    #[serde(default)]
    workflows: BTreeMap<String, Definition>,
    #[serde(default)]
    imports: BTreeMap<String, String>,
    steps: Steps,
    #[serde(default, deserialize_with = "present")]
    outputs: Option<Value>,
}

type Inputs = BTreeMap<String, Input>;
type Steps = Vec<Spanned<step::Raw>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    #[serde(default)]
    inputs: Inputs,
    steps: Steps,
    #[serde(default, deserialize_with = "present")]
    outputs: Option<Value>,
}

#[derive(Debug)]
pub(crate) struct Function {
    pub(crate) inputs: Inputs,
    pub(crate) body: Arc<Block>,
}

/// A validated plan reusable across hosts. Definitions are shared by all calls.
#[derive(Debug)]
pub struct Workflow {
    name: String,
    description: String,
    tags: Vec<String>,
    connections: BTreeSet<String>,
    secrets: BTreeSet<String>,
    triggers: Vec<Trigger>,
    fixtures: Vec<String>,
    required: BTreeSet<Capability>,
    targets: Vec<(usize, Target)>,
    pub(crate) root: Function,
    pub(crate) functions: BTreeMap<String, Function>,
}

fn declarations(values: Vec<String>, kind: &str) -> Result<BTreeSet<String>, Error> {
    let mut set = BTreeSet::new();
    for name in values {
        if !identifier(&name) || !set.insert(name) {
            return Err(Error::document(format!("invalid or repeated {kind}")));
        }
    }
    Ok(set)
}

fn agents(values: BTreeMap<String, Value>) -> Result<BTreeMap<String, Arc<AgentSource>>, Error> {
    values
        .into_iter()
        .map(|(name, value)| {
            if !identifier(&name) {
                return Err(Error::document("invalid agent name"));
            }
            let agent = agent::definition(value)
                .map_err(|e| Error::document(format!("agent `{name}`: {e}")))?;
            Ok((name, Arc::new(agent)))
        })
        .collect()
}

fn names(inputs: &Inputs) -> Result<Names, Error> {
    let mut names = Names::default();
    for (key, input) in inputs {
        if !identifier(key)
            || input
                .default
                .as_ref()
                .is_some_and(|v| !input.kind.accepts(v))
        {
            return Err(Error::document(format!(
                "invalid input name or default for `{key}`"
            )));
        }
        names.inputs.insert(key.clone());
    }
    Ok(names)
}

pub(crate) fn bind(
    inputs: &Inputs,
    mut supplied: Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    if let Some(key) = supplied.keys().find(|key| !inputs.contains_key(*key)) {
        return Err(format!("unknown input `{key}`"));
    }
    for (key, input) in inputs {
        if !supplied.contains_key(key) {
            let value = input
                .default
                .as_ref()
                .ok_or_else(|| format!("missing input `{key}`"))?;
            supplied.insert(key.clone(), value.clone());
        }
        if !input.kind.accepts(&supplied[key]) {
            return Err(format!("input `{key}` expects {:?}", input.kind));
        }
    }
    check_inputs(&supplied)?;
    Ok(supplied)
}

type Edges = BTreeMap<String, BTreeSet<String>>;

fn depth<'a>(
    id: &'a str,
    edges: &'a Edges,
    visiting: &mut BTreeSet<&'a str>,
    done: &mut BTreeMap<&'a str, usize>,
) -> Result<usize, Error> {
    if let Some(d) = done.get(id) {
        return Ok(*d);
    }
    if visiting.len() >= 16 || !visiting.insert(id) {
        return Err(Error::document("recursive or deeply nested workflow call"));
    }
    let mut height = 1;
    for next in &edges[id] {
        height = height.max(1 + depth(next, edges, visiting, done)?);
    }
    if height > 16 {
        return Err(Error::document("too many nested workflow calls"));
    }
    visiting.remove(id);
    done.insert(id, height);
    Ok(height)
}

impl Workflow {
    /// Parse one YAML 1.2 document and validate every branch and local call.
    ///
    /// # Errors
    /// Rejects malformed, excessive, ambiguous or unsupported documents.
    pub fn parse(source: &str) -> Result<Self, Error> {
        Self::parse_with(source, |_| Err("imports require a source resolver".into()))
    }

    /// Compile named external definitions in the same namespace and permission scope.
    /// The resolver must return approved snapshots from the workflow's own root.
    ///
    /// # Errors
    /// Rejects duplicate names, path traversal, oversized sources and invalid definitions.
    pub fn parse_with(
        source: &str,
        mut read: impl FnMut(&str) -> Result<String, String>,
    ) -> Result<Self, Error> {
        let mut doc: Document = yaml::read(source, "workflow")?;
        let mut budget = 16 * 1024 * 1024usize;
        for (name, path) in std::mem::take(&mut doc.imports) {
            if !identifier(&name) || doc.workflows.contains_key(&name) {
                return Err(Error::document("invalid or duplicate workflow import"));
            }
            let path =
                crate::action::relative(Value::String(path), "imports").map_err(Error::document)?;
            let text = read(&path).map_err(Error::document)?;
            budget = budget
                .checked_sub(text.len())
                .ok_or_else(|| Error::document("imports exceed 16 MiB"))?;
            let def = yaml::read(&text, "workflow definition")?;
            doc.workflows.insert(name, def);
        }
        Self::compile(doc)
    }

    fn compile(doc: Document) -> Result<Self, Error> {
        if doc.version != 1 {
            return Err(Error::document("expected version: 1"));
        }
        if doc.triggers.iter().any(|t| match t {
            Trigger::Schedule(s) | Trigger::Event(s) | Trigger::Webhook(s) => s.trim().is_empty(),
        }) {
            return Err(Error::document("empty trigger"));
        }
        let connections = declarations(doc.connections, "connection")?;
        if connections.contains("local") {
            return Err(Error::document(
                "`local` is reserved for a started MCP server",
            ));
        }
        let secrets = declarations(doc.secrets, "secret")?;
        let agents = agents(doc.agents)?;
        let mut required = BTreeSet::new();
        if doc.fixtures.iter().any(|s| s.trim().is_empty()) {
            return Err(Error::document("empty fixture"));
        }
        if !doc.fixtures.is_empty() {
            required.insert(Capability::Fixture);
        }
        let mut targets = Vec::new();
        let mut resources = Resources {
            connections: &connections,
            secrets: &secrets,
            agents: &agents,
            required: &mut required,
            targets: &mut targets,
        };
        let mut edges = Edges::new();
        let mut functions = BTreeMap::new();
        let root = Definition {
            inputs: doc.inputs,
            steps: doc.steps,
            outputs: doc.outputs,
        };
        let signatures: BTreeMap<_, _> = doc
            .workflows
            .iter()
            .map(|(k, v)| (k.clone(), v.inputs.clone()))
            .collect();
        for (name, def) in doc
            .workflows
            .into_iter()
            .chain(std::iter::once((String::new(), root)))
        {
            if !name.is_empty() && !identifier(&name)
                || name.is_empty() && signatures.contains_key("")
            {
                return Err(Error::document("invalid workflow name"));
            }
            let mut compiler = step::Compiler {
                resources: &mut resources,
                signatures: &signatures,
                calls: edges.entry(name.clone()).or_default(),
            };
            let body = compiler.block(def.steps, def.outputs, names(&def.inputs)?, 0)?;
            functions.insert(
                name,
                Function {
                    inputs: def.inputs,
                    body,
                },
            );
        }
        let mut done = BTreeMap::new();
        for name in edges.keys() {
            depth(name, &edges, &mut BTreeSet::new(), &mut done)?;
        }
        if let Some(permissions) = doc.permissions {
            let allowed: BTreeSet<_> = permissions.iter().copied().collect();
            if allowed.len() != permissions.len() {
                return Err(Error::document("duplicate permission"));
            }
            if let Some(capability) = required.difference(&allowed).next() {
                return Err(Error::document(format!(
                    "`permissions` omits {capability:?}"
                )));
            }
        }
        let root = functions
            .remove("")
            .ok_or_else(|| Error::document("missing main workflow"))?;
        Ok(Self {
            name: doc.name,
            description: doc.description,
            tags: doc.tags,
            connections,
            secrets,
            triggers: doc.triggers,
            fixtures: doc.fixtures,
            required,
            targets,
            root,
            functions,
        })
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }
    #[must_use]
    pub fn connections(&self) -> &BTreeSet<String> {
        &self.connections
    }
    #[must_use]
    pub fn secrets(&self) -> &BTreeSet<String> {
        &self.secrets
    }
    #[must_use]
    pub fn triggers(&self) -> &[Trigger] {
        &self.triggers
    }
    #[must_use]
    pub fn fixtures(&self) -> &[String] {
        &self.fixtures
    }
    #[must_use]
    pub fn inputs(&self) -> &BTreeMap<String, Input> {
        &self.root.inputs
    }
    /// The source lines and fixed destinations to authorize before dispatch.
    #[must_use]
    pub fn targets(&self) -> &[(usize, Target)] {
        &self.targets
    }
    #[must_use]
    pub fn required(&self) -> &BTreeSet<Capability> {
        &self.required
    }

    /// Convert a CLI's string values according to the declared input types.
    /// Strings stay literal, other kinds use JSON. Unknown names are errors.
    ///
    /// # Errors
    /// Rejects invalid JSON and missing or incorrectly typed inputs.
    pub fn arguments(&self, args: &BTreeMap<String, String>) -> Result<Map<String, Value>, Error> {
        let mut values = Map::new();
        for (name, raw) in args {
            let input = self
                .inputs()
                .get(name)
                .ok_or_else(|| Error::document(format!("unknown input `{name}`")))?;
            let value = if input.kind == Type::String {
                Value::String(raw.clone())
            } else {
                serde_json::from_str(raw)
                    .map_err(|_| Error::document(format!("input `{name}` expects JSON")))?
            };
            values.insert(name.clone(), value);
        }
        bind(self.inputs(), values).map_err(Error::document)
    }
}
