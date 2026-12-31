//! Permission replies published on a host event bus. Keep one broker per
//! trusted project and principal. Release the host lock during publication.
use super::{Choice, Context, Effect, Grants, Invalid, Queue, Request, Review, Ticket, valid};
use std::collections::BTreeMap;

struct Slot<'a> {
    message: Option<&'a str>,
    required: bool,
    publishing: bool,
}

pub struct Broker<'a> {
    queue: Queue<'a>,
    slots: BTreeMap<u64, Slot<'a>>,
    closed: bool,
}

/// Hold until publication succeeds or definitively fails. A lost acknowledgement
/// requires host reconciliation before choosing either outcome.
#[must_use]
pub struct Claim {
    ticket: Ticket,
    choice: Choice,
    covered: bool,
}

impl Claim {
    #[must_use]
    pub fn ticket(&self) -> &Ticket {
        &self.ticket
    }

    #[must_use]
    pub fn choice(&self) -> Choice {
        self.choice
    }
}

#[derive(Clone, Copy)]
pub enum SaveFailure {
    /// Do not run the tool if the grant could not be stored.
    Deny,
    /// Honor an already published approval once, without saving a grant.
    AllowOnce,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Persistence {
    Unchanged,
    Saved,
    Failed,
}

pub struct Outcome {
    pub effect: Effect,
    pub persistence: Persistence,
    /// On rejection, other asks in the same session and message. After
    /// saving, candidates to recheck with their own current contexts.
    /// Each requires a new claim. An automatic approval cannot cascade.
    pub follow: Vec<Ticket>,
}

impl<'a> Broker<'a> {
    /// # Errors
    /// Refuses invalid grants and grants belonging to another project.
    pub fn open(project: &str, grants: Grants) -> Result<Self, Invalid> {
        Ok(Self {
            queue: Queue::open(project, grants)?,
            slots: BTreeMap::new(),
            closed: false,
        })
    }

    #[must_use]
    pub fn grants(&self) -> &Grants {
        self.queue.grants()
    }

    /// Give parallel calls their originating message ID. Without an ID,
    /// rejections group only other untagged requests for that session.
    /// The host can force a fresh review even for a covered action.
    ///
    /// # Errors
    /// Rejects invalid input, a closed broker and capacity exhaustion.
    pub fn review(
        &mut self,
        context: &Context<'_>,
        request: Request<'a>,
        message: Option<&'a str>,
        required: bool,
    ) -> Result<Review, Invalid> {
        if self.closed || message.is_some_and(|id| !valid(id)) {
            return Err(Invalid);
        }
        let required = required || context.controls(&request).required;
        match self.queue.evaluate(context, &request)? {
            Effect::Deny => return Ok(Review::Deny),
            Effect::Allow if !required => return Ok(Review::Allow),
            _ => {}
        }
        let ticket = self.queue.enqueue(request)?;
        self.slots.insert(
            ticket.id,
            Slot {
                message,
                required,
                publishing: false,
            },
        );
        Ok(Review::Ask(ticket))
    }

    /// Publishing requests are hidden from competing responders.
    #[must_use]
    pub fn pending(&self, ticket: &Ticket) -> Option<&Request<'a>> {
        let request = self.queue.pending(ticket)?;
        (!self.slots.get(&ticket.id)?.publishing).then_some(request)
    }

    /// Cancel a waiting tool even if an announcement is in flight.
    pub fn withdraw(&mut self, ticket: &Ticket) -> bool {
        if !self.queue.withdraw(ticket) {
            return false;
        }
        self.slots.remove(&ticket.id);
        true
    }

    /// Retire all waiters, including publishing requests. Notify each
    /// waiter of cancellation. Do not announce a second reply.
    pub fn close(&mut self) -> Vec<Ticket> {
        self.closed = true;
        self.slots.clear();
        std::mem::take(&mut self.queue.pending)
            .into_keys()
            .map(|id| self.ticket(id))
            .collect()
    }

    fn ticket(&self, id: u64) -> Ticket {
        Ticket {
            id,
            owner: self.queue.owner.clone(),
        }
    }

    /// Reserve a reviewer's response before publishing it. A required
    /// request admits only one-time approval or rejection.
    ///
    /// # Errors
    /// Refuses stale or claimed tickets, denied approvals and unsafe saves.
    pub fn claim(
        &mut self,
        context: &Context<'_>,
        ticket: &Ticket,
        choice: Choice,
    ) -> Result<Claim, Invalid> {
        let request = self.pending(ticket).ok_or(Invalid)?;
        if !matches!(choice, Choice::Reject) {
            let effect = self.queue.evaluate(context, request)?;
            if effect == Effect::Deny {
                return Err(Invalid);
            }
            if matches!(choice, Choice::Always) {
                if self.slots[&ticket.id].required {
                    return Err(Invalid);
                }
                self.queue.proposal(context, request)?;
            }
        }
        self.take(ticket, choice, false)
    }

    /// Claim a candidate after another approval was saved. No additional
    /// grant is created. A concurrent reply or a policy change can skip it.
    ///
    /// # Errors
    /// Returns an error on an invalid policy evaluation.
    pub fn claim_covered(
        &mut self,
        context: &Context<'_>,
        ticket: &Ticket,
    ) -> Result<Option<Claim>, Invalid> {
        let Some(request) = self.pending(ticket) else {
            return Ok(None);
        };
        if self.slots[&ticket.id].required
            || self.queue.evaluate(context, request)? != Effect::Allow
        {
            return Ok(None);
        }
        self.take(ticket, Choice::Always, true).map(Some)
    }

    fn take(&mut self, ticket: &Ticket, choice: Choice, covered: bool) -> Result<Claim, Invalid> {
        self.slots.get_mut(&ticket.id).ok_or(Invalid)?.publishing = true;
        Ok(Claim {
            ticket: ticket.clone(),
            choice,
            covered,
        })
    }

    /// Restore a definitively unpublished reply only while its original
    /// waiter is still alive. A cancelled ticket never returns to the queue.
    #[must_use]
    pub fn failed(&mut self, claim: Claim) -> bool {
        let Claim { ticket, .. } = claim;
        if self.queue.pending(&ticket).is_none() {
            return false;
        }
        self.slots
            .get_mut(&ticket.id)
            .is_some_and(|slot| std::mem::take(&mut slot.publishing))
    }

    /// Complete one published response. Recheck before permitting any
    /// action. Store grants with an atomic compare and replace. Notify
    /// this waiter even if saving fails. Only a successful save supplies
    /// candidates for automatic approval.
    ///
    /// # Errors
    /// Rejects foreign or cancelled claims. An invalidated policy retires
    /// the published ticket without granting access. Never republish it.
    pub fn published(
        &mut self,
        context: &Context<'_>,
        claim: Claim,
        failure: SaveFailure,
        save: impl FnOnce(&Grants, &Grants) -> Result<(), Invalid>,
    ) -> Result<Outcome, Invalid> {
        let Claim {
            ticket,
            choice,
            covered,
        } = claim;
        if self.queue.pending(&ticket).is_none() {
            return Err(Invalid);
        }
        let slot = self.slots.remove(&ticket.id).ok_or(Invalid)?;
        let request = self.queue.pending.remove(&ticket.id).ok_or(Invalid)?;
        let mut result = Outcome {
            effect: Effect::Deny,
            persistence: Persistence::Unchanged,
            follow: Vec::new(),
        };
        if matches!(choice, Choice::Reject) {
            for (&id, other) in &self.queue.pending {
                let peer = &self.slots[&id];
                if !peer.publishing
                    && request.session == other.session
                    && peer.message == slot.message
                {
                    result.follow.push(self.ticket(id));
                }
            }
            return Ok(result);
        }
        let effect = self.queue.evaluate(context, &request)?;
        if effect == Effect::Deny || (covered && effect != Effect::Allow) {
            return Ok(result);
        }
        if matches!(choice, Choice::Always) && effect == Effect::Ask {
            let grants = self.queue.proposal(context, &request)?;
            if save(self.queue.grants(), &grants).is_err() {
                result.persistence = Persistence::Failed;
                if matches!(failure, SaveFailure::Deny) {
                    return Ok(result);
                }
            } else {
                self.queue.grants = grants;
                result.persistence = Persistence::Saved;
                for (&id, peer) in &self.slots {
                    if !peer.publishing && !peer.required {
                        result.follow.push(self.ticket(id));
                    }
                }
            }
        }
        result.effect = Effect::Allow;
        Ok(result)
    }
}
