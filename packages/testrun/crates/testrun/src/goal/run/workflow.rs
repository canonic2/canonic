//! A suite supplies isolated resources, elapsed time, evidence and receipts.
//! The workflow engine owns all data flow and control decisions.
pub(in crate::goal) mod command;
mod drive;
pub(super) mod files;
mod jobs;
mod requests;

use super::{Failure, Kind, Launch, Review, Runner};
use crate::goal::workflow::Prepared;
use canonic_workflow_kit::{Action, Completion, Dispatch, Event, Run};
use futures_util::StreamExt;
pub(super) use jobs::Programs;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(in crate::goal) use drive::check_driver;

pub(in crate::goal) fn engine(
    name: Option<String>,
) -> Result<crate::browser::contract::Engine, serde_json::Error> {
    let name = name.as_deref().unwrap_or("chrome");
    serde_json::from_value(Value::String(
        name.strip_prefix("browser.").unwrap_or(name).to_owned(),
    ))
}

fn elapsed(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

impl Runner<'_> {
    /// Returns false at an approval boundary. Nothing after that step was tested.
    pub(super) async fn run_workflow(
        &mut self,
        plan: &Prepared,
        reviews: &mut Vec<Review>,
        programs: &mut Programs,
    ) -> Result<bool, Box<Failure>> {
        let start = Instant::now();
        let mut run = plan.start().map_err(|e| self.failure(e.line, e.message))?;
        loop {
            match run
                .poll(elapsed(start))
                .map_err(|e| self.failure(self.line, e.to_string()))?
            {
                Event::Complete(_) => return Ok(true),
                Event::Failed(e) => return Err(self.failure(e.line, e.to_string())),
                Event::Waiting { until_ms: None } => {
                    return Err(self.failure(self.line, "No live approval session in this goal"));
                }
                Event::Waiting {
                    until_ms: Some(until_ms),
                } => {
                    let wait = Duration::from_millis(until_ms.saturating_sub(elapsed(start)));
                    tokio::select! {
                        Some(done)=programs.active.next(), if !programs.active.is_empty()=>{
                            self.finish_job(&mut run,start,done)?;
                        }
                        ()=tokio::time::sleep(wait)=>{}
                    }
                }
                Event::Dispatch(mut request) => {
                    self.line = request.line;
                    self.showing = super::Showing::Nothing;
                    let deadline = request.deadline_ms.map_or(self.deadline, |ms| {
                        self.deadline.min(start + Duration::from_millis(ms))
                    });
                    for (name, alias) in &request.secret_env {
                        let secret = plan
                            .values
                            .get(&format!("secrets.{alias}"))
                            .map_err(|e| self.failure(self.line, e))?;
                        request.env.insert(name.clone(), secret);
                    }
                    if matches!(request.action, Action::Run { .. } | Action::Script { .. }) {
                        let job = tokio::time::timeout_at(
                            deadline.into(),
                            self.job(plan, request, deadline),
                        )
                        .await
                        .map_err(|_| self.failure(self.line, "Program preparation timed out"))??;
                        programs.push(job);
                        continue;
                    }
                    if let Action::Agent {
                        agent,
                        prompt,
                        input,
                    } = &request.action
                    {
                        let question = plan
                            .agents
                            .as_ref()
                            .and_then(|agents| {
                                agents.question(agent, prompt, input, request.output.clone())
                            })
                            .ok_or_else(|| self.failure(self.line, "Agent unavailable"))?;
                        programs.ask(question, request.ticket, request.line, deadline);
                        continue;
                    }
                    // Stateful operations use the same current page, app, program
                    // and files. Settle other work before touching that state, but
                    // never past this step's own deadline.
                    while let Some(done) =
                        tokio::time::timeout_at(deadline.into(), programs.active.next())
                            .await
                            .map_err(|_| {
                                self.failure(
                                    request.line,
                                    "Step deadline reached while waiting for parallel work",
                                )
                            })?
                    {
                        self.finish_job(&mut run, start, done)?;
                    }
                    self.line = request.line;
                    let timeout = deadline.saturating_duration_since(Instant::now());
                    if timeout.is_zero() {
                        return Err(self.failure(self.line, "Step deadline reached"));
                    }
                    let ticket = request.ticket;
                    if let Action::Approve(question) = &request.action {
                        self.review(reviews, question);
                        run.cancel();
                        return Ok(false);
                    }
                    self.step_deadline = Some(deadline);
                    let outcome = tokio::time::timeout_at(
                        deadline.into(),
                        self.action(plan, request, reviews, timeout),
                    )
                    .await;
                    self.step_deadline = None;
                    let receipt = outcome.map_err(|_| {
                        self.failure(self.line, "Step timed out. Its effect may have occurred.")
                    })??;
                    self.complete(&mut run, ticket, start, receipt)?;
                }
            }
        }
    }

    fn finish_job(
        &mut self,
        run: &mut Run<'_>,
        start: Instant,
        done: jobs::Finished,
    ) -> Result<(), Box<Failure>> {
        let ticket = done.ticket;
        let receipt = self.receipt(done)?;
        self.complete(run, ticket, start, receipt)
    }

    fn complete(
        &self,
        run: &mut Run<'_>,
        ticket: u64,
        start: Instant,
        receipt: Completion,
    ) -> Result<(), Box<Failure>> {
        let result = run.complete(ticket, elapsed(start), receipt);
        if let Some(e) = run.failure() {
            return Err(self.failure(e.line, e.to_string()));
        }
        result.map_err(|e| self.failure(self.line, e.to_string()))
    }

    fn review(&self, reviews: &mut Vec<Review>, text: &str) {
        reviews.push(Review {
            line: self.line,
            section: self.goal.section(self.line).map(str::to_owned),
            text: self.shown(text),
            screenshot: self.evidence.screenshots.last().map(|s| s.name.clone()),
        });
    }

    async fn action(
        &mut self,
        plan: &Prepared,
        request: Dispatch,
        reviews: &mut Vec<Review>,
        timeout: Duration,
    ) -> Result<Completion, Box<Failure>> {
        let line = request.line;
        let result = match request.action {
            Action::Review(question) => {
                self.review(reviews, &question);
                Value::Null
            }
            Action::File { path, contents } => self.write_file(&path, &contents)?,
            Action::Snapshot { name, value } => {
                let text = match value {
                    Value::String(text) => text,
                    other => serde_json::to_string_pretty(&other)
                        .map_err(|_| self.failure(line, "Invalid snapshot"))?,
                };
                self.snapshot(line, &name, &text)?;
                Value::Null
            }
            Action::Drive {
                driver,
                operation,
                arguments,
            } => self.drive(driver, &operation, arguments, timeout).await?,
            Action::McpStart { argv } => {
                self.start(
                    line,
                    Kind::Mcp,
                    Launch {
                        argv,
                        env: request.env,
                        ..Launch::default()
                    },
                )
                .await?;
                Value::Null
            }
            Action::Mcp {
                connection: None,
                tool,
                arguments,
            } => {
                let exchange = self
                    .act(
                        line,
                        Kind::Mcp,
                        json!({
                            "action": "mcp_call",
                            "tool": tool, "arguments": arguments,
                            "timeoutMs": timeout.as_millis()
                        }),
                    )
                    .await?;
                return Ok(requests::exchange(exchange));
            }
            Action::McpRequest { method, params } => {
                let exchange = self
                    .act(
                        line,
                        Kind::Mcp,
                        json!({
                            "action": "mcp_request",
                            "method": method, "params": params,
                            "timeoutMs": timeout.as_millis()
                        }),
                    )
                    .await?;
                return Ok(requests::exchange(exchange));
            }
            Action::Mcp {
                connection: Some(alias),
                tool,
                arguments,
            } => {
                return Ok(
                    requests::mcp(&plan.connections, &alias, &tool, arguments, timeout).await,
                );
            }
            Action::Http {
                connection,
                method,
                body,
            } => {
                return Ok(requests::http(
                    plan.connections.clone(),
                    connection,
                    &method,
                    body,
                    timeout,
                )
                .await);
            }
            Action::Run { .. }
            | Action::Script { .. }
            | Action::Agent { .. }
            | Action::Approve(_) => {
                unreachable!("handled before dispatch")
            }
        };
        Ok(Completion::Success(result))
    }
}
