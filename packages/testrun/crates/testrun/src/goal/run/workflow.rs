//! Run an admitted workflow with suite isolation, approvals and evidence.
mod drive;
pub(super) mod files;

use super::{Failure, Kind, Launch, Review, Runner};
use crate::goal::workflow::Prepared;
use canonic_workflow_kit::runner::{
    Error, Host, Outcome, Work, connections,
    programs::{Program, Report},
};
use canonic_workflow_kit::{Action, Completion, Dispatch};
use serde_json::{Value, json};
use std::io::Write;
use tokio::{sync::watch, time::Instant};

pub(in crate::goal) use drive::check_driver;

pub(in crate::goal) fn engine(
    name: Option<String>,
) -> Result<crate::browser::contract::Engine, serde_json::Error> {
    let name = name.as_deref().unwrap_or("chrome");
    serde_json::from_value(Value::String(
        name.strip_prefix("browser.").unwrap_or(name).to_owned(),
    ))
}

pub(super) type Programs = canonic_workflow_kit::runner::Runner<Job>;

pub(super) enum Job {
    Program(Box<crate::error::Result<Report>>),
    Receipt(Completion),
}

struct Suite<'a, 'b> {
    runner: &'a mut Runner<'b>,
    plan: &'a Prepared,
    reviews: &'a mut Vec<Review>,
}

impl Host for Suite<'_, '_> {
    type Job = Job;
    type Error = Box<Failure>;

    fn exclusive(&self, action: &Action) -> bool {
        // The current page, files, app and interactive sessions are shared.
        !matches!(
            action,
            Action::Run { .. } | Action::Script { .. } | Action::Agent { .. }
        )
    }

    async fn dispatch(
        &mut self,
        mut request: Dispatch,
        deadline: Option<Instant>,
        cancelled: watch::Receiver<bool>,
    ) -> Result<Work<Job>, Self::Error> {
        let runner = &mut *self.runner;
        let line = request.line;
        runner.line = line;
        runner.showing = super::Showing::Nothing;
        let limit = Instant::from_std(runner.deadline);
        let deadline = deadline.unwrap_or(limit).min(limit);
        for (name, alias) in &request.secret_env {
            let secret = self
                .plan
                .values
                .get(&format!("secrets.{alias}"))
                .map_err(|e| runner.failure(line, e))?;
            request.env.insert(name.clone(), secret);
        }
        match request.action {
            Action::Run { .. } | Action::Script { .. } => {
                let program = Program::prepare(
                    request.action,
                    &runner.context().root_path,
                    &self.plan.scripts,
                )
                .map_err(|error| runner.failure(line, error))?;
                let launch = runner
                    .prepare_command(line, program.argv(), request.env)
                    .await?;
                Ok(Work::Pending(Box::pin(async move {
                    Job::Program(Box::new(program.execute(launch, deadline, cancelled).await))
                })))
            }
            Action::Agent {
                agent,
                prompt,
                input,
            } => {
                let question = self
                    .plan
                    .agents
                    .as_ref()
                    .and_then(|agents| agents.question(&agent, &prompt, &input, request.output))
                    .ok_or_else(|| runner.failure(line, "Agent unavailable"))?;
                Ok(Work::Pending(Box::pin(async move {
                    Job::Receipt(question.answer(deadline, cancelled).await)
                })))
            }
            Action::Http {
                connection,
                method,
                body,
            } => {
                let accounts = self.plan.connections.clone();
                Ok(Work::Pending(Box::pin(async move {
                    Job::Receipt(
                        connections::http(accounts, connection, &method, body, deadline, cancelled)
                            .await,
                    )
                })))
            }
            Action::Approve(question) => {
                runner.review(self.reviews, &question);
                Ok(Work::Stop)
            }
            _ => {
                runner.step_deadline = Some(deadline.into_std());
                runner
                    .action(self.plan, request, self.reviews, deadline)
                    .await
                    .map(Work::Complete)
            }
        }
    }

    fn finish(&mut self, line: usize, job: Job) -> Result<Completion, Self::Error> {
        self.runner.receipt(line, job)
    }
}

impl Runner<'_> {
    /// Returns false at an approval boundary. Nothing after that step was tested.
    pub(super) async fn run_workflow(
        &mut self,
        plan: &Prepared,
        reviews: &mut Vec<Review>,
        programs: &mut Programs,
    ) -> Result<bool, Box<Failure>> {
        let run = plan.start().map_err(|e| self.failure(e.line, e.message))?;
        let result = programs
            .drive(
                run,
                &mut Suite {
                    runner: self,
                    plan,
                    reviews,
                },
            )
            .await;
        self.step_deadline = None;
        match result {
            Ok(Outcome::Complete(_)) => Ok(true),
            Ok(Outcome::Stopped) => Ok(false),
            Err(Error::Host(failure)) => Err(failure),
            Err(Error::Step(e)) => Err(self.failure(e.line, e.to_string())),
            Err(Error::Engine(e)) => Err(self.failure(self.line, e.to_string())),
            Err(Error::AlreadyStarted) => Err(self.failure(self.line, "Workflow already started")),
        }
    }

    // Keep the failing command as the latest output for failure reporting.
    pub(super) fn cancelled_job(&mut self, line: usize, job: Job) {
        if let Job::Program(report) = job
            && let Ok(Report {
                argv, mut outcome, ..
            }) = *report
        {
            self.leftovers.append(&mut outcome.leftovers);
            self.record_command(line, &argv, &outcome);
        }
    }

    fn receipt(&mut self, line: usize, job: Job) -> Result<Completion, Box<Failure>> {
        self.line = line;
        let report = match job {
            Job::Receipt(answer) => return Ok(answer),
            Job::Program(report) => *report,
        };
        let Report {
            argv,
            mut outcome,
            completion,
        } = report.map_err(|e| self.failure(line, e.message))?;
        self.leftovers.append(&mut outcome.leftovers);
        self.finish_command(line, &argv, outcome)?;
        self.exit_checked = true;
        self.check_violations()?;
        Ok(completion)
    }

    fn write_file(&self, path: &str, contents: &str) -> Result<Value, Box<Failure>> {
        let fail = |_: std::io::Error| {
            self.failure(self.line, "Expected a new file under the working directory")
        };
        let mut output = files::open(&self.context().work(), path, true).map_err(fail)?;
        output.write_all(contents.as_bytes()).map_err(fail)?;
        Ok(Value::Null)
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
        deadline: Instant,
    ) -> Result<Completion, Box<Failure>> {
        let timeout = deadline.saturating_duration_since(Instant::now());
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
                return Ok(connections::exchange(exchange));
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
                return Ok(connections::exchange(exchange));
            }
            Action::Mcp {
                connection: Some(alias),
                tool,
                arguments,
            } => {
                return Ok(
                    connections::mcp(&plan.connections, &alias, &tool, arguments, deadline).await,
                );
            }
            Action::Http { .. }
            | Action::Run { .. }
            | Action::Script { .. }
            | Action::Agent { .. }
            | Action::Approve(_) => {
                unreachable!("handled before dispatch")
            }
        };
        Ok(Completion::Success(result))
    }
}
