//! Quiesce an authorized subagent subtree while suppressing late reports.
use super::{BTreeSet, Error, Session, Value, direct};
use std::collections::{BTreeMap, VecDeque};

/// Bound both tree expansion and repeated observations of busy state.
#[derive(Clone, Copy)]
pub struct Limit {
    pub sessions: usize,
    pub rounds: usize,
}

/// One complete host read. The host checks access before enumerating
/// children or inbox items. Supply all pages and only pending items.
pub struct State {
    pub session: Value,
    pub children: Vec<Value>,
    pub inbox: Vec<Value>,
    pub active: bool,
}

/// Each guard blocks report admission and new work until it drops.
/// Keep guards independent of mutable host access. Bound and authorize
/// every operation, including waits and individual descendants.
pub trait Drain {
    type Guard;
    /// # Errors
    /// Reject an unauthorized or replaced session before marking it.
    fn hold(&mut self, session: &Value) -> Result<Self::Guard, Error>;
    /// # Errors
    /// Reject incomplete lists, changed ownership or inaccessible sessions.
    fn read(&mut self, session: &Value) -> Result<State, Error>;
    /// # Errors
    /// Reject an uncertain removal or changed item.
    fn discard(&mut self, session: &Value, item: &Value) -> Result<(), Error>;
    /// # Errors
    /// Fail on an incomplete quiet job cancellation.
    fn quiet_jobs(&mut self, session: &Value) -> Result<(), Error>;
    /// # Errors
    /// Fail if interrupt without resumption or waiting for idle fails.
    fn interrupt_and_wait(&mut self, session: &Value) -> Result<(), Error>;
}

fn verify(expected: &Value, row: &Value) -> Result<(), Error> {
    if ["id", "parentID", "projectID", "location"]
        .iter()
        .any(|key| expected[*key] != row[*key])
    {
        return Err(Error::Response);
    }
    Ok(())
}

struct Tree<'a, G> {
    caller: &'a str,
    bindings: BTreeMap<String, (Value, G)>,
    pending: VecDeque<String>,
    limit: usize,
}

impl<G> Tree<'_, G> {
    fn admit(&mut self, session: Value, host: &mut impl Drain<Guard = G>) -> Result<(), Error> {
        let id = Session::check_owner(&session, None)?;
        if id == self.caller {
            return Err(Error::Response);
        }
        if let Some((prior, _)) = self.bindings.get(id) {
            return verify(prior, &session);
        }
        if self.bindings.len() >= self.limit {
            return Err(Error::Parameters);
        }
        let guard = host.hold(&session)?;
        self.pending.push_back(id.into());
        self.bindings.insert(id.into(), (session, guard));
        Ok(())
    }

    fn observe(
        &mut self,
        session: &Value,
        host: &mut impl Drain<Guard = G>,
    ) -> Result<State, Error> {
        let mut state = host.read(session)?;
        verify(session, &state.session)?;
        let mut ids = BTreeSet::new();
        for child in std::mem::take(&mut state.children) {
            if child["parentID"] != session["id"]
                || !ids.insert(Session::check_owner(&child, None)?.to_owned())
            {
                return Err(Error::Response);
            }
            self.admit(child, host)?;
        }
        Ok(state)
    }
}

/// Hold the reviewed tree, drain pending input, quietly cancel jobs on
/// both sides of interruption, and include children admitted during a
/// stop. All guards release on return. Reconcile partial effects on error.
///
/// # Errors
/// Rejects unrelated roots, stale observations, foreign inbox rows and
/// exhausted limits. Propagates host failures without replaying a write.
pub fn stop_tree(
    caller: &str,
    child: &Value,
    limit: Limit,
    host: &mut impl Drain,
) -> Result<(), Error> {
    let id = Session::check_owner(child, None)?;
    if !direct(child, caller, id) || limit.rounds == 0 {
        return Err(Error::Parameters);
    }
    let mut tree = Tree {
        caller,
        bindings: BTreeMap::new(),
        pending: VecDeque::new(),
        limit: limit.sessions,
    };
    tree.admit(child.clone(), host)?;
    for _ in 0..limit.rounds {
        while let Some(next) = tree.pending.pop_front() {
            let info = tree.bindings.get(&next).ok_or(Error::Response)?.0.clone();
            let state = tree.observe(&info, host)?;
            let mut items = BTreeSet::new();
            for item in &state.inbox {
                let item_id = item["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(Error::Response)?;
                if item["sessionID"] != next || !items.insert(item_id) {
                    return Err(Error::Response);
                }
            }
            for item in &state.inbox {
                host.discard(&info, item)?;
            }
            host.quiet_jobs(&info)?;
            let interrupted = host.interrupt_and_wait(&info);
            host.quiet_jobs(&info)?;
            interrupted?;
            tree.observe(&info, host)?;
        }
        let sessions: Vec<_> = tree
            .bindings
            .values()
            .map(|(info, _)| info.clone())
            .collect();
        for session in sessions {
            let state = tree.observe(&session, host)?;
            if state.active || !state.inbox.is_empty() {
                tree.pending
                    .push_back(Session::check_owner(&session, None)?.into());
            }
        }
        if tree.pending.is_empty() {
            return Ok(());
        }
    }
    Err(Error::Response)
}
