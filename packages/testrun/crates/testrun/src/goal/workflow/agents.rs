//! Agent steps on one explicitly bound test agent.
//!
//! A workflow never selects an executable or an account. Testrun runs only
//! agents it can isolate: no tools, no project context, a new conversation
//! for every step.
use crate::goal::arguments::Inputs;
use canonic_agent_kit_sessions::{ClaudeCode, Connection};
use canonic_workflow_kit::agent::Exchange;
use canonic_workflow_kit::runner::agents::{Question, Sources, with_skills};
use canonic_workflow_kit::{Agent, AgentSource, Contract, Source, Value};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// The one harness that can guarantee the isolation above.
const HARNESS: &str = "claude";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    harness: String,
    executable: PathBuf,
    connection: Connection,
    model: Option<String>,
    #[serde(default)]
    skills: BTreeMap<String, String>,
}

pub(in crate::goal) struct Agents {
    cli: Arc<ClaudeCode>,
    model: Option<String>,
    sources: Sources,
    approved: BTreeMap<Arc<AgentSource>, Agent>,
    skills: BTreeMap<String, String>,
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
            sources: Sources::default(),
            approved: BTreeMap::new(),
            skills: binding.skills,
        };
        agents.check_model(agents.model.as_deref())?;
        Ok(agents)
    }

    /// Load a step's files and refuse what the test agent can't honor.
    pub(super) fn admit(
        &mut self,
        source: &Arc<AgentSource>,
        prompt: &Source,
        read: impl FnMut(&str) -> Result<String, String>,
    ) -> Result<(), String> {
        let agent = with_skills(self.sources.load(source, prompt, read)?, &self.skills)?;
        if let Some(harness) = &agent.harness {
            supported(harness)?;
        }
        if !agent.tools.is_empty() {
            return Err("Testrun only runs agents without tools. Use other steps for actions and pass their results through `with`".into());
        }
        self.check_model(agent.model.as_deref())?;
        self.approved.insert(source.clone(), agent);
        Ok(())
    }

    /// Prepare one step's conversation. Only admitted definitions have one.
    pub(in crate::goal) fn question(
        &self,
        agent: &AgentSource,
        prompt: &Source,
        input: &Value,
        output: Option<Arc<Contract>>,
    ) -> Option<Question> {
        let agent = self.approved.get(agent)?;
        let prompt = self.sources.prompt(prompt)?;
        Some(Question::new(
            self.cli.clone(),
            agent.model.clone().or_else(|| self.model.clone()),
            Exchange::new(agent, prompt, input, output),
        ))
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
