//! Bind version 1 workflows to one isolated suite goal.
//!
//! Test bindings are intentionally short-lived. Even a workflow with the
//! same alias as a signed-in account needs an explicit test endpoint.
mod agents;
mod grants;
#[cfg(test)]
mod tests;

use agents::Agents;

use super::arguments::{Inputs, Mask, Secrets};
use canonic_connection_kit::{
    Access, Account, Authentication, Connections, Operation,
    store::{Memory, Secret},
};
use canonic_workflow_kit::{Capability, Error as SyntaxError, Map, Run, Target, Value, Workflow};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

pub(super) struct Prepared {
    pub(super) source: String,
    pub(super) plan: Workflow,
    pub(super) mask: Mask,
    arguments: Map<String, Value>,
    pub(super) scripts: BTreeMap<String, String>,
    pub(super) secrets: Secrets,
    pub(super) connections: Arc<Connections>,
    pub(super) grants: grants::Pending,
    /// Bound only for a workflow that asks an agent.
    pub(super) agents: Option<Agents>,
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared").finish_non_exhaustive()
    }
}

impl Prepared {
    pub(super) fn section(&self) -> Option<String> {
        let name = self.plan.name();
        (!name.is_empty()).then(|| name.to_owned())
    }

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
        self.plan.start(self.arguments.clone(), &grants)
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
                Target::Api {
                    protocol,
                    connection,
                    operation,
                } => {
                    if !self.connections.allows_api(connection, protocol, operation) {
                        return Err(fail(
                            "The test connection does not allow this API operation",
                        ));
                    }
                }
                Target::Http { connection, method } => {
                    let method = canonic_workflow_kit::runner::connections::method(method)
                        .ok_or_else(|| fail("Unsupported HTTP method"))?;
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
                    super::snapshot_name(name).map_err(|message| fail(&message))?;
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
    let root = root.canonicalize().ok()?;
    let path = root.join(relative).canonicalize().ok()?;
    let relative = path
        .strip_prefix(&root)
        .ok()?
        .to_str()?
        .replace(std::path::MAIN_SEPARATOR, "/");
    let mut limit = 1024 * 1024;
    let data =
        canonic_workflow_kit::runner::artifacts::capture(&root, &relative, &mut limit).ok()?;
    String::from_utf8(data).ok()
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
    grant: Option<grants::Grant>,
}

fn bindings(
    root: &Path,
    plan: &Workflow,
    inputs: &Inputs,
) -> Result<(Connections, Vec<String>, grants::Pending), SyntaxError> {
    let memory = Arc::new(Memory::default());
    let mut connections = Connections::new(memory.clone());
    let mut pending = grants::Pending::new(memory.clone());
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
        match (binding.authentication, binding.token, binding.grant) {
            (Authentication::Anonymous, None, None) => {}
            (Authentication::Anonymous, _, _) | (_, None, None) | (_, Some(_), Some(_)) => {
                return Err(invalid());
            }
            (_, None, Some(grant)) => {
                pending
                    .stage(root, alias, account.clone(), grant)
                    .ok_or_else(invalid)?;
            }
            (_, Some(token), None) => {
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
    Ok((connections, tokens, pending))
}

pub(super) fn parse(root: &Path, source: &str) -> Result<Workflow, SyntaxError> {
    Workflow::parse_with(source, |path| {
        project_file(root, path)
            .ok_or_else(|| "Expected an imported definition inside the project".into())
    })
}

pub(super) fn load(root: &Path, source: String, inputs: &Inputs) -> Result<Prepared, SyntaxError> {
    let plan = parse(root, &source)?;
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
    let arguments = plan.arguments(&arguments)?;
    let names: BTreeSet<_> = plan
        .secrets()
        .iter()
        .map(|s| s.to_ascii_uppercase().replace('-', "_"))
        .collect();
    if names.len() != plan.secrets().len() {
        return Err(declaration("Two secrets name the same test variable"));
    }
    let secrets = Secrets::resolve(plan.secrets().iter().cloned(), inputs).map_err(declaration)?;
    let (connections, tokens, grants) = bindings(root, &plan, inputs)?;
    let mask = secrets.mask_with(&tokens);
    let agents = plan
        .required()
        .contains(&Capability::Agent)
        .then(|| Agents::bind(inputs))
        .transpose()
        .map_err(declaration)?;
    let mut workflow = Prepared {
        grants,
        plan,
        arguments,
        source,
        mask,
        secrets,
        connections: Arc::new(connections),
        agents,
        scripts: BTreeMap::new(),
    };
    workflow.check(root)?;
    Ok(workflow)
}
