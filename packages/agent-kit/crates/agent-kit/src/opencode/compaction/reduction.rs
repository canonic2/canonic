//! Optional progressive context reduction. The application controls all
//! rendered content, token measurements and retry decisions.
use super::{Engine, Error, Job, Value};

/// Successive host renderings of a complete exchange. Keep tool input
/// and output together. Only the host knows which text may be disclosed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    Text,
    ClippedOutputs,
    OmitOutputs,
    UserOnly,
}

/// An approved rendering and its full cost, including separators.
pub struct Fragment {
    pub body: Value,
    pub tokens: u64,
}

#[derive(Clone, Copy)]
pub(super) enum Reduction {
    Original,
    Once,
    Fitted(u64),
}

/// Optional server preset. Use the first rejected token count for all
/// four attempts, starting at index zero. Stop when there is no budget.
#[must_use]
pub fn retry_budget(rejected: u64, index: usize) -> Option<u64> {
    let share = *[0.85, 0.7, 0.5, 0.35].get(index)?;
    let budget = super::policy::scaled_tokens(rejected, |n| (n * share).floor());
    (budget > 0).then_some(budget)
}

impl Engine {
    /// Fit an approved text request before a smaller retry. Include the
    /// prompt, checkpoint and omission notices in `fixed`. Render from the
    /// original job each time. Return `None` to skip an optional level.
    /// The result counts omitted older exchanges. Check the complete
    /// request again before sending. No input is sent by this method.
    ///
    /// # Errors
    /// Rejects stale work, malformed text projections, nondecreasing
    /// budgets and plans that cannot retain the latest exchange. A failed
    /// attempt leaves both the job and archive alone.
    pub fn fit(
        &mut self,
        job: &mut Job,
        budget: u64,
        fixed: u64,
        mut render: impl FnMut(&Value, Detail) -> Result<Option<Fragment>, Error>,
    ) -> Result<usize, Error> {
        let through = self.check(job)?.through;
        if fixed >= budget
            || match job.reduction {
                Reduction::Once => true,
                Reduction::Fitted(last) => budget >= last,
                Reduction::Original => false,
            }
        {
            return Err(Error::NoRoom);
        }
        let view = self.archive.context(&job.route);
        let count = through.checked_sub(view.start).ok_or(Error::Stale)?;
        let source = view.messages.get(..count).ok_or(Error::Stale)?;
        let mut fragments = Vec::with_capacity(count);
        let mut total = u128::from(fixed);
        for message in source {
            let fragment = render(message, Detail::Text)?.ok_or(Error::History)?;
            total += cost(&fragment)?;
            fragments.push(fragment);
        }
        let target = u128::from(budget);
        for level in [
            Detail::ClippedOutputs,
            Detail::OmitOutputs,
            Detail::UserOnly,
        ] {
            for (message, current) in source.iter().zip(&mut fragments) {
                if total <= target {
                    break;
                }
                if let Some(candidate) = render(message, level)?
                    && cost(&candidate)? < u128::from(current.tokens)
                {
                    total -= u128::from(current.tokens - candidate.tokens);
                    *current = candidate;
                }
            }
        }
        let mut omitted = 0;
        for item in &fragments {
            if total <= target {
                break;
            }
            total -= u128::from(item.tokens);
            omitted += 1;
        }
        if omitted >= count {
            return Err(Error::NoRoom);
        }
        let messages: Vec<_> = fragments
            .into_iter()
            .skip(omitted)
            .map(|item| item.body)
            .collect();
        if job.messages == messages {
            return Err(Error::NoRoom);
        }
        job.messages = messages;
        job.reduction = Reduction::Fitted(budget);
        Ok(omitted)
    }
}

fn cost(fragment: &Fragment) -> Result<u128, Error> {
    if fragment.tokens == 0 || fragment.body.is_null() {
        return Err(Error::History);
    }
    Ok(u128::from(fragment.tokens))
}
