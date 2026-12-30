use super::super::engine::Budget;
use super::{Attempt, Backend, Error, Failure, Operation, Request, Value, parse};
use crate::opencode::workers::child_id;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(in super::super) struct Session<'a> {
    backend: &'a mut dyn Backend,
    children: BTreeMap<String, bool>,
    issued: usize,
    limited: bool,
}

struct Pending {
    slot: usize,
    id: usize,
    request: Request,
    retry: u8,
    correction: u8,
}

impl Pending {
    fn attempt(&self) -> Attempt<'_> {
        Attempt {
            id: self.id,
            request: &self.request,
            retry: self.retry,
            correction: self.correction,
        }
    }
    fn generates(&self) -> bool {
        self.request.prompt.is_some() || self.request.operation == Operation::Start
    }
    fn retry(&mut self) -> bool {
        if self.retry == self.request.retries {
            return false;
        }
        self.retry += 1;
        self.correction = 0;
        true
    }
    fn correct(&mut self) -> bool {
        let max = if self.request.operation == Operation::Llm {
            2
        } else {
            1
        };
        if self.correction == max {
            return self.retry();
        }
        self.correction += 1;
        true
    }
}

impl<'a> Session<'a> {
    pub(in super::super) fn new(backend: &'a mut dyn Backend) -> Self {
        Self {
            backend,
            children: BTreeMap::new(),
            issued: 0,
            limited: false,
        }
    }

    fn enqueue(&mut self, slot: usize, input: &Value, queue: &mut VecDeque<Pending>) {
        let Some(request) = parse(input) else { return };
        if let Some(child) = request.child.as_ref() {
            match self.children.get(child) {
                Some(true) => {}
                Some(false) if request.operation == Operation::Close => {}
                _ => return,
            }
        }
        // An initial call was already charged to the script's finite budget.
        self.issued += 1;
        let pending = Pending {
            slot,
            id: self.issued,
            request,
            retry: 0,
            correction: 0,
        };
        if (self.limited && pending.generates()) || !self.backend.approve(pending.attempt()) {
            return;
        }
        if matches!(
            pending.request.operation,
            Operation::Stop | Operation::Close
        ) {
            queue.retain(|item| {
                item.request.operation != Operation::Ask
                    || item.request.child != pending.request.child
            });
        }
        queue.push_back(pending);
    }

    // Serialize requests for one handle. Preserve script order between
    // independent handles and make each available to the same host batch.
    fn ready(&self, queue: &mut VecDeque<Pending>, replies: &mut [Value]) -> Vec<Pending> {
        let mut batch = Vec::new();
        let mut taken = BTreeSet::new();
        for _ in 0..queue.len() {
            let Some(item) = queue.pop_front() else { break };
            if self.limited && item.generates() {
                continue;
            }
            if let Some(child) = &item.request.child {
                if self.children.get(child) != Some(&true) {
                    if item.request.operation == Operation::Close {
                        replies[item.slot] = json!({"ok":true,"value":null});
                    }
                    continue;
                }
                if !taken.insert(child.clone()) {
                    queue.push_back(item);
                    continue;
                }
            }
            batch.push(item);
        }
        batch
    }

    pub(in super::super) fn dispatch(
        &mut self,
        requests: Vec<(usize, Value)>,
        budget: &mut Budget<'_>,
        replies: &mut [Value],
    ) -> Result<(), Error> {
        let mut queue = VecDeque::new();
        for (slot, input) in requests {
            budget.charge(0)?;
            self.enqueue(slot, &input, &mut queue);
        }
        while !queue.is_empty() {
            let batch = self.ready(&mut queue, replies);
            if batch.is_empty() {
                break;
            }
            budget.charge(0)?;
            let attempts = batch.iter().map(Pending::attempt).collect::<Vec<_>>();
            let results = self
                .backend
                .dispatch(&attempts, budget.deadline, budget.cancel)?;
            if results.len() != batch.len() {
                return Err(Error::Backend);
            }
            self.limited |= results
                .iter()
                .any(|outcome| matches!(outcome, Err(Failure::Limit)));
            let mut retry = Vec::new();
            for (mut item, result) in batch.into_iter().zip(results) {
                budget.charge(0)?;
                let repeat = match result {
                    Ok(value) => self.deliver(&mut item, value, replies)?,
                    Err(Failure::Retryable) => item.retry(),
                    Err(Failure::Failed | Failure::Limit) => false,
                };
                if repeat && !self.limited {
                    budget.reserve(1)?;
                    if self.backend.approve(item.attempt()) {
                        retry.push(item);
                    }
                }
            }
            for item in retry.into_iter().rev() {
                queue.push_front(item);
            }
        }
        Ok(())
    }

    fn deliver(
        &mut self,
        item: &mut Pending,
        value: Value,
        replies: &mut [Value],
    ) -> Result<bool, Error> {
        let request = &item.request;
        let result = match request.operation {
            Operation::Start => {
                let id = value.as_str().ok_or(Error::Backend)?;
                child_id(id).map_err(|_| Error::Backend)?;
                if self.children.insert(id.into(), true).is_some() {
                    return Err(Error::Backend);
                }
                value
            }
            Operation::Stop | Operation::Close => {
                if !value.is_null() {
                    return Err(Error::Backend);
                }
                if request.operation == Operation::Close {
                    let child = request.child.as_ref().ok_or(Error::Backend)?;
                    *self.children.get_mut(child).ok_or(Error::Backend)? = false;
                }
                value
            }
            Operation::Jobs if value.is_array() => value,
            Operation::Jobs => return Err(Error::Backend),
            Operation::Ask | Operation::Agent | Operation::Llm => {
                if let Some(output) = &request.output {
                    match output.check(&value) {
                        Ok(answer) => answer.clone(),
                        Err(_) => return Ok(item.correct()),
                    }
                } else if request.operation == Operation::Llm
                    && value.as_str().is_some_and(|s| s.trim().is_empty())
                {
                    // A bare empty response contains no retry authorization.
                    return Ok(false);
                } else if value.is_string() {
                    value
                } else {
                    return Err(Error::Backend);
                }
            }
        };
        replies[item.slot] = json!({"ok":true,"value":result});
        Ok(false)
    }
}
