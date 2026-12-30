use super::{Error, Generation, Mode, Request, Reservation, Role};
use crate::opencode::compaction::{Action, Binding, Boundary, Context, Engine, Policy, Usage};

/// One pending user input. Keep its body private in the application while
/// the engine works with previously confirmed exchanges.
pub struct Input {
    reservation: Reservation,
    id: String,
    route: Binding,
}

pub enum Admission {
    /// Handle the compaction action, recompute usage and call `plan` again.
    Hold(Input, Action),
    Ready(Generation),
}

impl Input {
    /// Use a stable per-session input ID, including across transport retries.
    ///
    /// # Errors
    /// Refuses empty identities and exhausted steps.
    pub fn new(role: &Role<'_>, route: Binding, id: String) -> Result<Self, Error> {
        if !route.valid() || id.trim().is_empty() {
            return Err(Error::Context);
        }
        Ok(Self {
            reservation: Reservation::new(role.allowance())?,
            id,
            route,
        })
    }

    /// Build only after the engine allows delivery. Use the supplied
    /// checkpoint and active history with the pending input. The host
    /// controls their rendering, cache hints and disclosure.
    ///
    /// # Errors
    /// Rejects foreign routes, incompatible state and failed construction.
    pub fn plan(
        self,
        engine: &mut Engine,
        policy: &Policy,
        usage: &Usage<'_>,
        build: impl FnOnce(Mode, Context<'_>) -> Result<Request, Error>,
    ) -> Result<Admission, Error> {
        if usage.route != &self.route {
            return Err(Error::Context);
        }
        let action = engine.advance(policy, usage, Boundary::Pending)?;
        if !matches!(action, Action::Proceed) {
            return Ok(Admission::Hold(self, action));
        }
        let request = build(self.reservation.mode, engine.context(&self.route)?)?;
        if request.model() != self.route.model {
            return Err(Error::Context);
        }
        let generation = Generation::prepare(self, request)?;
        Ok(Admission::Ready(generation))
    }
}

impl Generation {
    /// Retry only a confirmed context rejection of a planned input. This
    /// consumes the obsolete request and retains its original reservation.
    /// A continuation after tools cannot restart the input.
    ///
    /// # Errors
    /// Refuses unplanned, repeated or disabled recovery and foreign scopes.
    pub fn rejected(self, engine: &mut Engine, policy: &Policy) -> Result<Input, Error> {
        let (id, route) = *self.identity.ok_or(Error::Context)?;
        engine.context(&route)?;
        engine.rejected(policy, &id)?;
        Ok(Input {
            reservation: self.reservation,
            id,
            route,
        })
    }

    fn prepare(input: Input, request: Request) -> Result<Self, Error> {
        let mut generation = input.reservation.bind(request)?;
        generation.identity = Some(Box::new((input.id, input.route)));
        Ok(generation)
    }
}
