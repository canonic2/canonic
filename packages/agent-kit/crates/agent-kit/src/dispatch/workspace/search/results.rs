//! Apply search replies in request order within one authorized view.
use std::sync::Arc;

/// One request in one view. Move this token to the worker and return it
/// with the page or error. Dropping it does not cancel the worker.
pub struct Ticket(Arc<()>);

/// At most one pending query and one displayed outcome. Keep separate
/// instances for different views, workspaces and access policies.
pub struct Results<T, E> {
    pending: Option<Ticket>,
    shown: Option<Result<T, E>>,
}

impl<T, E> Default for Results<T, E> {
    fn default() -> Self {
        Self {
            pending: None,
            shown: None,
        }
    }
}

impl<T, E> Results<T, E> {
    /// Start a fresh request. Keep the last successful page during typing.
    /// Call [`Self::clear`] first to discard that page immediately.
    #[must_use]
    pub fn begin(&mut self) -> Ticket {
        let id = Arc::new(());
        self.pending = Some(Ticket(Arc::clone(&id)));
        if matches!(self.shown, Some(Err(_))) {
            self.shown = None;
        }
        Ticket(id)
    }

    /// Forget both pending work and displayed results. Call when clearing
    /// input or changing authorization, even before scheduling another query.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// A stale or foreign answer changes neither the page nor the pending query.
    pub fn finish(&mut self, ticket: &Ticket, outcome: Result<T, E>) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(&current.0, &ticket.0))
        {
            self.pending = None;
            self.shown = Some(outcome);
            return true;
        }
        false
    }

    #[must_use]
    pub fn shown(&self) -> Option<Result<&T, &E>> {
        self.shown.as_ref().map(Result::as_ref)
    }

    #[must_use]
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
}
