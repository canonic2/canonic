//! Compile literal effect names separately from templated data arguments.
use crate::agent;
use crate::template::{Environment, Names, Template, identifier};
use canonic_workflow_kit_core::MAX_DATA;
pub use canonic_workflow_kit_core::{
    Action, Agent, AgentSource, Capability, Driver, Language, Source,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Literal resources a host can check before starting any part of a plan.
/// Includes both sides of conditions and every local workflow definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Api {
        protocol: String,
        connection: String,
        operation: String,
    },
    Http {
        connection: String,
        method: String,
    },
    Mcp {
        connection: String,
        tool: String,
    },
    Drive {
        driver: Driver,
        operation: String,
        arguments: DriverArguments,
    },
    ScriptFile(String),
    Snapshot(String),
    /// Check the harness, model and tools, and load any files, before starting.
    Agent {
        agent: Arc<AgentSource>,
        prompt: Source,
    },
}

/// The argument structure known before the first effect. Hosts can run
/// their regular decoders over a sample without evaluating any references.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverArguments(Template);

impl DriverArguments {
    /// For validation only. Substitute a valid value for each computed field.
    /// The callback receives the field name and whether the expression is
    /// a list item. A whole-object reference has no
    /// known shape and returns None. Always decode the real dispatch again.
    pub fn sample(&self, placeholder: impl Fn(&str, bool) -> Value) -> Option<Value> {
        matches!(&self.0, Template::Object(_)).then(|| self.0.sample("", false, &placeholder))
    }
}

#[derive(Clone, Debug)]
enum Kind {
    Run {
        stdin: Option<Template>,
        expect_exit: i32,
    },
    Script(Language, Source, String),
    Start,
    Mcp(Option<String>, String),
    Request(String),
    Api(String, String, String),
    Http(String, String, bool),
    Drive(Driver, String),
    Approve,
    Review,
    Snapshot(String),
    File(String),
    Agent(Arc<AgentSource>, Source),
}

#[derive(Clone, Debug)]
pub(crate) struct Effect {
    kind: Kind,
    data: Template,
    env: BTreeMap<String, Template>,
    pub(crate) secrets: BTreeMap<String, String>,
}

pub(crate) struct Resources<'a> {
    pub(crate) connections: &'a BTreeSet<String>,
    pub(crate) secrets: &'a BTreeSet<String>,
    pub(crate) agents: &'a BTreeMap<String, Arc<AgentSource>>,
    pub(crate) required: &'a mut BTreeSet<Capability>,
    pub(crate) targets: &'a mut Vec<(usize, Target)>,
}

type Fields = Map<String, Value>;
type Basic = (Kind, Capability, Value);

fn required_text(value: Value, key: &str) -> Result<String, String> {
    match value {
        Value::String(s) if !s.trim().is_empty() && !s.contains('\0') => Ok(s),
        _ => Err(format!("`{key}` needs a nonempty string")),
    }
}

pub(crate) fn literal(value: Value, key: &str) -> Result<String, String> {
    let s = required_text(value, key)?;
    if s.contains("${{") {
        return Err(format!("`{key}` must be literal"));
    }
    Ok(s)
}

/// Accept only nonempty slash-separated paths without traversal.
#[must_use]
pub fn safe_relative_path(path: &str) -> bool {
    !path.contains(['\\', ':', '\0'])
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

pub(crate) fn relative(value: Value, key: &str) -> Result<String, String> {
    let s = literal(value, key)?;
    if !safe_relative_path(&s) {
        return Err(format!("`{key}` expects a relative path without traversal"));
    }
    Ok(s)
}

/// The path of a `{file: path}` reference. Anything else is written in place.
pub(crate) fn file(value: &mut Value) -> Result<Option<String>, String> {
    match value {
        Value::Object(fields) if fields.len() == 1 => fields
            .remove("file")
            .map(|path| relative(path, "file"))
            .transpose(),
        _ => Ok(None),
    }
}

fn agent(value: Value, fields: &mut Fields, resources: &Resources<'_>) -> Result<Basic, String> {
    let agent = match value {
        Value::String(name) => resources
            .agents
            .get(&name)
            .cloned()
            .ok_or_else(|| format!("undeclared agent `{name}`"))?,
        value => Arc::new(agent::definition(value)?),
    };
    let mut prompt = fields.remove("prompt").ok_or("an agent needs a prompt")?;
    let prompt = match file(&mut prompt)? {
        Some(path) => Source::File(path),
        None => Source::Inline(agent::parse_prompt(
            prompt.as_str().ok_or("`prompt` expects text or a file")?,
        )?),
    };
    Ok((
        Kind::Agent(agent, prompt),
        Capability::Agent,
        arguments(fields),
    ))
}

fn script(key: &str, mut value: Value, fields: &mut Fields) -> Result<Basic, String> {
    let (language, capability) = match key {
        "node" => (Language::Node, Capability::Node),
        "python" => (Language::Python, Capability::Python),
        _ => (Language::Shell, Capability::Shell),
    };
    let source = match file(&mut value)? {
        Some(path) => Source::File(path),
        None => Source::Inline(required_text(value, key)?),
    };
    let interpreter = fields
        .remove("interpreter")
        .map(|v| literal(v, "interpreter"))
        .transpose()?
        .unwrap_or_else(|| language.program().into());
    Ok((
        Kind::Script(language, source, interpreter),
        capability,
        arguments(fields),
    ))
}

fn arguments(fields: &mut Fields) -> Value {
    fields
        .remove("with")
        .unwrap_or_else(|| Value::Object(Map::new()))
}

fn command(value: Value, key: &str) -> Result<Value, String> {
    if value.as_array().is_none_or(|items| {
        items
            .first()
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
            || items
                .iter()
                .any(|v| v.as_str().is_none_or(|s| s.contains('\0')))
    }) {
        return Err(format!(
            "`{key}` expects an array of strings starting with a program"
        ));
    }
    Ok(value)
}

fn run(value: Value, fields: &mut Fields, names: &Names) -> Result<Basic, String> {
    let stdin = fields
        .remove("stdin")
        .map(|v| Template::string(v, "stdin", names))
        .transpose()?;
    let expect_exit = fields
        .remove("expect_exit")
        .map(|v| {
            v.as_i64()
                .and_then(|v| i32::try_from(v).ok())
                .ok_or("expected an integer exit status")
        })
        .transpose()?
        .unwrap_or(0);
    Ok((
        Kind::Run { stdin, expect_exit },
        Capability::Run,
        command(value, "run")?,
    ))
}

fn mcp(value: Value, fields: &mut Fields, resources: &Resources<'_>) -> Result<Basic, String> {
    let target = literal(value, "mcp")?;
    let (connection, tool) = target
        .split_once('.')
        .ok_or("use `mcp: connection.tool` or `local.tool`")?;
    let connection = if connection == "local" {
        None
    } else if resources.connections.contains(connection) {
        Some(connection.to_owned())
    } else {
        return Err(format!("undeclared MCP connection `{connection}`"));
    };
    if tool.trim().is_empty() {
        return Err("an MCP tool needs a name".into());
    }
    Ok((
        Kind::Mcp(connection, tool.into()),
        Capability::Mcp,
        arguments(fields),
    ))
}

fn api(
    key: &str,
    value: Value,
    fields: &mut Fields,
    resources: &Resources<'_>,
) -> Result<Basic, String> {
    let target = literal(value, key)?;
    let (alias, id) = target
        .split_once('.')
        .ok_or("expected connection.operation")?;
    if !resources.connections.contains(alias) || id.trim().is_empty() {
        return Err("expected declared connection and operation".into());
    }
    Ok((
        Kind::Api(key.into(), alias.into(), id.into()),
        Capability::Http,
        arguments(fields),
    ))
}

fn http(value: Value, fields: &mut Fields, resources: &Resources<'_>) -> Result<Basic, String> {
    let method = literal(value, "http")?;
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err("unsupported HTTP method".into());
    }
    let alias = literal(
        fields
            .remove("connection")
            .ok_or("HTTP needs a connection")?,
        "connection",
    )?;
    if !resources.connections.contains(&alias) {
        return Err(format!("undeclared HTTP connection `{alias}`"));
    }
    let body = fields.remove("body");
    if body.is_some() && matches!(method.as_str(), "GET" | "DELETE") {
        return Err(format!("`{method}` takes no body"));
    }
    Ok((
        Kind::Http(alias, method, body.is_some()),
        Capability::Http,
        body.unwrap_or_default(),
    ))
}

fn driver(key: &str, value: Value, fields: &mut Fields) -> Result<Basic, String> {
    let (driver, cap) = match key {
        "browser" => (Driver::Browser, Capability::Browser),
        "device" => (Driver::Device, Capability::Device),
        "desktop" => (Driver::Desktop, Capability::Desktop),
        _ => (Driver::Terminal, Capability::Terminal),
    };
    let op = literal(value, key)?;
    if !identifier(&op) {
        return Err(format!("invalid {key} operation"));
    }
    Ok((Kind::Drive(driver, op), cap, arguments(fields)))
}

fn environment(fields: &mut Fields, key: &str) -> Result<BTreeMap<String, String>, String> {
    let Some(value) = fields.remove(key) else {
        return Ok(BTreeMap::new());
    };
    let values: BTreeMap<String, String> = serde_json::from_value(value)
        .map_err(|_| format!("`{key}` maps environment names to strings"))?;
    if values.keys().any(|k| !identifier(k) || k.contains('-')) {
        return Err(format!("invalid variable in `{key}`"));
    }
    let folded: BTreeSet<_> = values
        .keys()
        .map(|name| name.to_ascii_uppercase())
        .collect();
    if folded.len() != values.len() {
        return Err(format!("case-insensitive duplicate in `{key}`"));
    }
    Ok(values)
}

pub(crate) type Vars = BTreeMap<String, String>;

impl Effect {
    pub(crate) fn compile(
        key: &str,
        value: Value,
        fields: &mut Fields,
        names: &Names,
        resources: &mut Resources<'_>,
    ) -> Result<Self, String> {
        let (kind, cap, data) = match key {
            "run" => run(value, fields, names)?,
            "node" | "python" | "shell" => script(key, value, fields)?,
            "mcp_start" => (Kind::Start, Capability::Mcp, command(value, key)?),
            "mcp" => mcp(value, fields, resources)?,
            "mcp_request" => (
                Kind::Request(literal(value, key)?),
                Capability::Mcp,
                arguments(fields),
            ),
            "http" => http(value, fields, resources)?,
            "openapi" | "graphql" | "json_rpc" => api(key, value, fields, resources)?,
            "browser" | "device" | "desktop" | "terminal" => driver(key, value, fields)?,
            "agent" => agent(value, fields, resources)?,
            "approve" => (
                Kind::Approve,
                Capability::Approve,
                Value::String(required_text(value, key)?),
            ),
            "review" => (
                Kind::Review,
                Capability::Review,
                Value::String(required_text(value, key)?),
            ),
            "snapshot" => (
                Kind::Snapshot(literal(value, key)?),
                Capability::Snapshot,
                fields.remove("value").ok_or("a snapshot needs a value")?,
            ),
            "file" => (
                Kind::File(relative(value, key)?),
                Capability::File,
                fields.remove("contents").ok_or("a file needs contents")?,
            ),
            _ => return Err(format!("unknown action `{key}`")),
        };
        resources.required.insert(cap);
        // Local servers, terminal launches and substituted interpreters can
        // otherwise turn a narrow grant into arbitrary process execution.
        if matches!(&kind, Kind::Start)
            || matches!(&kind,Kind::Drive(Driver::Terminal,op) if op=="open")
            || matches!(&kind,Kind::Script(language,_,program) if program!=language.program())
        {
            resources.required.insert(Capability::Run);
        }
        let mut env = BTreeMap::new();
        let mut secrets = BTreeMap::new();
        if matches!(kind, Kind::Run { .. } | Kind::Script(..) | Kind::Start) {
            for (name, val) in environment(fields, "env")? {
                env.insert(name, Template::parse(Value::String(val), names)?);
            }
            secrets = environment(fields, "secret_env")?;
            for (key, alias) in &secrets {
                if !resources.secrets.contains(alias)
                    || env.keys().any(|n| n.eq_ignore_ascii_case(key))
                {
                    return Err(
                        "secret_env requires a declared secret and a distinct variable".into(),
                    );
                }
                resources.required.insert(Capability::Secrets);
            }
        }
        let data = match kind {
            Kind::File(_) => Template::string(data, "contents", names)?,
            Kind::Drive(..)
            | Kind::Script(..)
            | Kind::Mcp(..)
            | Kind::Api(..)
            | Kind::Request(..)
            | Kind::Agent(..) => {
                let template = Template::parse(data, names)?;
                if !matches!(
                    template,
                    Template::Object(_) | Template::Expr(crate::expression::Expr::Path(_))
                ) {
                    return Err("`with` expects an object or a reference to one".into());
                }
                template
            }
            _ => Template::parse(data, names)?,
        };
        Ok(Self {
            kind,
            data,
            env,
            secrets,
        })
    }

    pub(crate) fn target(&self) -> Option<Target> {
        match &self.kind {
            Kind::Api(protocol, connection, operation) => Some(Target::Api {
                protocol: protocol.clone(),
                connection: connection.clone(),
                operation: operation.clone(),
            }),
            Kind::Http(connection, method, _) => Some(Target::Http {
                connection: connection.clone(),
                method: method.clone(),
            }),
            Kind::Mcp(Some(connection), tool) => Some(Target::Mcp {
                connection: connection.clone(),
                tool: tool.clone(),
            }),
            Kind::Drive(driver, operation) => Some(Target::Drive {
                driver: *driver,
                operation: operation.clone(),
                arguments: DriverArguments(self.data.clone()),
            }),
            Kind::Script(_, Source::File(path), _) => Some(Target::ScriptFile(path.clone())),
            Kind::Snapshot(name) => Some(Target::Snapshot(name.clone())),
            Kind::Agent(agent, prompt) => Some(Target::Agent {
                agent: agent.clone(),
                prompt: prompt.clone(),
            }),
            _ => None,
        }
    }

    pub(crate) fn resolve(&self, scope: &Environment) -> Result<(Action, Vars), String> {
        let data = self.data.eval(scope)?;
        let action = match &self.kind {
            Kind::Run { stdin, expect_exit } => Action::Run {
                argv: argv(data)?,
                stdin: stdin.as_ref().map(|v| text(v.eval(scope)?)).transpose()?,
                expect_exit: *expect_exit,
            },
            Kind::Script(language, source, interpreter) => Action::Script {
                language: *language,
                source: source.clone(),
                interpreter: interpreter.clone(),
                input: object(data)?,
            },
            Kind::Start => Action::McpStart { argv: argv(data)? },
            Kind::Mcp(connection, tool) => Action::Mcp {
                connection: connection.clone(),
                tool: tool.clone(),
                arguments: object(data)?,
            },
            Kind::Request(method) => Action::McpRequest {
                method: method.clone(),
                params: object(data)?,
            },
            Kind::Api(protocol, connection, operation) => Action::Api {
                protocol: protocol.clone(),
                connection: connection.clone(),
                operation: operation.clone(),
                arguments: object(data)?,
            },
            Kind::Http(connection, method, has_body) => Action::Http {
                connection: connection.clone(),
                method: method.clone(),
                body: has_body.then_some(data),
            },
            Kind::Drive(driver, operation) => Action::Drive {
                driver: *driver,
                operation: operation.clone(),
                arguments: object(data)?,
            },
            Kind::Approve => Action::Approve(required_text(data, "approve")?),
            Kind::Review => Action::Review(required_text(data, "review")?),
            Kind::Snapshot(name) => Action::Snapshot {
                name: name.clone(),
                value: data,
            },
            Kind::File(path) => Action::File {
                path: path.clone(),
                contents: text(data)?,
            },
            Kind::Agent(agent, prompt) => Action::Agent {
                agent: agent.clone(),
                prompt: prompt.clone(),
                input: object(data)?,
            },
        };
        let mut env = Vars::new();
        let mut left = MAX_DATA;
        for (name, value) in &self.env {
            let val = text(value.eval(scope)?)?;
            left = left
                .checked_sub(val.len())
                .ok_or("environment is too large")?;
            if val.contains('\0') {
                return Err("environment values cannot contain NUL".into());
            }
            env.insert(name.clone(), val);
        }
        Ok((action, env))
    }
}

fn text(value: Value) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s),
        _ => Err("expected a string".into()),
    }
}

fn argv(data: Value) -> Result<Vec<String>, String> {
    let argv: Vec<String> =
        serde_json::from_value(data).map_err(|_| "command arguments must resolve to strings")?;
    if argv.first().is_none_or(String::is_empty) || argv.iter().any(|s| s.contains('\0')) {
        return Err("invalid command argument or executable".into());
    }
    Ok(argv)
}

fn object(value: Value) -> Result<Value, String> {
    if value.is_object() {
        Ok(value)
    } else {
        Err("`with` must resolve to an object".into())
    }
}
