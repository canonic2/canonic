//! Separate drafts for one set of questions. Keep the native request key
//! live until handoff. The host owns authentication, upload and retention.
//! A form never edits the main composer or forwards text automatically.
mod files;
use files::Slot;
pub use files::{File, Image, Kind, Limits, Ticket, Upload, Verified};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Invalid question or selection")]
    Invalid,
    #[error("Question attachment or answer exceeds a limit")]
    Limit,
    #[error("Unanswered question or unfinished upload")]
    Incomplete,
    #[error("Question or attachment unavailable")]
    Unavailable,
}

/// Establish this from authenticated host state. The request ID must
/// uniquely identify one occurrence on this connection and thread.
#[derive(Clone, PartialEq, Eq)]
pub struct Owner {
    pub binding: super::Binding,
    pub thread: String,
    pub request: String,
}

pub struct Question {
    pub id: String,
    /// Exact offered values in display order, independent of their labels.
    pub options: Vec<String>,
    pub required: bool,
    pub custom: bool,
    pub multiple: bool,
    /// Checked options required for a multi-select. Text and files alone
    /// cannot satisfy this constraint.
    pub minimum: Option<usize>,
    /// Maximum checked options, independent of any attached files.
    pub maximum: Option<usize>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Answer {
    Text(String),
    Options(Vec<String>),
}

impl Question {
    fn valid(&self) -> bool {
        let bounds = [self.minimum, self.maximum];
        !self.id.trim().is_empty()
            && !self.id.contains(char::is_control)
            && (self.custom || !self.options.is_empty())
            && self.options.iter().all(|s| !s.trim().is_empty())
            && self.options.iter().collect::<BTreeSet<_>>().len() == self.options.len()
            && bounds
                .into_iter()
                .flatten()
                .all(|n| self.multiple && (1..=self.options.len()).contains(&n))
            && self.minimum.unwrap_or(0) <= self.maximum.unwrap_or(self.options.len())
    }

    fn check(&self, answer: &Answer) -> Result<(), Error> {
        match answer {
            Answer::Text(_) if self.custom => Ok(()),
            Answer::Options(values) if self.multiple || values.len() <= 1 => {
                if self.maximum.is_some_and(|limit| values.len() > limit) {
                    return Err(Error::Invalid);
                }
                let mut seen = BTreeSet::new();
                if values
                    .iter()
                    .all(|s| self.options.contains(s) && seen.insert(s))
                {
                    Ok(())
                } else {
                    Err(Error::Invalid)
                }
            }
            _ => Err(Error::Invalid),
        }
    }

    fn resolve(&self, answer: Option<&Answer>, attached: bool) -> Result<Option<Answer>, Error> {
        let minimum = self.minimum.unwrap_or(1);
        let needs_choices = self.required && self.minimum.is_some();
        match answer {
            Some(Answer::Options(values)) if !values.is_empty() => {
                if values.len() < minimum {
                    return Err(Error::Incomplete);
                }
                if self.multiple {
                    return Ok(Some(Answer::Options(values.clone())));
                }
                return Ok(Some(Answer::Text(values[0].clone())));
            }
            Some(Answer::Text(text)) if !text.trim().is_empty() && !needs_choices => {
                return Ok(Some(Answer::Text(text.clone())));
            }
            _ => {}
        }
        if attached && self.custom && !needs_choices {
            return Ok(Some(Answer::Text(String::new())));
        }
        if self.required {
            return Err(Error::Incomplete);
        }
        if self.multiple {
            return Ok(Some(Answer::Options(Vec::new())));
        }
        Ok(self.options.is_empty().then(|| Answer::Text(String::new())))
    }
}

/// Each H is a host-owned lease. Dropping it releases the upload. The
/// host may use a durable ID with its own cleanup transaction instead.
pub struct Form<H> {
    owner: Owner,
    questions: BTreeMap<String, Question>,
    drafts: BTreeMap<String, Answer>,
    slots: Vec<Slot<H>>,
    limits: Limits,
    closed: bool,
}

impl<H> Form<H> {
    /// Create a private question form. Set the attachment count to zero
    /// for peers without uploads. Bound the incoming schema separately.
    ///
    /// # Errors
    /// Requires unique questions, consistent choices and a complete owner.
    pub fn new(owner: Owner, questions: Vec<Question>, limits: Limits) -> Result<Self, Error> {
        if !owner.binding.complete()
            || owner.thread.trim().is_empty()
            || owner.request.trim().is_empty()
            || questions.is_empty()
        {
            return Err(Error::Invalid);
        }
        let mut catalog = BTreeMap::new();
        for question in questions {
            if !question.valid() || catalog.insert(question.id.clone(), question).is_some() {
                return Err(Error::Invalid);
            }
        }
        Ok(Self {
            owner,
            questions: catalog,
            drafts: BTreeMap::new(),
            slots: Vec::new(),
            limits,
            closed: false,
        })
    }

    fn question(&self, id: &str) -> Result<&Question, Error> {
        if self.closed {
            return Err(Error::Unavailable);
        }
        self.questions.get(id).ok_or(Error::Invalid)
    }

    /// Replace just this draft's text or selection. Retain its attachments.
    ///
    /// # Errors
    /// Rejects unknown, duplicate or out-of-scope choices.
    pub fn set(&mut self, id: &str, answer: Answer) -> Result<(), Error> {
        self.question(id)?.check(&answer)?;
        self.drafts.insert(id.into(), answer);
        Ok(())
    }

    #[must_use]
    pub fn draft(&self, id: &str) -> Option<&Answer> {
        self.drafts.get(id)
    }

    /// Inspect a single question's uploads in selection order. An absent
    /// handle means that the reservation still blocks submission.
    pub fn uploads<'a>(
        &'a self,
        id: &'a str,
    ) -> impl Iterator<Item = (&'a Ticket, &'a Upload, Option<&'a H>)> {
        self.slots
            .iter()
            .filter(move |s| s.question == id)
            .map(|s| (&s.ticket, &s.upload, s.handle.as_ref()))
    }

    /// Reserve a slot before starting a host upload. Completion order
    /// does not change the order the user chose.
    ///
    /// # Errors
    /// Requires an open question allowing custom answers. Counts all
    /// pending and completed uploads across the entire form.
    pub fn begin(&mut self, id: &str, upload: Upload) -> Result<Ticket, Error> {
        if !self.question(id)?.custom {
            return Err(Error::Invalid);
        }
        if self.slots.len() >= self.limits.count {
            return Err(Error::Limit);
        }
        let images = self
            .slots
            .iter()
            .try_fold(0, |sum, slot| self.limits.check(&slot.upload, sum))?;
        self.limits.check(&upload, images)?;
        let ticket = Ticket(Arc::new(()));
        self.slots.push(Slot {
            ticket: ticket.clone(),
            question: id.into(),
            upload,
            handle: None,
        });
        Ok(ticket)
    }

    /// Record a host-owned upload, keeping it separate from the answer.
    ///
    /// # Errors
    /// Rejects stale, cancelled, foreign or already completed tickets.
    pub fn finish(&mut self, ticket: &Ticket, handle: H) -> Result<(), Error> {
        let slot = self
            .slots
            .iter_mut()
            .find(|s| s.matches(ticket) && s.handle.is_none())
            .ok_or(Error::Unavailable)?;
        slot.handle = Some(handle);
        Ok(())
    }

    /// Cancel a failed or unwanted upload and release its budget.
    pub fn remove(&mut self, ticket: &Ticket) -> bool {
        let before = self.slots.len();
        self.slots.retain(|s| !s.matches(ticket));
        before != self.slots.len()
    }

    pub fn withdraw(&mut self) {
        self.closed = true;
        self.drafts.clear();
        self.slots.clear();
    }

    /// Check the live owner before and after resolving all files. The
    /// host must hold the authorization and file locks through dispatch.
    /// Supply verified metadata from the destination, never the client.
    /// On success keep the returned leases through confirmed retention,
    /// including after uncertain delivery. No provider call is made.
    ///
    /// # Errors
    /// Refuses unanswered questions, unfinished uploads, missing, changed
    /// or unauthorized files, and stale or repeated submission. On failure
    /// the draft and finished uploads remain available for correction.
    pub fn submit(
        &mut self,
        mut current: impl FnMut() -> Option<Owner>,
        mut inspect: impl FnMut(&str, &Upload, &H) -> Option<Verified>,
    ) -> Result<Submission<H>, Error> {
        if self.closed || current().as_ref() != Some(&self.owner) {
            return Err(Error::Unavailable);
        }
        if self.slots.iter().any(|s| s.handle.is_none()) {
            return Err(Error::Incomplete);
        }
        let mut answers = BTreeMap::new();
        for (id, q) in &self.questions {
            let attached = self.slots.iter().any(|s| &s.question == id);
            if let Some(answer) = q.resolve(self.drafts.get(id), attached)? {
                answers.insert(id.clone(), answer);
            }
        }
        let mut verified = Vec::new();
        for slot in &self.slots {
            let file = inspect(
                &slot.question,
                &slot.upload,
                slot.handle.as_ref().ok_or(Error::Incomplete)?,
            )
            .ok_or(Error::Unavailable)?;
            if file.bytes != slot.upload.bytes
                || file.kind != slot.upload.kind
                || std::iter::once(&file.path)
                    .chain(&file.extracted)
                    .any(|s| s.is_empty() || s.len() > 32768 || s.contains('\0'))
            {
                return Err(Error::Unavailable);
            }
            verified.push(file);
        }
        if current().as_ref() != Some(&self.owner) {
            return Err(Error::Unavailable);
        }
        let mut files = Vec::new();
        for (slot, verified) in self.slots.drain(..).zip(verified) {
            files.push(File {
                question: slot.question,
                upload: slot.upload,
                handle: slot.handle.ok_or(Error::Incomplete)?,
                verified,
            });
        }
        self.withdraw();
        Ok(Submission { answers, files })
    }
}

/// A reviewed snapshot. Keep display answers separate from provider paths.
pub struct Submission<H> {
    answers: BTreeMap<String, Answer>,
    files: Vec<File<H>>,
}

impl<H> Submission<H> {
    #[must_use]
    pub fn answers(&self) -> &BTreeMap<String, Answer> {
        &self.answers
    }
    #[must_use]
    pub fn files(&self) -> &[File<H>] {
        &self.files
    }

    /// Opt into the T3 provider format. Append a single block of quoted
    /// references per question. Leave the original answer untouched.
    ///
    /// # Errors
    /// Returns no partial provider body if a reference cannot be encoded.
    pub fn t3(&self) -> Result<BTreeMap<String, Answer>, Error> {
        let mut blocks = BTreeMap::<&str, Vec<String>>::new();
        for file in &self.files {
            blocks
                .entry(&file.question)
                .or_default()
                .push(file.reference()?);
        }
        let mut result = self.answers.clone();
        for (id, lines) in blocks {
            files::attach(result.get_mut(id).ok_or(Error::Invalid)?, lines.join("\n"));
        }
        Ok(result)
    }
}
