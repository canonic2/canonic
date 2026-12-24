//! In-process secret requests for live runs. Host transactions own
//! persistence, cross-process exclusion and revocation.
use super::{
    Error, Files, Values,
    provider::{Driver, Reference},
};
use crate::dispatch::runs::{Phase, Run, restart};
use std::{collections::BTreeSet, path::Path};

/// Read this from fresh, authenticated host state, never from a tool argument.
/// Keep each request in a single account and environment.
#[derive(Clone)]
pub struct Owner {
    pub project: String,
    pub thread: String,
    pub item: String,
    pub run: Run,
}

pub struct Field {
    pub name: String,
    pub optional: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// A local credential store or another authorized host operation only.
    Private,
    /// The user authorized the agent to read the values from files.
    Files,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    Saved,
    Declined,
    Cancelled,
    Expired,
    Consumed,
}

pub enum Answer {
    Decline,
    Save(Values),
}

enum State {
    Pending,
    Saved { values: Values, until: u64 },
    Cancelled(u64),
    Declined,
    Expired,
    Consumed,
}

/// One handle per outstanding request. The host chooses all deadlines in
/// the same monotonic time domain and owns the periodic expiry sweep.
pub struct Request {
    owner: Owner,
    fields: Vec<Field>,
    delivery: Delivery,
    deadline: u64,
    state: State,
}

fn valid(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.contains(char::is_control)
}

impl Request {
    /// Supply no fields for a single value. The delivery mode is fixed
    /// when the user sees the request.
    ///
    /// # Errors
    /// Rejects invalid ownership, duplicate names and stopped runs.
    pub fn open(
        owner: Owner,
        fields: Vec<Field>,
        delivery: Delivery,
        deadline: u64,
    ) -> Result<Self, Error> {
        if !valid(&owner.project)
            || !valid(&owner.thread)
            || !valid(&owner.item)
            || !matches!(owner.run.phase, Phase::Active | Phase::Waiting)
        {
            return Err(Error::Invalid);
        }
        if fields.len() > 1024 {
            return Err(Error::Limit);
        }
        let mut names = BTreeSet::new();
        if fields
            .iter()
            .any(|f| !valid(&f.name) || !names.insert(&f.name))
        {
            return Err(Error::Fields);
        }
        Ok(Self {
            owner,
            fields,
            delivery,
            deadline,
            state: State::Pending,
        })
    }

    fn check(&self, owner: &Owner) -> Result<(), Error> {
        let expected = &self.owner;
        if owner.project != expected.project
            || owner.thread != expected.thread
            || owner.item != expected.item
            || owner.run.ordinal != expected.run.ordinal
            || owner.run.session != expected.run.session
            || owner.run.source != expected.run.source
            || !matches!(owner.run.phase, Phase::Active | Phase::Waiting)
        {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    /// Expire pending questions and unconsumed answers before reporting.
    pub fn status(&mut self, now: u64) -> Status {
        let deadline = match &self.state {
            State::Pending => self.deadline,
            State::Saved { until, .. } => *until,
            State::Declined => return Status::Declined,
            State::Cancelled(_) => return Status::Cancelled,
            State::Expired => return Status::Expired,
            State::Consumed => return Status::Consumed,
        };
        if now >= deadline {
            self.state = State::Expired;
            Status::Expired
        } else if matches!(self.state, State::Pending) {
            Status::Pending
        } else {
            Status::Saved
        }
    }

    /// Pass a fresh owner after any vault read. A failed resolution leaves
    /// the request pending. Publish only the resulting status.
    ///
    /// # Errors
    /// Rejects a stopped or changed owner, a late or repeated reply, missing
    /// required fields, unknown answers and expired retention.
    pub fn answer(
        &mut self,
        owner: &Owner,
        now: u64,
        until: u64,
        answer: Answer,
    ) -> Result<Status, Error> {
        self.check(owner)?;
        if self.status(now) != Status::Pending {
            return Err(Error::Unavailable);
        }
        self.state = match answer {
            Answer::Decline => State::Declined,
            Answer::Save(values) => {
                if until <= now {
                    return Err(Error::Invalid);
                }
                values.check(&self.fields)?;
                State::Saved { values, until }
            }
        };
        Ok(self.status(now))
    }

    /// Load fresh run evidence and time before and after a provider read.
    /// Use only for an approved, single-value reference.
    ///
    /// # Errors
    /// Refuses an unavailable owner, expired request, named fields or
    /// unreadable reference. A locked provider can be retried.
    pub fn answer_reference(
        &mut self,
        reference: &Reference,
        driver: &mut impl Driver,
        until: u64,
        mut current: impl FnMut() -> (Owner, u64),
    ) -> Result<Status, Error> {
        let (before, now) = current();
        self.check(&before)?;
        if self.status(now) != Status::Pending || until <= now {
            return Err(Error::Unavailable);
        }
        if !self.fields.is_empty() {
            return Err(Error::Fields);
        }
        let value = reference.once(driver)?;
        let (after, now) = current();
        self.answer(&after, now, until, Answer::Save(Values::Single(value)))
    }

    /// Discard pending or saved values when the owning run closes.
    pub fn cancel(&mut self, at: u64) {
        if matches!(self.state, State::Pending | State::Saved { .. }) {
            self.state = State::Cancelled(at);
        }
    }

    /// Supply status only to restart admission.
    pub fn restart(&mut self, now: u64) -> Option<restart::Secret> {
        self.status(now);
        let run = self.owner.run.ordinal;
        match self.state {
            State::Pending => Some(restart::Secret::Pending { run }),
            State::Cancelled(at) => Some(restart::Secret::Cancelled { run, at }),
            _ => None,
        }
    }

    fn saved(&mut self, owner: &Owner, now: u64, delivery: Delivery) -> Result<(), Error> {
        self.check(owner)?;
        if self.status(now) != Status::Saved || self.delivery != delivery {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    /// Consume the private answer before handing its values to the host.
    ///
    /// # Errors
    /// Rejects file requests and unavailable or foreign answers.
    pub fn consume(&mut self, owner: &Owner, now: u64) -> Result<Values, Error> {
        self.saved(owner, now, Delivery::Private)?;
        let State::Saved { values, .. } = std::mem::replace(&mut self.state, State::Consumed)
        else {
            return Err(Error::Unavailable);
        };
        Ok(values)
    }

    /// Materialize each field in an independent private directory. Supply
    /// a host-owned absolute parent with a private ACL on non-Unix systems.
    /// Never derive it from an agent path. Keep competing writers excluded.
    ///
    /// # Errors
    /// Rejects private answers or unavailable owners. Publication failure
    /// drops prepared files and leaves the saved answer available to retry.
    pub fn files(&mut self, owner: &Owner, now: u64, parent: &Path) -> Result<Files, Error> {
        self.saved(owner, now, Delivery::Files)?;
        let State::Saved { values, .. } = &self.state else {
            return Err(Error::Unavailable);
        };
        let files = values.files(parent)?;
        self.state = State::Consumed;
        Ok(files)
    }
}
