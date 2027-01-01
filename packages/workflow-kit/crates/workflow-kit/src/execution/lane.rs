//! A lane owns one lexical block. Only explicit parallel branches can
//! have more than one outstanding effect.
use super::{Completion, Context, Dispatch, Failure, FailureKind};
use crate::action::Action;
use crate::plan::{Block, Kind, Step, bind};
use crate::template::Environment;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) enum Progress {
    Dispatch(Box<Dispatch>),
    Waiting(Option<u64>),
    Done(Value),
}

pub(super) struct Lane {
    body: Arc<Block>,
    index: usize,
    env: Environment,
    state: State,
}

enum State {
    Ready,
    Wait(u64),
    Retry {
        at: u64,
        attempt: u32,
    },
    Sent {
        ticket: u64,
        deadline: Option<u64>,
        attempt: u32,
        approval: bool,
    },
    Child(Box<Lane>),
    Loop {
        remaining: std::vec::IntoIter<Value>,
        child: Option<Box<Lane>>,
        results: Vec<Value>,
    },
    Parallel(Vec<Branch>),
}

enum Branch {
    Running(Box<Lane>),
    Done(Value),
}

impl State {
    fn children(&self) -> impl Iterator<Item = &Lane> {
        let (single, many) = match self {
            Self::Child(lane)
            | Self::Loop {
                child: Some(lane), ..
            } => (Some(lane.as_ref()), &[][..]),
            Self::Parallel(branches) => (None, branches.as_slice()),
            _ => (None, &[][..]),
        };
        single
            .into_iter()
            .chain(many.iter().filter_map(|branch| match branch {
                Branch::Running(lane) => Some(lane.as_ref()),
                Branch::Done(_) => None,
            }))
    }
}

impl Lane {
    pub(super) fn new(body: Arc<Block>, env: Environment) -> Self {
        Self {
            body,
            index: 0,
            env,
            state: State::Ready,
        }
    }

    pub(super) fn outstanding(&self, out: &mut Vec<u64>) {
        if let State::Sent { ticket, .. } = self.state {
            out.push(ticket);
        }
        for lane in self.state.children() {
            lane.outstanding(out);
        }
    }

    pub(super) fn next_deadline(&self) -> Option<u64> {
        if let State::Sent { deadline, .. } = self.state {
            return deadline;
        }
        self.state.children().filter_map(Self::next_deadline).min()
    }

    pub(super) fn expired(&self, now: u64) -> Option<Failure> {
        if let State::Sent {
            deadline: Some(deadline),
            ..
        } = self.state
            && now >= deadline
        {
            return Some(
                self.body.steps[self.index].fault(FailureKind::TimedOut, "step deadline reached"),
            );
        }
        self.state.children().find_map(|lane| lane.expired(now))
    }

    pub(super) fn pending(&mut self, id: u64) -> Option<&mut Self> {
        if matches!(self.state,State::Sent{ticket,..} if ticket==id) {
            return Some(self);
        }
        match &mut self.state {
            State::Child(lane)
            | State::Loop {
                child: Some(lane), ..
            } => lane.pending(id),
            State::Parallel(branches) => branches.iter_mut().find_map(|branch| match branch {
                Branch::Running(lane) => lane.pending(id),
                Branch::Done(_) => None,
            }),
            _ => None,
        }
    }

    fn record(
        &mut self,
        ctx: &mut Context,
        step: &Step,
        result: Value,
        error: Option<String>,
    ) -> Result<(), Failure> {
        if error.is_none()
            && let Some(contract) = &step.output
            && let Err(problems) = contract.check(&result)
        {
            return Err(step.invalid(format!(
                "step returned an unexpected result: {}",
                problems.join("; ")
            )));
        }
        let mut value = json!({"ok":error.is_none()});
        value["error"] = error.into();
        value["result"] = result;
        ctx.charge(&value).map_err(|e| step.invalid(e))?;
        self.env.results.insert(step.id.clone(), Arc::new(value));
        self.index += 1;
        self.state = State::Ready;
        Ok(())
    }

    pub(super) fn finish(&mut self, ctx: &mut Context, result: Completion) -> Result<(), Failure> {
        let body = self.body.clone();
        let step = &body.steps[self.index];
        let policy = step.action();
        let State::Sent {
            attempt, approval, ..
        } = std::mem::replace(&mut self.state, State::Ready)
        else {
            unreachable!()
        };
        match result {
            Completion::Approved if approval => self.record(ctx, step, Value::Bool(true), None),
            Completion::Success(value) if !approval => self.record(ctx, step, value, None),
            Completion::Failure(FailureKind::Transient, _)
                if !approval && attempt < policy.retry.attempts =>
            {
                let factor = u64::from(policy.retry.backoff).saturating_pow(attempt - 1);
                let delay = policy.retry.delay_ms.saturating_mul(factor).min(3_600_000);
                self.state = State::Retry {
                    at: ctx.now.saturating_add(delay),
                    attempt: attempt + 1,
                };
                Ok(())
            }
            Completion::Failure(FailureKind::Failed | FailureKind::Transient, message)
                if policy.continue_on_error && !approval =>
            {
                self.record(ctx, step, Value::Null, Some(message))
            }
            Completion::Failure(kind, message) => Err(step.fault(kind, message)),
            _ => Err(step.fault(
                FailureKind::Denied,
                "approval receipt did not match this action",
            )),
        }
    }

    fn dispatch(
        &mut self,
        ctx: &mut Context,
        step: &Step,
        attempt: u32,
    ) -> Result<Progress, Failure> {
        let policy = step.action();
        let effect = &policy.effect;
        let (action, env) = effect.resolve(&self.env).map_err(|e| step.invalid(e))?;
        let ticket = ctx.next_ticket;
        ctx.next_ticket += 1;
        let approval = matches!(action, Action::Approve(_));
        let deadline_ms = if approval {
            None
        } else {
            Some(
                ctx.now
                    .checked_add(policy.timeout_ms)
                    .ok_or_else(|| step.invalid("clock overflow"))?,
            )
        };
        self.state = State::Sent {
            ticket,
            deadline: deadline_ms,
            attempt,
            approval,
        };
        Ok(Progress::Dispatch(Box::new(Dispatch {
            ticket,
            step: step.id.clone(),
            line: step.line,
            description: step.description.clone(),
            attempt,
            deadline_ms,
            action,
            env,
            secret_env: effect.secrets.clone(),
            output: step.output.clone(),
        })))
    }

    fn begin(&mut self, ctx: &mut Context, step: &Step) -> Result<Option<Progress>, Failure> {
        ctx.remaining = ctx
            .remaining
            .checked_sub(1)
            .ok_or_else(|| step.invalid("step limit exceeded"))?;
        let invalid = |e| step.invalid(e);
        match &step.kind {
            Kind::Action(_) => return self.dispatch(ctx, step, 1).map(Some),
            Kind::Wait(delay) => self.state = State::Wait(ctx.now.saturating_add(*delay)),
            Kind::Set(t) => self.record(ctx, step, t.eval(&self.env).map_err(invalid)?, None)?,
            Kind::Assert(test) => {
                if !test.test(&self.env).map_err(invalid)? {
                    return Err(step.fault(FailureKind::Failed, "assertion failed"));
                }
                self.record(ctx, step, Value::Bool(true), None)?;
            }
            Kind::If(test, yes, no) => {
                let branch = if test.test(&self.env).map_err(invalid)? {
                    Some(yes)
                } else {
                    no.as_ref()
                };
                if let Some(branch) = branch {
                    self.state =
                        State::Child(Box::new(Self::new(branch.clone(), self.env.clone())));
                } else {
                    self.record(ctx, step, Value::Null, None)?;
                }
            }
            Kind::Each(items, _, _) => {
                let value = items.eval(&self.env).map_err(invalid)?;
                ctx.charge(&value).map_err(invalid)?;
                let Value::Array(values) = value else {
                    return Err(step.invalid("for_each needs an array"));
                };
                if values.len() > ctx.remaining {
                    return Err(step.invalid("loop exceeds the step limit"));
                }
                self.state = State::Loop {
                    remaining: values.into_iter(),
                    child: None,
                    results: Vec::new(),
                };
            }
            Kind::Call(name, args) => {
                let function = &ctx.workflow.functions[name];
                let Value::Object(values) = args.eval(&self.env).map_err(invalid)? else {
                    return Err(step.invalid("expected arguments"));
                };
                let inputs = Value::Object(bind(&function.inputs, values).map_err(invalid)?);
                ctx.charge(&inputs).map_err(invalid)?;
                let env = Environment {
                    inputs: Arc::new(inputs),
                    ..Environment::default()
                };
                self.state = State::Child(Box::new(Self::new(function.body.clone(), env)));
            }
            Kind::Parallel(blocks) => {
                if ctx.lanes + blocks.len() > 64 {
                    return Err(step.invalid("parallel branch limit exceeded"));
                }
                ctx.lanes += blocks.len();
                self.state = State::Parallel(
                    blocks
                        .iter()
                        .map(|body| {
                            Branch::Running(Box::new(Self::new(body.clone(), self.env.clone())))
                        })
                        .collect(),
                );
            }
        }
        Ok(None)
    }

    pub(super) fn poll(&mut self, ctx: &mut Context, depth: u8) -> Result<Progress, Failure> {
        let body = self.body.clone();
        if depth > 32 {
            return Err(body.steps[0].invalid("call and block nesting limit exceeded"));
        }
        while let Some(step) = body.steps.get(self.index) {
            let value = match &mut self.state {
                State::Ready => {
                    if let Some(progress) = self.begin(ctx, step)? {
                        return Ok(progress);
                    }
                    continue;
                }
                State::Wait(until) if *until <= ctx.now => Value::Null,
                State::Retry { at, attempt } if *at <= ctx.now => {
                    let attempt = *attempt;
                    return self.dispatch(ctx, step, attempt);
                }
                State::Sent { deadline, .. } => return Ok(Progress::Waiting(*deadline)),
                State::Wait(deadline) | State::Retry { at: deadline, .. } => {
                    return Ok(Progress::Waiting(Some(*deadline)));
                }
                State::Child(lane) => match lane.poll(ctx, depth + 1)? {
                    Progress::Done(value) => value,
                    other => return Ok(other),
                },
                State::Loop {
                    remaining,
                    child,
                    results,
                } => {
                    let Kind::Each(_, name, block) = &step.kind else {
                        unreachable!()
                    };
                    if let Some(active) = child {
                        match active.poll(ctx, depth + 1)? {
                            Progress::Done(value) => results.push(value),
                            other => return Ok(other),
                        }
                        *child = None;
                    }
                    if let Some(item) = remaining.next() {
                        let mut env = self.env.clone();
                        env.locals.insert(name.clone(), Arc::new(item));
                        *child = Some(Box::new(Self::new(block.clone(), env)));
                        continue;
                    }
                    Value::Array(std::mem::take(results))
                }
                State::Parallel(branches) => {
                    let mut wake = None;
                    let mut parked = false;
                    for branch in branches.iter_mut() {
                        if let Branch::Running(lane) = branch {
                            match lane.poll(ctx, depth + 1)? {
                                Progress::Done(value) => *branch = Branch::Done(value),
                                Progress::Waiting(None) => parked = true,
                                Progress::Waiting(Some(t)) => {
                                    wake = Some(wake.unwrap_or(u64::MAX).min(t));
                                }
                                other => return Ok(other),
                            }
                        }
                    }
                    if parked || wake.is_some() {
                        return Ok(Progress::Waiting(wake));
                    }
                    ctx.lanes -= branches.len();
                    Value::Array(
                        branches
                            .drain(..)
                            .map(|b| match b {
                                Branch::Done(value) => value,
                                Branch::Running(_) => unreachable!(),
                            })
                            .collect(),
                    )
                }
            };
            self.record(ctx, step, value, None)?;
        }
        let last = body.steps.last().expect("validated nonempty block");
        let value = if let Some(outputs) = &body.outputs {
            let value = outputs.eval(&self.env).map_err(|e| last.invalid(e))?;
            ctx.charge(&value).map_err(|e| last.invalid(e))?;
            value
        } else {
            self.env.results[&last.id]["result"].clone()
        };
        Ok(Progress::Done(value))
    }
}
