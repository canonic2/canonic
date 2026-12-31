//! Expand reviewed commands locally and deliver one durable prompt.
//! Use the native command endpoint instead when the server owns expansion.
use super::{
    Action, Delivery, Error, Input, Journal, Request, Response, Session, Value, json,
    subagent::Child,
};
use crate::opencode::{
    commands::Plan,
    definitions::{Catalog, Invalid},
    roles::Model,
};

/// Caller-authored prompt inputs. Attachments use the native input shapes.
/// Only the host decides which references may be disclosed to each agent.
pub struct Composer<'a> {
    pub message: &'a str,
    pub delivery: Delivery,
    pub resume: bool,
    pub attachments: Value,
}

pub struct Background<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub max_depth: usize,
}

pub struct Command<'s, 'a> {
    parent: &'s Session<'a>,
    plan: Plan,
    model: Value,
    composer: Composer<'s>,
    child: Option<Background<'s>>,
}

/// The parent snapshot remains unchanged. Refresh after any attempted
/// foreground command, including incomplete agent or model switches.
pub struct Run<'a> {
    pub child: Option<Child<'a>>,
    pub journal: Journal,
    pub receipt: Value,
}

fn validate(attachments: &Value) -> Result<(), Error> {
    for (group, values) in attachments.as_object().ok_or(Error::Parameters)? {
        crate::opencode::attachments::command::validate_group(group, values)
            .map_err(|_| Error::Parameters)?;
    }
    Ok(())
}

impl<'a> Session<'a> {
    /// Send a reviewed native command once, wait for the session to
    /// settle, then read its newest messages. Hold a session lease and
    /// review the snapshot before attributing any reply to this call.
    /// Commands can complete without a model turn or a new message.
    ///
    /// # Errors
    /// Rejects missing arguments or routes before sending. A failure
    /// after dispatch requires reconciliation before resubmission.
    pub fn command_turn(
        &self,
        body: Value,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        if body["name"]
            .as_str()
            .is_none_or(|name| name.trim().is_empty())
            || !body["text"].is_string()
        {
            return Err(Error::Parameters);
        }
        let post = super::operation(
            self.request("session.command", &[], vec![], Some(body))?,
            "POST",
        )?;
        let wait = super::operation(
            self.request("experimental.session.wait", &[], vec![], None)?,
            "POST",
        )?;
        let read = super::operation(
            self.request(
                "session.message.list",
                &[],
                vec![("order".into(), "desc".into())],
                None,
            )?,
            "GET",
        )?;
        super::empty(&send(post)?)?;
        super::empty(&send(wait)?)?;
        let result = send(read)?.json()?;
        if !result["data"].is_array() {
            return Err(Error::Response);
        }
        Ok(result)
    }

    /// Bind a command to this snapshot and exactly one destination.
    /// Supply a child only for a background route. Refresh the snapshot
    /// and rebuild the plan if the host observes a configuration change.
    ///
    /// # Errors
    /// Refuses missing roles, malformed routing, invalid attachment groups,
    /// extra prompt fields, invalid message IDs or a conflicting destination.
    pub fn prepare_command<'s>(
        &'s self,
        agents: &Catalog,
        name: &str,
        args: &str,
        composer: Composer<'s>,
        child: Option<Background<'s>>,
    ) -> Result<Command<'s, 'a>, Error> {
        validate(&composer.attachments)?;
        let current = self.info()["agent"].as_str().ok_or(Error::Parameters)?;
        let plan =
            Plan::prepare(agents, name, args, current, None).map_err(|_| Error::Parameters)?;
        if plan.background != child.is_some()
            || !composer.message.starts_with("msg_")
            || !super::super::segment(composer.message)
            || child.as_ref().is_some_and(|c| {
                !c.id.starts_with("ses")
                    || !super::super::segment(c.id)
                    || c.id == self.id()
                    || c.max_depth == 0
                    || c.title.trim().is_empty()
            })
        {
            return Err(Error::Parameters);
        }
        let model = if let Some(explicit) = &plan.model {
            Model::parse(&json!(explicit))
                .map_err(|_| Error::Parameters)?
                .reference()
        } else {
            super::inherited(self)?
        };
        Ok(Command {
            parent: self,
            plan,
            model,
            composer,
            child,
        })
    }
}

impl<'a> Command<'_, 'a> {
    #[must_use]
    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    #[must_use]
    pub fn model(&self) -> Option<&Value> {
        (!self.model.is_null()).then_some(&self.model)
    }

    #[must_use]
    pub fn composer(&self) -> &Composer<'_> {
        &self.composer
    }

    #[must_use]
    pub fn background(&self) -> Option<&Background<'_>> {
        self.child.as_ref()
    }

    fn check_parent(
        &self,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        if let Some(child) = &self.child {
            self.parent.ancestry(child.id, child.max_depth, &mut send)?;
        } else {
            let fresh = self.parent.api.open_session(self.parent.id(), send)?;
            super::unchanged(self.parent, &fresh)?;
        }
        Ok(())
    }

    /// Authorize and atomically claim this invocation before any shell
    /// command or server action. Use a trusted runner and an exclusive
    /// session lease. Claim the prompt journal separately before sending.
    /// A child command can explicitly select a primary role.
    ///
    /// # Errors
    /// A failure can follow external effects. Reconcile both claims, the
    /// destination session and any attempted switches before proceeding.
    pub fn dispatch(
        self,
        admit: impl FnOnce(&Self) -> bool,
        execute: impl FnMut(&str) -> Result<String, Invalid>,
        claim: impl FnOnce(&Journal) -> bool,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<Run<'a>, Error> {
        if !admit(&self) {
            return Err(Error::Parameters);
        }
        self.check_parent(&mut send)?;
        let Self {
            parent,
            plan,
            model,
            composer,
            child,
        } = self;
        let agent = plan.agent.clone();
        let text = plan
            .render(|_| true, execute)
            .map_err(|_| Error::Parameters)?;
        let child = if let Some(dest) = child {
            let mut body =
                json!({"id":dest.id,"parentID":parent.id(),"agent":agent,"title":dest.title});
            if !model.is_null() {
                body["model"] = model.clone();
            }
            let session = parent.api.create_session(body, &mut send)?;
            Some(parent.bind_created(session, &agent, &model)?)
        } else {
            let _ = switch(parent, &agent, &model, &mut send)?;
            None
        };
        let target = child.as_ref().map_or(parent, Child::session);
        let mut body = composer.attachments;
        body["id"] = composer.message.into();
        body["text"] = json!(text);
        body["delivery"] = json!(composer.delivery);
        body["resume"] = composer.resume.into();
        let (journal, receipt) = target.submission(Input::User, body)?.submit(claim, send)?;
        if receipt["payload"]["text"] != text || receipt["delivery"] != composer.delivery.wire() {
            return Err(Error::Response);
        }
        Ok(Run {
            child,
            journal,
            receipt,
        })
    }
}

pub(super) fn switch<'a>(
    parent: &Session<'a>,
    agent: &str,
    model: &Value,
    mut send: impl FnMut(Request) -> Result<Response, Error>,
) -> Result<Option<Session<'a>>, Error> {
    let update = parent.info()["agent"] != agent;
    let change = !super::same_model(&parent.info()["model"], model);
    if update {
        parent.apply(Action::SwitchAgent(agent), &mut send)?;
    }
    if change {
        parent.apply(Action::SwitchModel(model.clone()), &mut send)?;
    }
    if update || change {
        let fresh = parent.api.open_session(parent.id(), send)?;
        super::verify(parent, &fresh, &json!(agent), model)?;
        return Ok(Some(fresh));
    }
    Ok(None)
}
