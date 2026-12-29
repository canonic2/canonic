//! Explicit dependency order, rollback and reverse shutdown.
use super::{Application, Controller, Failure, Result};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

trait Service: Send + Sync {
    fn ensure(&self, deadline: Instant) -> Result<()>;
    fn ready(&self) -> bool;
    fn stop(&self, deadline: Instant) -> Result<()>;
}

impl<C: Controller> Service for Application<C> {
    fn ensure(&self, deadline: Instant) -> Result<()> {
        self.ensure_running(deadline).map(drop)
    }

    fn ready(&self) -> bool {
        self.current().is_some()
    }

    fn stop(&self, deadline: Instant) -> Result<()> {
        self.stop(deadline)
    }
}

struct Entry {
    app: Arc<dyn Service>,
    after: Vec<usize>,
}

/// Owns lifecycle authority for its members. Register dependencies first.
/// Names refer only to earlier entries, so cycles cannot be constructed.
#[derive(Default)]
pub struct Group {
    names: BTreeMap<String, usize>,
    entries: Vec<Entry>,
}

impl Group {
    /// Register an application without launching it.
    /// # Errors
    /// Refuses empty or duplicate names, duplicate members and unknown dependencies.
    pub fn add<C: Controller>(
        &mut self,
        name: &str,
        app: Arc<Application<C>>,
        after: &[&str],
    ) -> Result<()> {
        let app: Arc<dyn Service> = app;
        if name.is_empty()
            || self.names.contains_key(name)
            || self
                .entries
                .iter()
                .any(|entry| Arc::ptr_eq(&entry.app, &app))
        {
            return Err(Failure::Invalid);
        }
        let after = after
            .iter()
            .map(|key| self.names.get(*key).copied().ok_or(Failure::Invalid))
            .collect::<Result<_>>()?;
        self.names.insert(name.to_owned(), self.entries.len());
        self.entries.push(Entry { app, after });
        Ok(())
    }

    /// Start members after their dependencies are ready. Startup failure
    /// requests reverse shutdown of the attempted prefix, including the failed member.
    /// Rollback gets a separate ten-second deadline.
    /// # Errors
    /// Returns startup failure or Cleanup if rollback did not settle in time.
    pub fn start(&mut self, deadline: Instant) -> Result<()> {
        for (index, entry) in self.entries.iter().enumerate() {
            let result = if self.dependencies_ready(entry) {
                entry.app.ensure(deadline)
            } else {
                Err(Failure::Unhealthy)
            };
            let attempted = &self.entries[..=index];
            let result = result.and_then(|()| {
                if attempted.iter().all(|member| member.app.ready()) {
                    Ok(())
                } else {
                    Err(Failure::Unhealthy)
                }
            });
            if let Err(error) = result {
                Self::stop_entries(attempted, Instant::now() + Duration::from_secs(10))
                    .map_err(|_| Failure::Cleanup)?;
                return Err(error);
            }
        }
        Ok(())
    }

    fn dependencies_ready(&self, entry: &Entry) -> bool {
        entry
            .after
            .iter()
            .all(|&index| self.entries[index].app.ready())
    }

    /// Stop dependents of unavailable services. Call on health changes.
    /// # Errors
    /// Returns a dependent's shutdown error.
    pub fn reconcile(&mut self, deadline: Instant) -> Result<()> {
        let mut available = Vec::with_capacity(self.entries.len());
        let mut blocked = Vec::new();
        for entry in &self.entries {
            let ready = entry.after.iter().all(|&index| available[index]);
            available.push(ready && entry.app.ready());
            if !ready {
                blocked.push(entry);
            }
        }
        for entry in blocked.into_iter().rev() {
            entry.app.stop(deadline)?;
        }
        Ok(())
    }

    /// Stop in reverse order. Leave prerequisites running if a stop is unresolved.
    /// # Errors
    /// Retry a timeout to resume. A terminal Cleanup error requires manual
    /// profile recovery and stopping earlier members through their own handles.
    pub fn stop(&mut self, deadline: Instant) -> Result<()> {
        Self::stop_entries(&self.entries, deadline)
    }

    fn stop_entries(entries: &[Entry], deadline: Instant) -> Result<()> {
        for entry in entries.iter().rev() {
            entry.app.stop(deadline)?;
        }
        Ok(())
    }
}
