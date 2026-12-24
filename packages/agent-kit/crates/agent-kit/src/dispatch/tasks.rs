//! Live delegation relationships. Only the supervisor can authorize and
//! execute work. Native agent reports never insert tasks into this tree.
use super::{Binding, busy, stale};
use crate::relay::{Result, error};
use std::collections::{BTreeMap, BTreeSet};

mod results;
mod store;
mod turn;
pub use results::{
    Acknowledgement, Batch, ChildResult, Consumption, DeliveryFailures, PromptStart, Receipt,
    StartFailure,
};
pub use store::TaskStore;
pub use turn::{Recovery, TaskTurn};

fn nonce() -> Result<[u8; 16]> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| error("agent_receipt", "Cannot issue task receipt"))?;
    Ok(bytes)
}

/// Which follow-ups may notify their parent. Neither mode grants access
/// to the child's messages or starts a provider turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParentUpdates {
    /// The supervisor may offer reviewed output or surface a question.
    Notify,
    /// Keep ownership and stop propagation without a notification.
    ObserveOnly,
}

/// The host defines the meaning of each grant, including any account or path
/// restrictions. Delegation can only remove grants.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub binding: Binding,
    pub grants: BTreeSet<String>,
    parent: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    observe_only: bool,
    #[serde(skip)]
    children: BTreeSet<u64>,
    stopping: bool,
    turn: Option<turn::Attempt>,
    inbox: results::Inbox,
}

impl Task {
    #[must_use]
    pub fn parent(&self) -> Option<u64> {
        self.parent
    }

    /// The ownership link remains visible even after a stop. Use
    /// [`Self::recipient`] to decide whether to offer a parent update.
    #[must_use]
    pub fn parent_updates(&self) -> ParentUpdates {
        if self.observe_only {
            ParentUpdates::ObserveOnly
        } else {
            ParentUpdates::Notify
        }
    }

    /// Potential recipient of a question, wait hint or result. Check the
    /// host's current authorization and parent readiness separately.
    #[must_use]
    pub fn recipient(&self) -> Option<u64> {
        self.parent.filter(|_| !self.observe_only && !self.stopping)
    }

    #[must_use]
    pub fn children(&self) -> &BTreeSet<u64> {
        &self.children
    }

    #[must_use]
    pub fn stopping(&self) -> bool {
        self.stopping
    }
}

/// In-memory supervisor for one group of delegated runs. Only live tasks are
/// retained. The root has ID zero. Keep IDs scoped to their originating group.
pub struct Tasks {
    next: u64,
    live: BTreeMap<u64, Task>,
    transaction: Option<[u8; 16]>,
}

impl Tasks {
    #[must_use]
    pub fn new(binding: Binding, grants: BTreeSet<String>) -> Self {
        let root = Task {
            binding,
            grants,
            parent: None,
            observe_only: false,
            children: BTreeSet::new(),
            stopping: false,
            turn: None,
            inbox: results::Inbox::default(),
        };
        Self {
            next: 0,
            live: BTreeMap::from([(0, root)]),
            transaction: None,
        }
    }

    #[must_use]
    pub fn get(&self, id: u64) -> Option<&Task> {
        self.live.get(&id)
    }

    /// Admit a parallel child only after the host approves its target, resource
    /// limits, isolation and effective grants. This does not spawn a process.
    ///
    /// # Errors
    /// Rejects a missing, waiting or stopping parent and grants outside its scope.
    pub fn delegate(
        &mut self,
        parent: u64,
        binding: Binding,
        grants: BTreeSet<String>,
    ) -> Result<u64> {
        self.delegate_with(parent, binding, grants, ParentUpdates::Notify)
    }

    /// Admit a child with an explicit notification policy. The selection
    /// applies to this task only, including all its recovered attempts.
    ///
    /// # Errors
    /// Enforces the same parent and grant checks as [`Self::delegate`].
    pub fn delegate_with(
        &mut self,
        parent: u64,
        binding: Binding,
        grants: BTreeSet<String>,
        updates: ParentUpdates,
    ) -> Result<u64> {
        let owner = self
            .live
            .get_mut(&parent)
            .filter(|task| !task.stopping && !task.turn().is_some_and(TaskTurn::waiting))
            .ok_or_else(stale)?;
        if !grants.is_subset(&owner.grants) {
            return Err(error(
                "agent_permission",
                "Delegation would broaden the parent's grants",
            ));
        }
        let id = self.next.checked_add(1).ok_or_else(stale)?;
        self.next = id;
        owner.children.insert(id);
        self.live.insert(
            id,
            Task {
                binding,
                grants,
                parent: Some(parent),
                observe_only: updates == ParentUpdates::ObserveOnly,
                children: BTreeSet::new(),
                stopping: false,
                turn: None,
                inbox: results::Inbox::default(),
            },
        );
        Ok(id)
    }

    /// Authorize future updates for a specific live child after the
    /// parent explicitly asks to be notified. Never replay earlier events.
    ///
    /// # Errors
    /// Rejects a foreign parent, a stopped task or an expired attachment.
    pub fn request_updates(&mut self, parent: u64, child: u64) -> Result<()> {
        let task = self.live.get_mut(&child).ok_or_else(stale)?;
        if task.stopping || task.parent != Some(parent) {
            return Err(stale());
        }
        task.observe_only = false;
        Ok(())
    }

    /// Mark the subtree stopping, returning newly affected tasks in child-first
    /// order for the supervisor to interrupt. Repeated stops are idempotent.
    ///
    /// # Errors
    /// Rejects unknown or already settled tasks.
    pub fn stop(&mut self, id: u64) -> Result<Vec<u64>> {
        self.stop_with(id, |_, _| true)
    }

    /// Check every newly affected task before marking any of them. Read
    /// current authority under the host's lock. Perform no interruptions
    /// in the callback. After committing, use the returned child-first
    /// order and recheck any authority that may have changed.
    ///
    /// # Errors
    /// Leaves the tree intact for an unknown task or a refused descendant.
    pub fn stop_with(
        &mut self,
        id: u64,
        mut allow: impl FnMut(u64, &Task) -> bool,
    ) -> Result<Vec<u64>> {
        let mut pending = vec![id];
        let mut order = Vec::new();
        while let Some(key) = pending.pop() {
            let task = self.live.get(&key).ok_or_else(stale)?;
            if !task.stopping {
                if !allow(key, task) {
                    return Err(error("agent_permission", "Task stop refused"));
                }
                order.push(key);
                pending.extend(task.children.iter().copied());
            }
        }
        order.reverse();
        for key in &order {
            self.live.get_mut(key).ok_or_else(stale)?.stopping = true;
        }
        Ok(order)
    }

    /// Release after the supervisor confirms the task has ended. The returned
    /// parent ID identifies the thread to wake or deliver the result to.
    /// An observe-only child returns no recipient.
    ///
    /// # Errors
    /// Rejects duplicate completion, unfinished turns, outstanding children or undelivered
    /// results. Explicitly stopped parents discard their inbox on release.
    pub fn finish(&mut self, id: u64) -> Result<Option<u64>> {
        let task = self.settled(id)?;
        let recipient = task.parent.filter(|_| !task.observe_only);
        self.release(id, task.parent);
        Ok(recipient)
    }

    pub(super) fn settled(&self, id: u64) -> Result<&Task> {
        let task = self.live.get(&id).ok_or_else(stale)?;
        if let Some(parent) = task.parent
            && !self
                .live
                .get(&parent)
                .is_some_and(|owner| owner.children.contains(&id))
        {
            return Err(stale());
        }
        if !task.children.is_empty()
            || (!task.stopping && (task.pending_results() != 0 || task.turn.is_some()))
        {
            return Err(busy());
        }
        Ok(task)
    }

    fn release(&mut self, id: u64, parent: Option<u64>) {
        if let Some(owner) = parent.and_then(|owner| self.live.get_mut(&owner)) {
            owner.children.remove(&id);
        }
        self.live.remove(&id);
    }
}
