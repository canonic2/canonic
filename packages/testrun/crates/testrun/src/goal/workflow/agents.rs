//! Agent steps on one explicitly bound test agent.
//!
//! A workflow never selects an executable or an account. Testrun runs only
//! agents it can isolate: no tools, no project context, a new conversation
//! for every step.
use crate::goal::arguments::Inputs;
use canonic_agent_kit_sessions::{ClaudeCode, Connection, Error};
use canonic_workflow_kit::agent::{self, Exchange, Reply};
use canonic_workflow_kit::{Agent, AgentSource, Completion, Contract, FailureKind, Source, Value};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// The one harness that can guarantee the isolation above.
const HARNESS: &str = "claude";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    harness: String,
    executable: PathBuf,
    connection: Connection,
    model: Option<String>,
}

pub(in crate::goal) struct Agents {
    cli: Arc<ClaudeCode>,
    model: Option<String>,
    definitions: BTreeMap<String, Agent>,
    prompts: BTreeMap<String, String>,
}

impl Agents {
    pub(super) fn bind(inputs: &Inputs) -> Result<Self, String> {
        let invalid = || {
            "This workflow asks an agent. Provide a valid test agent in TESTRUN_AGENT, with `harness`, `executable` and `connection`".to_owned()
        };
        let binding: Binding =
            serde_json::from_str(inputs.agent().ok_or_else(invalid)?).map_err(|_| invalid())?;
        supported(&binding.harness)?;
        let cli = ClaudeCode::new(binding.connection, &binding.executable).map_err(|_| {
            "TESTRUN_AGENT needs an absolute `executable` and a `connection` with its account settings: claude, bedrock, vertex or foundry".to_owned()
        })?;
        let agents = Self {
            cli: Arc::new(cli),
            model: binding.model,
            definitions: BTreeMap::new(),
            prompts: BTreeMap::new(),
        };
        agents.check_model(agents.model.as_deref())?;
        Ok(agents)
    }

    /// Load a step's files and refuse what the test agent can't honor.
    pub(super) fn admit(
        &mut self,
        agent: &AgentSource,
        prompt: &Source,
        mut read: impl FnMut(&str) -> Result<String, String>,
    ) -> Result<(), String> {
        if let AgentSource::File(path) = agent
            && !self.definitions.contains_key(path)
        {
            let agent = agent::parse_agent(&read(path)?).map_err(|e| format!("{path}: {e}"))?;
            self.definitions.insert(path.clone(), agent);
        }
        if let Source::File(path) = prompt
            && !self.prompts.contains_key(path)
        {
            let prompt = agent::parse_prompt(&read(path)?).map_err(|e| format!("{path}: {e}"))?;
            self.prompts.insert(path.clone(), prompt);
        }
        let agent = self.definition(agent).ok_or("Agent unavailable")?;
        if let Some(harness) = &agent.harness {
            supported(harness)?;
        }
        if !agent.tools.is_empty() {
            return Err("Testrun only runs agents without tools. Use other steps for actions and pass their results through `with`".into());
        }
        self.check_model(agent.model.as_deref())
    }

    /// Prepare one step's conversation. Only admitted definitions have one.
    pub(in crate::goal) fn question(
        &self,
        agent: &AgentSource,
        prompt: &Source,
        input: &Value,
        output: Option<Arc<Contract>>,
    ) -> Option<Question> {
        let agent = self.definition(agent)?;
        let prompt = match prompt {
            Source::Inline(text) => text,
            Source::File(path) => self.prompts.get(path)?,
        };
        Some(Question {
            cli: self.cli.clone(),
            model: agent.model.clone().or_else(|| self.model.clone()),
            exchange: Exchange::new(agent, prompt, input, output),
        })
    }

    fn definition<'a>(&'a self, agent: &'a AgentSource) -> Option<&'a Agent> {
        match agent {
            AgentSource::Inline(agent) => Some(agent),
            AgentSource::File(path) => self.definitions.get(path),
        }
    }

    fn check_model(&self, model: Option<&str>) -> Result<(), String> {
        match model {
            Some(model) if !self.cli.accepts_isolated_model(model) => Err(format!(
                "The test agent's connection does not accept the model `{model}`"
            )),
            _ => Ok(()),
        }
    }
}

fn supported(harness: &str) -> Result<(), String> {
    if harness == HARNESS {
        return Ok(());
    }
    Err(format!(
        "Testrun cannot isolate the `{harness}` harness. Use `{HARNESS}`"
    ))
}

pub(in crate::goal) struct Question {
    cli: Arc<ClaudeCode>,
    model: Option<String>,
    exchange: Exchange,
}

impl Question {
    /// Hold the whole conversation within the step's deadline. Dropping the
    /// future stops the agent.
    pub(in crate::goal) async fn answer(self, deadline: Instant) -> Completion {
        tokio::time::timeout_at(deadline.into(), self.converse(deadline))
            .await
            .unwrap_or(Err(Error::Timeout))
            .unwrap_or_else(|error| failure(&error))
    }

    async fn converse(mut self, deadline: Instant) -> Result<Completion, Error> {
        let mut chat = self
            .cli
            .open_isolated(self.exchange.instructions(), self.model.as_deref())
            .await?;
        let left = || deadline.saturating_duration_since(Instant::now());
        let mut answer = chat.ask(self.exchange.prompt(), left()).await?;
        loop {
            match self.exchange.receive(&answer) {
                Reply::Accept(value) => return Ok(Completion::Success(value)),
                Reply::Correct(correction) => answer = chat.ask(&correction, left()).await?,
                Reply::Reject(problem) => {
                    return Ok(Completion::Failure(FailureKind::Invalid, problem));
                }
            }
        }
    }
}

/// An agent without tools has no effects, so a failed request can be retried.
fn failure(error: &Error) -> Completion {
    let (kind, message) = match error {
        Error::Login => (FailureKind::Denied, "The test agent is not signed in"),
        Error::Configuration | Error::Request | Error::Refused => (
            FailureKind::Denied,
            "The test agent's account does not allow this request",
        ),
        Error::Process | Error::Response => (
            FailureKind::Transient,
            "The test agent stopped without an answer",
        ),
        Error::Limit => (
            FailureKind::Invalid,
            "The agent's answer exceeded the size limit",
        ),
        Error::Timeout => (
            FailureKind::TimedOut,
            "The test agent did not answer in time",
        ),
    };
    Completion::Failure(kind, message.into())
}
