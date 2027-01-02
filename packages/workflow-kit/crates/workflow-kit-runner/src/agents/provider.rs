//! Agent Kit Messages conversations. Only the host binds providers and tool handlers.
use super::{Exchange, Reply, with_skills};
use canonic_agent_kit_sessions::messages::{self, Prepared};
use canonic_workflow_kit_engine::{Agent, Completion, Contract, FailureKind};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use tokio::{sync::watch, time::Instant};

/// One trusted binding. Tool names map to JSON input schemas, skills to
/// reviewed instructions. The workflow can only narrow the selection.
pub struct Grant {
    pub harness: String,
    pub model: String,
    pub max_tokens: u32,
    pub max_tools: u8,
    pub skills: BTreeMap<String, String>,
    pub tools: BTreeMap<String, Value>,
}

/// A trusted transport normalizes the provider's reply. Never pass through
/// untrusted provider errors. Each turn is text or a single tool call.
pub enum Turn {
    Text(String),
    Tool {
        id: String,
        name: String,
        input: Value,
    },
}

pub trait Harness: Send {
    /// Deliver the validated request to the approved account.
    fn ask(&mut self, request: Prepared) -> impl Future<Output = Result<Turn, FailureKind>> + Send;
    /// Check resource scope and input against the selected tool's policy.
    /// Stop safely when dropped, and never retry an uncertain write.
    fn call(
        &mut self,
        name: &str,
        input: Value,
    ) -> impl Future<Output = Result<Value, FailureKind>> + Send;
}

pub struct Bound<'a> {
    grant: &'a Grant,
    agent: Agent,
    tools: Vec<Value>,
}

impl Grant {
    /// # Errors
    /// Reject mismatches, unknown names and unsupported tool schemas at preflight.
    pub fn bind(&self, agent: &Agent) -> Result<Bound<'_>, &'static str> {
        if self.model.is_empty()
            || self.harness.is_empty()
            || self.max_tokens == 0
            || agent.model.as_ref().is_some_and(|m| m != &self.model)
            || agent.harness.as_ref().is_some_and(|h| h != &self.harness)
            || (!agent.tools.is_empty() && self.max_tools == 0)
        {
            return Err("Unapproved agent settings");
        }
        let mut tools = Vec::new();
        for name in &agent.tools {
            let schema = self.tools.get(name).ok_or("Unapproved tool")?;
            if schema["type"] != "object" {
                return Err("Invalid tool schema");
            }
            tools.push(json!({"name":name,"input_schema":schema}));
        }
        let bound = Bound {
            grant: self,
            agent: with_skills(agent, &self.skills)?,
            tools,
        };
        bound
            .prepare(&[json!({"role":"user","content":"check"})], true)
            .map_err(|_| "Invalid provider settings")?;
        Ok(bound)
    }
}

impl Bound<'_> {
    fn prepare(&self, messages: &[Value], allow_tools: bool) -> Result<Prepared, FailureKind> {
        let mut body = json!({"model":self.grant.model,"max_tokens":self.grant.max_tokens,"system":self.agent.instructions,"messages":messages});
        if !self.tools.is_empty() {
            body["tools"] = json!(self.tools);
            if !allow_tools {
                body["tool_choice"] = json!({"type":"none"});
            }
        }
        let request = messages::prepare_value(&self.grant.model, self.grant.max_tokens, &body)
            .ok_or(FailureKind::Invalid)?;
        if request.json.len() > 4 * 1024 * 1024 {
            return Err(FailureKind::Invalid);
        }
        Ok(request)
    }

    /// Use a fresh conversation. An uncertain tool effect precludes retries,
    /// including after a subsequent provider timeout.
    pub async fn answer(
        &self,
        harness: &mut impl Harness,
        prompt: &str,
        input: &Value,
        output: Option<Arc<Contract>>,
        deadline: Instant,
        mut cancelled: watch::Receiver<bool>,
    ) -> Completion {
        let mut exchange = Exchange::new(&self.agent, prompt, input, output);
        let mut touched = false;
        let result = tokio::select! {
            biased;
            _=cancelled.wait_for(|stop|*stop)=>Err(FailureKind::Cancelled),
            ()=tokio::time::sleep_until(deadline)=>Err(FailureKind::TimedOut),
            result=self.converse(harness,&mut exchange,&mut touched)=>result,
        };
        match result {
            Ok(value) => Completion::Success(value),
            Err(kind) => Completion::Failure(
                if touched { FailureKind::Unknown } else { kind },
                "Agent conversation failed".into(),
            ),
        }
    }

    async fn converse(
        &self,
        harness: &mut impl Harness,
        exchange: &mut Exchange,
        touched: &mut bool,
    ) -> Result<Value, FailureKind> {
        let mut history = vec![json!({"role":"user","content":exchange.prompt()})];
        let mut used = BTreeSet::new();
        let mut correction = false;
        loop {
            let enabled = !correction && used.len() < usize::from(self.grant.max_tools);
            match harness.ask(self.prepare(&history, enabled)?).await? {
                Turn::Text(text) => match exchange.receive(&text) {
                    Reply::Accept(value) => return Ok(value),
                    Reply::Reject(_) => return Err(FailureKind::Invalid),
                    Reply::Correct(message) => {
                        correction = true;
                        history.push(
                            json!({"role":"assistant","content":[{"type":"text","text":text}]}),
                        );
                        history.push(json!({"role":"user","content":message}));
                    }
                },
                Turn::Tool { id, name, input } => {
                    if !enabled || !self.agent.tools.contains(&name) || !used.insert(id.clone()) {
                        return Err(FailureKind::Denied);
                    }
                    history.push(json!({"role":"assistant","content":[{"type":"tool_use","name":name,"id":id,"input":input}]}));
                    // Validate the provider envelope before handing arguments to a tool.
                    self.prepare(&history, true)?;
                    *touched = true;
                    let value = harness.call(&name, input).await?;
                    history.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":value.to_string()}]}));
                }
            }
        }
    }
}
