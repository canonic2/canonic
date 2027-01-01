//! Bind version 1 workflows to one isolated suite goal.
//!
//! Test bindings are intentionally short-lived. Even a workflow with the
//! same alias as a signed-in account needs an explicit test endpoint.
mod agents;
#[cfg(test)]
mod tests;

pub(super) use agents::{Agents, Question};

use super::Loaded;
use super::arguments::{Inputs, Values};
use super::syntax::{self, Goal, Step, StepKind, SyntaxError};
use canonic_connection_kit::{
    Access, Account, Authentication, Connections, Method, Operation,
    store::{Memory, Secret},
};
use canonic_workflow_kit::{Capability, Map, Run, Target, Value, Workflow};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

pub(super) struct Prepared {
    plan: Workflow,
    arguments: Map<String, Value>,
    pub(super) scripts: BTreeMap<String, String>,
    pub(super) values: Values,
    pub(super) connections: Arc<Connections>,
    /// Bound only for a workflow that asks an agent.
    pub(super) agents: Option<Agents>,
}

impl Prepared {
    pub(super) fn start(&self) -> Result<Run<'_>, SyntaxError> {
        // Keep the host's supported set explicit. Future effects must opt in.
        use Capability::{
            Agent, Approve, Browser, Device, File, Fixture, Http, Mcp, Node, Python, Review, Run,
            Secrets, Shell, Snapshot, Terminal,
        };
        let grants = BTreeSet::from([
            Run, Node, Python, Shell, Mcp, Http, Browser, Device, Terminal, Approve, Review,
            Snapshot, File, Fixture, Secrets, Agent,
        ]);
        self.plan
            .start(self.arguments.clone(), &grants)
            .map_err(syntax_error)
    }

    fn check(&mut self, root: &Path) -> Result<(), SyntaxError> {
        let mut remaining = 16usize * 1024 * 1024;
        let mut read = |path: &str| {
            let text = project_file(root, path)
                .ok_or("Expected a UTF-8 file up to 1 MiB inside the project")?;
            remaining = remaining
                .checked_sub(text.len())
                .ok_or("External files exceed 16 MiB")?;
            Ok::<_, String>(text)
        };
        for (line, target) in self.plan.targets() {
            let fail = |message: &str| SyntaxError {
                line: *line,
                message: message.into(),
            };
            match target {
                Target::Http { connection, method } => {
                    let method = verb(method).ok_or_else(|| fail("Unsupported HTTP method"))?;
                    if !self.connections.allows(connection, Operation::Http(method)) {
                        return Err(fail("The test connection does not allow this HTTP method"));
                    }
                }
                Target::Mcp { connection, tool } => {
                    if !self.connections.allows(connection, Operation::Mcp(tool)) {
                        return Err(fail("The test connection does not allow this MCP tool"));
                    }
                }
                Target::ScriptFile(path) => {
                    if !self.scripts.contains_key(path) {
                        let source = read(path).map_err(|e| fail(&e))?;
                        self.scripts.insert(path.clone(), source);
                    }
                }
                Target::Agent { agent, prompt } => {
                    self.agents
                        .as_mut()
                        .ok_or_else(|| fail("No test agent for this step"))?
                        .admit(agent, prompt, &mut read)
                        .map_err(|e| fail(&e))?;
                }
                Target::Snapshot(name) => {
                    syntax::snapshot_name(name).map_err(|message| fail(&message))?;
                }
                Target::Drive {
                    driver,
                    operation,
                    arguments,
                } => {
                    super::run::workflow::check_driver(*driver, operation, arguments)
                        .map_err(|e| fail(&e))?;
                }
            }
        }
        self.start().map(drop)
    }
}

fn project_file(root: &Path, relative: &str) -> Option<String> {
    use std::io::Read;
    const LIMIT: u64 = 1024 * 1024;
    let root = root.canonicalize().ok()?;
    let path = root.join(relative).canonicalize().ok()?;
    if !path.starts_with(root) || !path.is_file() {
        return None;
    }
    let mut source = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_string(&mut source)
        .ok()?;
    (source.len() <= LIMIT as usize).then_some(source)
}

pub(super) fn verb(name: &str) -> Option<Method> {
    serde_json::from_value(Value::String(name.to_owned())).ok()
}

fn syntax_error(e: canonic_workflow_kit::Error) -> SyntaxError {
    SyntaxError {
        line: e.line,
        message: e.message,
    }
}

fn declaration(message: impl Into<String>) -> SyntaxError {
    SyntaxError {
        line: 1,
        message: message.into(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    endpoint: String,
    authentication: Authentication,
    access: Access,
    token: Option<String>,
}

fn bindings(plan: &Workflow, inputs: &Inputs) -> Result<(Connections, Vec<String>), SyntaxError> {
    let memory = Arc::new(Memory::default());
    let mut connections = Connections::new(memory.clone());
    let mut tokens = Vec::new();
    let mut names = BTreeSet::new();
    for alias in plan.connections() {
        let name = alias.to_ascii_uppercase().replace('-', "_");
        if !names.insert(name.clone()) {
            return Err(declaration("Two connections name the same test variable"));
        }
        let invalid = || {
            declaration(format!(
                "Provide a valid test binding in TESTRUN_CONNECTION_{name}"
            ))
        };
        let binding: Binding = serde_json::from_str(inputs.binding(&name).ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        let account = Account::new("testrun", alias, &binding.endpoint, binding.authentication)
            .map_err(|_| invalid())?;
        match (binding.authentication, binding.token) {
            (Authentication::Anonymous, None) => {}
            (Authentication::Anonymous, Some(_)) | (_, None) => return Err(invalid()),
            (_, Some(token)) => {
                let secret = Secret {
                    access_token: token.clone(),
                    refresh_token: None,
                    client_secret: None,
                };
                account
                    .connect(memory.as_ref(), &secret)
                    .map_err(|_| invalid())?;
                tokens.push(token);
            }
        }
        connections
            .bind(alias, account, binding.access)
            .map_err(|_| invalid())?;
    }
    Ok((connections, tokens))
}

pub(super) fn load(root: &Path, source: String, inputs: &Inputs) -> Result<Loaded, SyntaxError> {
    let plan = Workflow::parse(&source).map_err(syntax_error)?;
    let arguments = plan
        .inputs()
        .keys()
        .filter_map(|name| {
            inputs
                .arguments
                .get(name)
                .map(|v| (name.clone(), v.clone()))
        })
        .collect();
    let arguments = plan.arguments(&arguments).map_err(syntax_error)?;
    let names: BTreeSet<_> = plan
        .secrets()
        .iter()
        .map(|s| s.to_ascii_uppercase().replace('-', "_"))
        .collect();
    if names.len() != plan.secrets().len() {
        return Err(declaration("Two secrets name the same test variable"));
    }
    let values = Values::resolve(
        BTreeMap::new(),
        plan.secrets().iter().cloned().collect(),
        inputs,
    )
    .map_err(declaration)?;
    let (connections, tokens) = bindings(&plan, inputs)?;
    let goal = Goal {
        tags: plan.tags().to_vec(),
        headings: if plan.name().is_empty() {
            Vec::new()
        } else {
            vec![(1, plan.name().to_owned())]
        },
        mask: values.mask_with(&tokens),
        steps: plan
            .fixtures()
            .iter()
            .map(|name| Step {
                line: 1,
                conditions: Vec::new(),
                negated: false,
                kind: StepKind::Use {
                    fixture: name.clone(),
                    parameters: Vec::new(),
                },
            })
            .collect(),
        ..Goal::default()
    };
    let agents = plan
        .required()
        .contains(&Capability::Agent)
        .then(|| Agents::bind(inputs))
        .transpose()
        .map_err(declaration)?;
    let mut workflow = Prepared {
        plan,
        arguments,
        values,
        connections: Arc::new(connections),
        agents,
        scripts: BTreeMap::new(),
    };
    workflow.check(root)?;
    Ok(Loaded {
        source,
        goal,
        workflow: Some(workflow),
    })
}
