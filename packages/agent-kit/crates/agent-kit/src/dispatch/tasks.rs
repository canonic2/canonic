//! Live delegation relationships. Only the supervisor can authorize and
//! execute work. Native agent reports never insert tasks into this tree.
use super::{Binding, busy, stale};
use crate::relay::{Result, error};
use std::collections::{BTreeMap, BTreeSet};

/// The host defines the meaning of each grant, including any account or path
/// restrictions. Delegation can only remove grants.
pub struct Task {
    pub binding: Binding,
    pub grants: BTreeSet<String>,
    parent: Option<u64>,
    children: BTreeSet<u64>,
    stopping: bool,
}

impl Task {
    #[must_use]
    pub fn parent(&self) -> Option<u64> {
        self.parent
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
}

impl Tasks {
    #[must_use]
    pub fn new(binding: Binding, grants: BTreeSet<String>) -> Self {
        let root = Task {
            binding,
            grants,
            parent: None,
            children: BTreeSet::new(),
            stopping: false,
        };
        Self {
            next: 0,
            live: BTreeMap::from([(0, root)]),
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
    /// Rejects a missing or stopping parent and any requested grant outside its scope.
    pub fn delegate(
        &mut self,
        parent: u64,
        binding: Binding,
        grants: BTreeSet<String>,
    ) -> Result<u64> {
        let owner = self
            .live
            .get_mut(&parent)
            .filter(|task| !task.stopping)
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
                children: BTreeSet::new(),
                stopping: false,
            },
        );
        Ok(id)
    }

    /// Mark the subtree stopping, returning newly affected tasks in child-first
    /// order for the supervisor to interrupt. Repeated stops are idempotent.
    ///
    /// # Errors
    /// Rejects unknown or already settled tasks.
    pub fn stop(&mut self, id: u64) -> Result<Vec<u64>> {
        let mut pending = vec![id];
        let mut order = Vec::new();
        while let Some(key) = pending.pop() {
            let task = self.live.get_mut(&key).ok_or_else(stale)?;
            if !task.stopping {
                task.stopping = true;
                order.push(key);
                pending.extend(task.children.iter().copied());
            }
        }
        order.reverse();
        Ok(order)
    }

    /// Release after the supervisor confirms the task has ended. The returned
    /// parent ID identifies the thread to wake or deliver the result to.
    ///
    /// # Errors
    /// Rejects duplicate completion or a task with outstanding children.
    pub fn finish(&mut self, id: u64) -> Result<Option<u64>> {
        let task = self.live.get(&id).ok_or_else(stale)?;
        if !task.children.is_empty() {
            return Err(busy());
        }
        let parent = task.parent;
        if let Some(owner) = parent {
            self.live
                .get_mut(&owner)
                .ok_or_else(stale)?
                .children
                .remove(&id);
        }
        self.live.remove(&id);
        Ok(parent)
    }
}
