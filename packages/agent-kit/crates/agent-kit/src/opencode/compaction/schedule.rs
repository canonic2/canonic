use super::{
    Action, Active, Arc, Boundary, Checkpoint, Engine, Error, Job, Policy, Replacement, Strategy,
    Usage, Value,
};

impl Engine {
    /// Interrupt a speculative summary that is still running. Retire
    /// its ticket before signalling the caller's transport. Completed
    /// summaries and foreground jobs remain available.
    #[must_use]
    pub fn cancel_background(&mut self) -> bool {
        self.active
            .take_if(|active| active.background && active.replacement.is_none())
            .is_some()
    }

    /// Decide at a safe boundary. Deliver nothing while waiting for
    /// foreground compaction. Continue a session during speculative work.
    ///
    /// # Errors
    /// Refuses foreign routes, inconsistent token counts or a request with
    /// insufficient replaceable history. A fixed prompt cannot be shortened.
    pub fn advance(
        &mut self,
        policy: &Policy,
        usage: &Usage<'_>,
        boundary: Boundary,
    ) -> Result<Action, Error> {
        if !usage.route.valid() || usage.route.scope != self.archive.scope {
            return Err(Error::Stale);
        }
        if usage.fixed > usage.total {
            return Err(Error::Settings);
        }
        let switched = self.last.as_ref().is_some_and(|route| route != usage.route);
        self.last = Some(usage.route.clone());
        let cold = boundary == Boundary::Cold || switched;
        if cold {
            self.first = None;
        }
        let threshold = policy.threshold(usage.window);
        let manual = self.archive.pending.is_some();
        let due = manual
            || self.archive.overflow
            || policy.automatic && threshold.is_some_and(|size| usage.total >= size);
        if self.invalidated(policy, usage, threshold, cold) {
            self.active = None;
            return Ok(Action::Cancel);
        }
        if self.active.is_some() {
            return Ok(self.resume(due));
        }
        if due {
            if !manual && threshold.is_some_and(|size| usage.fixed >= size) {
                return Err(Error::NoRoom);
            }
            return self.prepare(usage, policy.keep, false);
        }
        if boundary == Boundary::Response
            && !cold
            && policy.automatic
            && policy.background
            && usage.strategy == Strategy::Summary
        {
            let first = *self.first.get_or_insert(usage.total);
            if policy
                .preparation(usage.window, first)
                .is_some_and(|start| usage.total >= start)
                && self.archive.retain(usage.route, policy.keep).is_ok()
            {
                return self.prepare(usage, policy.keep, true);
            }
        }
        Ok(Action::Proceed)
    }

    fn invalidated(
        &self,
        policy: &Policy,
        usage: &Usage<'_>,
        threshold: Option<u64>,
        cold: bool,
    ) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        if &active.route != usage.route || active.strategy != usage.strategy {
            return true;
        }
        if !active.background {
            return false;
        }
        let Some(limit) = threshold else {
            return true;
        };
        let added = self.archive.exchanges[active.through..]
            .iter()
            .fold(0u64, |total, e| total.saturating_add(e.tokens));
        cold || !policy.background
            || !policy.automatic
            || u128::from(added) * 5 > u128::from(limit) * 2
    }

    fn resume(&mut self, due: bool) -> Action {
        let Some(active) = self.active.as_mut() else {
            return Action::Proceed;
        };
        if active.background && !due {
            return Action::Proceed;
        }
        active.background = false;
        let Some(replacement) = active.replacement.take() else {
            return Action::Wait;
        };
        self.archive.checkpoint = Some(Checkpoint {
            route: active.route.clone(),
            start: active.start,
            through: active.through,
            replacement,
        });
        self.active = None;
        self.first = None;
        Action::Applied {
            manual: self.archive.pending.take(),
            recovering: std::mem::take(&mut self.archive.overflow),
        }
    }

    fn prepare(&mut self, usage: &Usage<'_>, keep: u64, background: bool) -> Result<Action, Error> {
        let start = self.archive.retain(usage.route, keep)?;
        let view = self.archive.context(usage.route);
        let ticket = Arc::new(());
        self.active = Some(Active {
            ticket: Arc::clone(&ticket),
            route: usage.route.clone(),
            strategy: usage.strategy,
            background,
            start,
            through: self.archive.exchanges.len(),
            replacement: None,
        });
        Ok(Action::Prepare(Job {
            ticket,
            route: usage.route.clone(),
            strategy: usage.strategy,
            background,
            checkpoint: view.checkpoint.cloned(),
            messages: view.messages.into_iter().cloned().collect(),
            reduction: super::Reduction::Original,
        }))
    }

    pub(super) fn check(&mut self, job: &Job) -> Result<&mut Active, Error> {
        self.active
            .as_mut()
            .filter(|active| {
                Arc::ptr_eq(&active.ticket, &job.ticket) && active.replacement.is_none()
            })
            .ok_or(Error::Stale)
    }

    /// Hold the result until the next safe boundary. Re-evaluate growth
    /// and the selected route with `advance` before using it.
    ///
    /// # Errors
    /// Refuses stale, repeated or incompatible results.
    pub fn complete(&mut self, job: &Job, result: Replacement) -> Result<(), Error> {
        let active = self.check(job)?;
        if !result.accepts(active.strategy) {
            return Err(Error::History);
        }
        active.replacement = Some(result);
        Ok(())
    }

    /// Shorten a rejected compaction request once. First try the host's
    /// approved reductions. Otherwise drop an older prefix of complete
    /// exchanges. Keep the strategy and any prior checkpoint unchanged.
    ///
    /// # Errors
    /// Refuses stale jobs, repeated retries or an irreducible request.
    pub fn shorten(&mut self, job: &mut Job) -> Result<(), Error> {
        let end = self.check(job)?.through;
        if job.shortened() {
            return Err(Error::NoRoom);
        }
        let start = end.checked_sub(job.messages.len()).ok_or(Error::Stale)?;
        let original = &self.archive.exchanges[start..end];
        let reduced: Vec<_> = original
            .iter()
            .map(|e| e.reduced.as_ref().unwrap_or(&e.body).clone())
            .collect();
        if size(&reduced)? < size(&job.messages)? {
            job.messages = reduced;
        } else if job.messages.len() > 1 {
            job.messages = job.messages.split_off(job.messages.len() / 2);
        } else {
            return Err(Error::NoRoom);
        }
        job.reduction = super::Reduction::Once;
        Ok(())
    }

    /// Abandon a failed request. No replacement is published. The caller
    /// decides whether to admit new work or surface a terminal failure.
    ///
    /// # Errors
    /// Refuses a stale or completed job.
    pub fn fail(&mut self, job: &Job) -> Result<(), Error> {
        let foreground = !self.check(job)?.background;
        self.active = None;
        if foreground {
            self.archive.pending = None;
            self.archive.overflow = false;
        }
        Ok(())
    }
}

fn size(values: &[Value]) -> Result<usize, Error> {
    serde_json::to_vec(values)
        .map(|s| s.len())
        .map_err(|_| Error::History)
}
