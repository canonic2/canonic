//! Opt-in native tool input, role changes and chat model overrides.
use super::{
    Child, Claim, Delivery, Error, Input, Journal, Options, Request, Response, Session, Task,
    Value, eligible, identifier, json, valid,
};
use crate::opencode::{
    models::{Binding, Resolved, Selection},
    roles::Model,
};

/// A model proposal has no credential, account selection or launch rights.
pub struct Invocation {
    task: Task,
    model: Option<Value>,
}

/// A follow-up must name the expected prior role even when switching.
/// Supply a freshly resolved model only for an explicit override.
pub struct Route<'a> {
    pub previous: Option<&'a str>,
    pub selected: Option<&'a Resolved<'a>>,
    pub delivery: Delivery,
    pub resume: bool,
}

impl Invocation {
    #[must_use]
    pub fn schema() -> Value {
        let mut input = Task::schema();
        input["properties"]["sessionID"] = json!({"type":"string"});
        input["properties"]["model"] = json!({"type":"string"});
        input
    }

    /// Normalize empty optional strings at the tool boundary. Reject
    /// nulls, unknown fields and malformed provider/model references.
    ///
    /// # Errors
    /// Refuses invalid input before consulting an account or session.
    pub fn parse(mut value: Value) -> Result<Self, Error> {
        let input = value.as_object_mut().ok_or(Error::Parameters)?;
        for field in ["sessionID", "model"] {
            if input.get(field).is_some_and(|v| v == "") {
                input.remove(field);
            }
        }
        let model = input.remove("model");
        if let Some(raw) = &model {
            if !raw.is_string() {
                return Err(Error::Parameters);
            }
            Model::parse(raw).map_err(|_| Error::Parameters)?;
        }
        Ok(Self {
            task: Task::parse(value)?,
            model,
        })
    }

    #[must_use]
    pub fn task(&self) -> &Task {
        &self.task
    }

    /// Resolve this proposal against the application's current policy and
    /// inventory. A missing proposal leaves the role and session in control.
    #[must_use]
    pub fn selection<'a>(&'a self, binding: Binding<'a>) -> Option<Selection<'a>> {
        let model = Model::parse(self.model.as_ref()?).ok()?;
        Some(Selection {
            provider: model.provider,
            model: model.id,
            variant: model.variant,
            binding,
        })
    }

    /// Authorize the target and atomically reserve the invocation before
    /// any session request. Hold an exclusive lease over the parent and
    /// child. Claim creation and the prompt separately. The host chooses
    /// whether to resume immediately or start its own background job.
    ///
    /// # Errors
    /// Refuses a stale role, unconfirmed switch or mismatched override.
    /// After an error reconcile any partial changes before new work.
    pub fn dispatch<'a>(
        &self,
        parent: &Session<'a>,
        options: &Options<'_>,
        route: &Route<'_>,
        admit: impl FnOnce(&Self, &Route<'_>) -> bool,
        claim: impl FnMut(Claim<'_>) -> bool,
        send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<(Child<'a>, Journal), Error> {
        let selected = match (&self.model, route.selected) {
            (None, None) => None,
            (Some(raw), Some(resolved)) => {
                let expected = Model::parse(raw)
                    .map_err(|_| Error::Parameters)?
                    .reference();
                if resolved.model["enabled"] != true
                    || resolved.model.get("type").is_some_and(|t| t != "chat")
                    || resolved.reference().map_err(|_| Error::Parameters)? != expected
                {
                    return Err(Error::Parameters);
                }
                Some(expected)
            }
            _ => return Err(Error::Parameters),
        };
        let plan = Plan {
            previous: route.previous,
            selected,
            delivery: route.delivery,
            resume: route.resume,
            native: true,
        };
        plan.run(
            parent,
            &self.task,
            options,
            || admit(self, route),
            claim,
            send,
        )
    }
}

pub(super) struct Plan<'a> {
    previous: Option<&'a str>,
    selected: Option<Value>,
    delivery: Delivery,
    resume: bool,
    native: bool,
}

impl<'s> Plan<'s> {
    pub(super) fn standard(task: &'s Task) -> Self {
        let follow = task.session.is_some();
        Self {
            previous: follow.then_some(task.agent.as_str()),
            selected: None,
            delivery: if follow {
                Delivery::Steer
            } else {
                Delivery::Queue
            },
            resume: true,
            native: false,
        }
    }

    pub(super) fn run<'a>(
        self,
        parent: &Session<'a>,
        task: &Task,
        options: &Options<'_>,
        approve: impl FnOnce() -> bool,
        mut claim: impl FnMut(Claim<'_>) -> bool,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<(Child<'a>, Journal), Error> {
        let agent = options.agents.agent(&task.agent).ok_or(Error::Parameters)?;
        if !valid(&task.agent)
            || !eligible(agent)
            || !valid(&task.description)
            || !valid(&task.prompt)
            || !identifier(options.message, "msg_")
            || !identifier(options.child, "ses")
            || task.session.is_some() != self.previous.is_some()
            || self.previous.is_some_and(|id| !valid(id))
            || task
                .session
                .as_deref()
                .is_some_and(|id| id != options.child)
        {
            return Err(Error::Parameters);
        }
        let model = if self.selected.is_some() || self.previous == Some(task.agent.as_str()) {
            self.selected
        } else {
            agent
                .get("model")
                .map(|v| {
                    Model::parse(v)
                        .map(Model::reference)
                        .map_err(|_| Error::Parameters)
                })
                .transpose()?
        };
        if !approve() {
            return Err(Error::Parameters);
        }
        parent.ancestry(options.child, options.max_depth, &mut send)?;
        let child = if let Some(previous) = self.previous {
            let child = parent.child(options.child, previous, &mut send)?;
            let current = child.session.info();
            let target = model.as_ref().unwrap_or(&current["model"]);
            if let Some(fresh) =
                super::super::command::switch(&child.session, &task.agent, target, &mut send)?
            {
                parent.bind_child(fresh, &task.agent)?
            } else {
                child
            }
        } else {
            let mut body = json!({"id":options.child,"parentID":parent.id(),"title":task.description,"agent":task.agent});
            let model = if let Some(model) = model {
                model
            } else {
                let mut inherited = super::super::inherited(parent)?;
                if self.native && inherited["variant"] == "persistent" {
                    inherited = json!({"providerID":inherited["providerID"],"id":inherited["id"]});
                }
                inherited
            };
            if !model.is_null() {
                body["model"] = model.clone();
            }
            if !claim(Claim::Create {
                parent: parent.id(),
                body: &body,
            }) {
                return Err(Error::Parameters);
            }
            let session = parent.api.create_session(body, &mut send)?;
            parent.bind_created(session, &task.agent, &model)?
        };
        let submission = child.session.submission(
            Input::User,
            json!({"id":options.message,"text":task.prompt,"delivery":self.delivery,"resume":self.resume}),
        )?;
        let (journal, receipt) =
            submission.submit(|journal| claim(Claim::Prompt(journal)), send)?;
        if receipt["payload"]["text"] != task.prompt || receipt["delivery"] != self.delivery.wire()
        {
            return Err(Error::Response);
        }
        Ok((child, journal))
    }
}
