//! Opt-in tools for directing other sessions on the same server.
//! The application serializes calls and authorizes every operation.
use super::{
    Check, Error, Resource, Session, Value, Workspace, directory, field, json, path_resource,
    session_check,
};
use crate::opencode::api::{
    segment,
    session::{self, Delivery, Input, Journal},
};
use crate::opencode::{definitions::Catalog, roles::Model};
use std::{cell::RefCell, collections::BTreeSet};

mod interrupt;
mod tools;
pub use tools::Tool;

/// Trusted parameters for one independent session. Resolve the default
/// agent and its visible catalog for the requested destination.
pub struct Create<'a> {
    pub id: &'a str,
    pub agents: &'a Catalog,
    pub default_agent: &'a str,
    pub inherit_model: bool,
    pub inherit_permissions: bool,
}

/// Set the depth to one to allow only root sessions to create and prompt.
/// Interrupts have separate bounds so callers can still stop deep jobs.
pub struct Options<'a> {
    pub max_depth: usize,
    /// Maximum size of each ancestry walk and interrupted subtree.
    pub max_sessions: usize,
    /// Maximum pages read per interrupted session.
    pub max_pages: usize,
    pub create: Option<Create<'a>>,
    /// Fresh inbox identity for a prompt, including an initial prompt.
    pub message: Option<&'a str>,
    /// Explicitly choose whether delivering a prompt should wake the agent.
    pub resume: bool,
}

pub enum Review<'a> {
    Create {
        check: Check<'a>,
        actor: &'a Value,
        body: &'a Value,
        prompt: Option<&'a str>,
        resume: bool,
    },
    Prompt {
        check: Check<'a>,
        actor: &'a Value,
        target: &'a Value,
        text: &'a str,
        delivery: Delivery,
        resume: bool,
    },
    /// Approve stopping this session and its subtree. Each descendant
    /// still needs selection and a separate claim before cancellation.
    Interrupt {
        check: Check<'a>,
        actor: &'a Value,
        target: &'a Value,
    },
}

pub enum Claim<'a> {
    Create(&'a Value),
    Prompt(&'a Journal),
    Interrupt(&'a Value),
}

pub trait Host: super::Host {
    /// Check the caller's grants and destination policy, including the
    /// model, account, permissions and any initial prompt. For interrupts
    /// include access to the child listing. Never log private inputs.
    fn allow(&mut self, review: Review<'_>) -> bool;
    /// Reserve each unique identity and persist enough state to reconcile
    /// uncertain writes. For interrupts, key by operation and session.
    fn claim(&mut self, claim: Claim<'_>) -> bool;
    /// Cancel only this session's jobs, suppressing completion notices.
    ///
    /// # Errors
    /// Fail if cancellation cannot be confirmed.
    fn cancel_jobs(&mut self, session: &str) -> Result<(), Error>;
}

/// Read the declared origin of a user message when rendering context,
/// compaction or generation. It is untrusted display metadata. Look up
/// the corresponding claim before relying on it for attribution.
#[must_use]
pub fn origin(message: &Value) -> Option<&str> {
    if message["role"] != "user" && message["type"] != "user" {
        return None;
    }
    message["metadata"]["sessionOrigin"]["sessionID"]
        .as_str()
        .filter(|id| id.starts_with("ses") && segment(id))
}

fn required(value: bool) -> Result<(), Error> {
    if value {
        Ok(())
    } else {
        Err(Error::Parameters)
    }
}

fn active(session: &Session<'_>) -> Result<(), Error> {
    if session.info()["time"].get("archived").is_some() {
        return Err(Error::Response);
    }
    Ok(())
}

fn message<'a>(options: &Options<'a>) -> Result<&'a str, Error> {
    options
        .message
        .filter(|id| id.starts_with("msg_") && segment(id))
        .ok_or(Error::Parameters)
}

impl Create<'_> {
    fn body(&self, actor: &Session<'_>, args: &Value, path: &str) -> Result<Value, Error> {
        let agent = args["agent"].as_str().unwrap_or(self.default_agent);
        required(self.agents.primary(Some(agent)) == Some(agent))?;
        let mut body = json!({"id":self.id,"location":{"directory":path},"agent":agent});
        if let Some(title) = args.get("title") {
            body["title"].clone_from(title);
        }
        if let Some(model) = args.get("model") {
            body["model"] = Model::parse(model)
                .map_err(|_| Error::Parameters)?
                .reference();
        } else if self.inherit_model {
            let model = session::inherited(actor)?;
            if !model.is_null() {
                body["model"] = model;
            }
        }
        if self.inherit_permissions
            && let Some(rules) = actor.info().get("permissions")
        {
            required(rules.is_array())?;
            body["permissions"].clone_from(rules);
        }
        Ok(body)
    }
}

/// Send only the reviewed text. The origin annotation belongs
/// to the message metadata, never the prompt body.
fn deliver(
    target: &Session<'_>,
    actor: &str,
    id: &str,
    text: &str,
    delivery: Delivery,
    resume: bool,
    host: &mut impl Host,
) -> Result<(), Error> {
    let metadata = json!({"sessionOrigin":{"sessionID":actor}});
    let submission = target.submission(
        Input::User,
        json!({
            "id":id, "text":text, "delivery":delivery, "metadata":metadata,"resume":resume
        }),
    )?;
    let host = RefCell::new(host);
    let (_, receipt) = submission.submit(
        |journal| host.borrow_mut().claim(Claim::Prompt(journal)),
        |r| host.borrow_mut().send(r),
    )?;
    if receipt["payload"]["text"] != text
        || receipt["payload"]["metadata"]["sessionOrigin"] != metadata["sessionOrigin"]
        || receipt["delivery"] != delivery.wire()
    {
        return Err(Error::Response);
    }
    Ok(())
}

impl<'a> Workspace<'a> {
    fn selected(&self, id: &str, host: &mut impl Host) -> Result<Session<'a>, Error> {
        self.select(id, host)?;
        self.api.open_session(id, |r| host.send(r))
    }

    fn ancestors(
        &self,
        actor: &Session<'_>,
        limit: usize,
        host: &mut impl Host,
    ) -> Result<BTreeSet<String>, Error> {
        let mut seen = BTreeSet::from([actor.id().to_owned()]);
        required(limit > 0)?;
        let mut parent = actor.info()["parentID"].as_str().map(String::from);
        while let Some(id) = parent {
            required(seen.len() < limit && seen.insert(id.clone()))?;
            let next = self.selected(&id, host)?;
            active(&next)?;
            if next.info()["projectID"] != self.project {
                return Err(Error::Response);
            }
            parent = next.info()["parentID"].as_str().map(String::from);
        }
        Ok(seen)
    }

    /// Execute a selected direct or nested tool. Offer creation only on
    /// hosts able to resolve and authorize server-local directories.
    ///
    /// # Errors
    /// Refuses missing authority, invalid identities, depth or page
    /// exhaustion and stale or unconfirmed effects. Creation can succeed
    /// before the first prompt fails. Reconcile all claims before retrying.
    pub fn run_cross(
        &mut self,
        name: &str,
        args: &Value,
        options: &Options<'_>,
        host: &mut impl Host,
    ) -> Result<Value, Error> {
        let tool = Tool::parse(name, args)?;
        let actor = self.current(host)?;
        active(&actor)?;
        let limit = if tool == Tool::Interrupt {
            options.max_sessions
        } else {
            options.max_depth.min(options.max_sessions)
        };
        let ancestry = self.ancestors(&actor, limit, host)?;
        if tool == Tool::Create {
            let create = options.create.as_ref().ok_or(Error::Parameters)?;
            required(
                create.id.starts_with("ses") && segment(create.id) && !ancestry.contains(create.id),
            )?;
            return self.create_peer(&actor, args, options, create, host);
        }
        let id = field(args, "sessionID")?;
        required(id != actor.id())?;
        if tool == Tool::Interrupt {
            return self.interrupt_tree(&actor, id, ancestry, options, host);
        }
        let target = self.selected(id, host)?;
        active(&target)?;
        let text = args["text"].as_str().ok_or(Error::Parameters)?;
        let delivery = if args["queue"] == true {
            Delivery::Queue
        } else {
            Delivery::Steer
        };
        required(host.allow(Review::Prompt {
            check: session_check("opencode_session_prompt", Resource::Literal(id)),
            actor: actor.info(),
            target: target.info(),
            text,
            delivery,
            resume: options.resume,
        }))?;
        self.revalidate(&actor, &target, host)?;
        deliver(
            &target,
            actor.id(),
            message(options)?,
            text,
            delivery,
            options.resume,
            host,
        )?;
        Ok(json!({"delivered":true}))
    }

    fn create_peer(
        &self,
        actor: &Session<'_>,
        args: &Value,
        options: &Options<'_>,
        create: &Create<'_>,
        host: &mut impl Host,
    ) -> Result<Value, Error> {
        let prompt = args["prompt"]
            .as_str()
            .map(|s| message(options).map(|id| (id, s)))
            .transpose()?;
        let path = host.resolve(
            &self.directory,
            args["directory"].as_str().unwrap_or(".").trim(),
        )?;
        let body = create.body(actor, args, &path)?;
        required(host.allow(Review::Create {
            check: session_check("opencode_session_create", path_resource(&path)?),
            actor: actor.info(),
            body: &body,
            prompt: prompt.map(|(_, s)| s),
            resume: options.resume,
        }))?;
        session::unchanged(actor, &self.current(host)?)?;
        required(host.claim(Claim::Create(&body)))?;
        let session = self.api.create_session(body.clone(), |r| host.send(r))?;
        active(&session)?;
        let info = session.info();
        if info["agent"] != body["agent"]
            || info["permissions"] != body["permissions"]
            || (!body["model"].is_null() && !session::same_model(&info["model"], &body["model"]))
        {
            return Err(Error::Response);
        }
        if let Some((id, text)) = prompt {
            deliver(
                &session,
                actor.id(),
                id,
                text,
                Delivery::Steer,
                options.resume,
                host,
            )?;
        }
        Ok(json!({"sessionID":session.id(),"directory":directory(&session)?}))
    }
}
