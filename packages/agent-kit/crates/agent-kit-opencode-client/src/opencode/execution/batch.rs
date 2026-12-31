use super::{Allowance, Call, Error, Generation, Reservation, Step};
use std::sync::Arc;

/// Tickets paired with the host's reviewed permits.
pub type Work<H> = Vec<(Ticket, H)>;

/// An immutable batch. Keep this while any interactive approvals are
/// pending. Review against current policy immediately before dispatch.
pub struct Batch {
    allowance: Allowance,
    step: Step,
}

impl Batch {
    pub(super) fn new(allowance: Allowance, step: Step) -> Self {
        Self { allowance, step }
    }

    #[must_use]
    pub fn step(&self) -> &Step {
        &self.step
    }

    /// Bind each call to an application permit, such as an approved file
    /// operation or an explicit refusal message. Returning an error here
    /// releases no permits. Do not perform side effects during review.
    ///
    /// # Errors
    /// Propagates a refusal before making any ticket available.
    pub fn review<H>(
        self,
        mut review: impl FnMut(&Call) -> Result<H, Error>,
    ) -> Result<(Pending, Work<H>), Error> {
        let owner = Arc::new(());
        let mut work = Vec::new();
        for (index, call) in self.step.calls().iter().enumerate() {
            let permit = review(call)?;
            work.push((
                Ticket {
                    owner: Arc::clone(&owner),
                    index,
                },
                permit,
            ));
        }
        let answers = vec![None; work.len()];
        let remaining = crate::sessions::messages::MAX_BODY;
        Ok((
            Pending {
                batch: self,
                owner,
                answers,
                remaining,
            },
            work,
        ))
    }
}

/// Single-use correlation, independent of model-supplied call IDs.
pub struct Ticket {
    owner: Arc<()>,
    index: usize,
}

impl Ticket {
    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }
}

/// Await confirmed effects, in any order. Drop to cancel. Tickets confer
/// no authority to execute or repeat a call outside the hosting product.
pub struct Pending {
    batch: Batch,
    owner: Arc<()>,
    answers: Vec<Option<String>>,
    remaining: usize,
}

impl Pending {
    /// # Errors
    /// Rejects results for another batch without modifying this batch.
    /// Cancel and reconcile if the total output exceeds the body limit.
    pub fn accept(&mut self, ticket: Ticket, text: String) -> Result<(), Error> {
        let Ticket { owner, index } = ticket;
        if !Arc::ptr_eq(&owner, &self.owner) {
            return Err(Error::Stale);
        }
        self.remaining = self
            .remaining
            .checked_sub(text.len())
            .ok_or(Error::Request)?;
        self.answers[index] = Some(text);
        Ok(())
    }

    /// Indices requiring a receipt or reconciliation. Never automatically
    /// resubmit an outstanding effect on interruption.
    pub fn outstanding(&self) -> impl Iterator<Item = usize> + '_ {
        self.answers
            .iter()
            .enumerate()
            .filter_map(|(i, answer)| answer.is_none().then_some(i))
    }

    /// # Errors
    /// Refuses missing results, oversized requests or exhausted allowances.
    /// Check `outstanding` first to avoid consuming an incomplete batch.
    pub fn resume(self) -> Result<Generation, Error> {
        let answers = self
            .answers
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or(Error::Unconfirmed)?;
        let request = self
            .batch
            .step
            .respond(answers.into_iter().enumerate())
            .map_err(|_| Error::Request)?;
        Reservation::new(self.batch.allowance)?.bind(request)
    }
}
