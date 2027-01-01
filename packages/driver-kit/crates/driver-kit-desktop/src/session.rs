use crate::{Action, Backend, Control, Plan, Snapshot, State, Strategy, uncertain};
use canonic_driver_kit_core::{
    element::Element,
    error::{Error, Result},
};
use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};

/// The only public input path reselects on a fresh, scoped tree before acting.
pub struct Session<B: Backend> {
    backend: Option<B>,
    plan: Plan,
    pid: NonZeroU32,
    failed: bool,
}

impl<B: Backend> Session<B> {
    /// # Errors
    /// Refuse unsupported policy before launch. Roll back partial acquisition.
    pub fn open(mut backend: B, plan: Plan) -> Result<Self> {
        plan.validate()?;
        backend.admit(&plan)?;
        let started = backend.open(&plan).and_then(|state| {
            if let Strategy::Attach { pid } = plan.strategy
                && pid != state.pid
            {
                return Err(stale());
            }
            plan.check(&state)?;
            Ok(state.pid)
        });
        match started {
            Ok(pid) => Ok(Self {
                backend: Some(backend),
                plan,
                pid,
                failed: false,
            }),
            Err(mut cause) => {
                if let Err(cleanup) = backend.close() {
                    cause = cause.details(serde_json::json!({"cleanup": cleanup.code}));
                }
                Err(cause)
            }
        }
    }

    #[must_use]
    pub fn pid(&self) -> NonZeroU32 {
        self.pid
    }

    fn call<T>(&mut self, request: impl FnOnce(&mut B) -> Result<T>) -> Result<T> {
        if self.failed {
            return Err(Error::new(
                "SESSION_STOPPED",
                "close the failed desktop session",
            ));
        }
        let result = request(self.backend.as_mut().ok_or_else(stale)?);
        if let Err(error) = &result {
            self.failed |= terminal(error);
        }
        result
    }

    fn verify(&mut self, state: &State) -> Result<()> {
        let result = if state.pid == self.pid {
            self.plan.check(state)
        } else {
            Err(stale())
        };
        self.failed |= result.is_err();
        result
    }

    /// # Errors
    /// Returns a presentation, identity, transport or tree error.
    pub fn observe(&mut self) -> Result<Snapshot> {
        let snapshot = self.call(B::observe)?;
        self.verify(&snapshot.state)?;
        snapshot.validate()?;
        Ok(snapshot)
    }

    /// Wait for new windows or accessibility changes using bounded backoff.
    /// The deadline limits polling. Each host call has its own transport bound.
    ///
    /// # Errors
    /// Returns observation errors or an expired wait.
    pub fn changed(&mut self, previous: &Snapshot, until: Instant) -> Result<Snapshot> {
        let mut delay = Duration::from_millis(25);
        while Instant::now() < until {
            let next = self.observe()?;
            if &next != previous {
                return Ok(next);
            }
            std::thread::sleep(delay.min(until.saturating_duration_since(Instant::now())));
            delay = (delay * 2).min(Duration::from_millis(400));
        }
        Err(Error::new(
            "CONDITION_TIMEOUT",
            "desktop observation did not change",
        ))
    }

    /// # Errors
    /// Requires a unique match and refuses protected controls.
    pub fn read(&mut self, element: &Element) -> Result<Control> {
        let snapshot = self.observe()?;
        let index = accessible(&snapshot, element)?;
        Ok(snapshot.controls[index].clone())
    }

    /// # Errors
    /// Refuse stale, ambiguous, protected, disabled or unsupported controls.
    /// Never retry when the result is uncertain.
    pub fn act(&mut self, element: &Element, action: &Action) -> Result<()> {
        if let Action::SetValue { value } = action
            && (value.len() > 65_536 || value.contains('\0'))
        {
            return Err(Error::invalid("invalid desktop value"));
        }
        let snapshot = self.observe()?;
        let index = accessible(&snapshot, element)?;
        if !snapshot.controls[index].enabled {
            return Err(Error::new(
                "ELEMENT_DISABLED",
                "desktop control is disabled",
            ));
        }
        let state = self.call(|backend| backend.perform(index, action))?;
        self.verify(&state)
            .map_err(|e| uncertain().details(serde_json::json!({"cause": e.code})))
    }

    /// # Errors
    /// Only capture a unique, exactly titled top-level window. No screen fallback.
    pub fn capture(&mut self, title: &str) -> Result<Vec<u8>> {
        if title.is_empty() {
            return Err(Error::invalid("capture requires a nonempty window title"));
        }
        let snapshot = self.observe()?;
        if !snapshot.complete {
            return Err(Error::new("INCONCLUSIVE", "desktop tree is incomplete"));
        }
        let mut windows = snapshot
            .controls
            .iter()
            .enumerate()
            .filter(|(_, c)| c.parent.is_none() && c.name == title);
        let (index, _) = windows
            .next()
            .ok_or_else(|| Error::new("ELEMENT_NOT_FOUND", "no matching window"))?;
        if windows.next().is_some() {
            return Err(Error::new("AMBIGUOUS_ELEMENT", "multiple windows match"));
        }
        self.call(|backend| backend.capture(index))
    }

    /// # Errors
    /// Reports release failure. Dropping instead only attempts cleanup.
    pub fn close(mut self) -> Result<()> {
        self.backend
            .take()
            .map_or(Ok(()), |mut backend| backend.close())
    }
}

impl<B: Backend> Drop for Session<B> {
    fn drop(&mut self) {
        if let Some(mut backend) = self.backend.take() {
            let _ = backend.close();
        }
    }
}

fn accessible(snapshot: &Snapshot, element: &Element) -> Result<usize> {
    let index = snapshot.resolve_validated(element)?;
    if snapshot.controls[index].protected {
        return Err(Error::new("PROTECTED_VALUE", "protected desktop control"));
    }
    Ok(index)
}

fn stale() -> Error {
    Error::new("STALE_TARGET", "desktop application identity changed")
}

pub(crate) fn terminal(error: &Error) -> bool {
    matches!(
        error.code.as_str(),
        "INPUT_UNCERTAIN"
            | "PRESENTATION_VIOLATION"
            | "STALE_TARGET"
            | "TARGET_EXITED"
            | "DESKTOP_DISCONNECTED"
    )
}
