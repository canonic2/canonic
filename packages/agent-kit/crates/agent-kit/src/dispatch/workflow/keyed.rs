//! Opt-in first-writer semantics for workflow starts. The host resolves
//! permissions before lookup and supplies the parent and wait identities.
use super::{Definition, Result, Run, Start, Store, Trigger, Value, valid};
use serde::{Deserialize, Serialize};

/// Identify a standalone start or the exact parent waiting for a result.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Parent {
    #[default]
    Standalone,
    Wait {
        run_id: String,
        wait: String,
    },
}

/// Private metadata saved atomically with a keyed run. Use null for no subject.
#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    pub parent: Parent,
    pub subject: Value,
}

/// Only the caller that saved the run receives `created: true`. Either
/// caller may attempt to claim ready work using this exact receipt.
pub struct Admission {
    pub run: Run,
    pub created: bool,
}

impl Run {
    /// The original invocation, if this run used [`Store::start_keyed`].
    #[must_use]
    pub fn invocation(&self) -> Option<&Invocation> {
        self.invocation.as_ref()
    }

    pub(super) fn valid_invocation(&self) -> bool {
        match (self.schema, &self.invocation) {
            (1, None) => true,
            (2, Some(invocation)) => {
                self.preparation.is_none()
                    && match &invocation.parent {
                        Parent::Standalone => true,
                        Parent::Wait { run_id, wait } => {
                            valid(run_id) && valid(wait) && *run_id != self.id()
                        }
                    }
            }
            _ => false,
        }
    }

    pub(super) fn accepts_retry(&self, retry: &Self, across_versions: bool) -> bool {
        if self.trigger != retry.trigger
            || (self.definition != retry.definition
                && (!across_versions || self.definition.version == retry.definition.version))
        {
            return false;
        }
        match (&self.invocation, &retry.invocation) {
            (Some(original), Some(attempt)) => original.parent == attempt.parent,
            (None, None) => {
                self.input == retry.input
                    && retry
                        .preparation
                        .as_ref()
                        .is_none_or(|plan| plan.matches(self))
            }
            _ => false,
        }
    }
}

impl Store {
    /// Start once per workflow name and key, or return the stored run.
    /// The first input, subject and definition win, even if the creator
    /// disconnects before dispatch. The trigger and parent must still
    /// match. Use [`Self::start`] for strict input equality.
    ///
    /// # Errors
    /// Rejects invalid starts, incompatible retries and mixing keyed and
    /// strict deliveries. A competing writer can hold the nonblocking
    /// lock. Retry that contention after it releases the lock.
    pub fn start_keyed(
        &self,
        definition: Definition,
        key: &str,
        trigger: Trigger,
        input: Value,
        invocation: Invocation,
        now_ms: u64,
    ) -> Result<Admission> {
        self.begin(
            definition,
            key,
            trigger,
            input,
            now_ms,
            Start::Keyed(invocation),
        )
    }
}
