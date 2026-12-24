//! Decide when a child can report, independently of storage and delivery.
//! Use a coherent snapshot under the application's admission lock. The
//! host owns cancellation, wakeups, retries and each notification claim.
use super::super::Outcome;
use super::{Child, Error, Value, current, identifier, json, valid};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Choose per-idle reporting or combine successful rounds until the
/// child's background work and pending intake have drained.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Policy {
    EachIdle,
    Join,
}

/// Private application checkpoint. Retain the original lower bound while
/// held, including over restart. Never reuse a generation for a new job.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Round {
    pub(super) parent: String,
    pub(super) child: String,
    pub(super) project: String,
    agent: String,
    display: Option<String>,
    pub(super) generation: u64,
    after: Option<u64>,
    pub(super) policy: Policy,
}

/// Supply the entire authorized subtree, parent before child. Jobs are
/// running or awaiting acknowledgement. Exclude acknowledged jobs.
/// Active excludes cancelled and stopping descendants. Inbox contains
/// pending rows only. No list is inferred from timing.
#[derive(Default)]
pub struct Work<'a> {
    pub descendants: &'a [Value],
    pub jobs: &'a [Value],
    pub active: &'a [&'a str],
    pub inbox: &'a [Value],
}

pub enum Decision<'a> {
    /// Retain the checkpoint and observe again when state changes.
    Wait,
    /// The idle child has pending intake. Wake it on recovery.
    Wake,
    /// Review the result and claim the notification before delivery.
    Ready(Notice<'a>),
}

/// A proposed report. Text and job identifiers remain private until
/// approved. A missing body leaves fallback and error wording to the app.
pub struct Notice<'a> {
    idle: u64,
    pub text: Option<String>,
    outcome: Outcome,
    pub outstanding: Vec<Running<'a>>,
    round: &'a Round,
}

pub enum Running<'a> {
    Job(&'a Value),
    /// A live descendant with no matching running subagent job.
    Session(&'a str),
}

impl Notice<'_> {
    pub(super) fn matches(&self, child: &Child<'_>, info: &Value) -> bool {
        child.session.id() == self.round.child
            && child.project == self.round.project
            && child.parent == self.round.parent
            && child.agent == self.round.agent
            && info["outcome"]
                == match self.outcome {
                    Outcome::Succeeded => "succeeded",
                    Outcome::Failed => "failed",
                    Outcome::Interrupted => "interrupted",
                }
    }

    #[must_use]
    pub fn idle(&self) -> u64 {
        self.idle
    }

    #[must_use]
    pub fn outcome(&self) -> Outcome {
        self.outcome
    }

    /// State for a parent-facing progress indicator. The child may have
    /// succeeded while its descendants are still working.
    #[must_use]
    pub fn state(&self) -> &'static str {
        if self.outcome == Outcome::Succeeded && !self.outstanding.is_empty() {
            "running"
        } else {
            self.status()
        }
    }

    fn status(&self) -> &'static str {
        match self.outcome {
            Outcome::Succeeded => "completed",
            Outcome::Failed => "error",
            Outcome::Interrupted => "cancelled",
        }
    }

    /// Native synthetic message metadata describes the child's outcome.
    #[must_use]
    pub fn metadata(&self) -> Value {
        json!({"source":"subagent","childID":self.round.child,
            "agent":self.round.display.as_ref().unwrap_or(&self.round.agent),"state":self.status()})
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, Error> {
    value[key]
        .as_str()
        .filter(|s| valid(s))
        .ok_or(Error::Response)
}

impl Round {
    /// Start reporting for one confirmed, eligible background job.
    /// Supply the resolved agent name for native job metadata. Omit it
    /// to use the role ID. The name never authorizes a role change.
    /// Store this checkpoint alongside the project, server and job claim.
    /// Pass `None` only when restoring a job without a starting cursor.
    /// It can report only the latest qualifying assistant response.
    ///
    /// # Errors
    /// Rejects incomplete, archived and unrelated child sessions.
    pub fn begin(
        parent: &str,
        info: &Value,
        display: Option<&str>,
        generation: u64,
        after: impl Into<Option<u64>>,
        policy: Policy,
    ) -> Result<Self, Error> {
        let child = field(info, "id")?;
        if display.is_some_and(|s| !valid(s))
            || !current(info)
            || !identifier(parent, "ses")
            || !identifier(child, "ses")
            || parent == child
            || info["parentID"] != parent
        {
            return Err(Error::Response);
        }
        Ok(Self {
            parent: parent.into(),
            child: child.into(),
            project: field(info, "projectID")?.into(),
            agent: field(info, "agent")?.into(),
            display: display.map(str::to_owned),
            generation,
            after: after.into(),
            policy,
        })
    }

    pub(super) fn confirm(&self, info: &Value, generation: u64) -> Result<(), Error> {
        let bound = Self::begin(
            &self.parent,
            info,
            self.display.as_deref(),
            generation,
            self.after,
            self.policy,
        )?;
        if self != &bound {
            return Err(Error::Response);
        }
        Ok(())
    }

    /// Reconcile an idle observation with a fresh session and job
    /// generation. Pass the child's ordered (sequence, message) history.
    /// For a native message list request ascending order on the first
    /// page and follow its cursors. The default order is newest first.
    /// Never send a second notice on a server that already does so.
    ///
    /// # Errors
    /// Refuses stale bindings, unrelated activity, missing outcomes and
    /// unordered or malformed history. Discard a decision on any concurrent
    /// change, including parent shutdown or a new admission.
    pub fn assess<'a, 'm>(
        &'a self,
        info: &Value,
        generation: u64,
        work: &Work<'a>,
        messages: impl IntoIterator<Item = (u64, &'m Value)>,
    ) -> Result<Decision<'a>, Error> {
        self.confirm(info, generation)?;
        let Some(idle) = info["time"]["idle"].as_u64() else {
            return Ok(Decision::Wait);
        };
        if work.active.contains(&self.child.as_str())
            || info["time"]
                .get("busy")
                .is_some_and(|t| t.as_u64().is_none_or(|busy| busy >= idle))
        {
            return Ok(Decision::Wait);
        }
        let outcome = match field(info, "outcome")? {
            "succeeded" => Outcome::Succeeded,
            "failed" => Outcome::Failed,
            "interrupted" => Outcome::Interrupted,
            _ => return Err(Error::Response),
        };
        let mut tree = work.inspect(&self.child, &self.parent, &self.project)?;
        if self.policy == Policy::Join {
            if outcome == Outcome::Succeeded {
                if tree.wake {
                    return Ok(Decision::Wake);
                }
                if tree.blocked {
                    return Ok(Decision::Wait);
                }
            }
            tree.running.clear();
        }
        let text = if outcome == Outcome::Succeeded {
            self.extract(messages)?
        } else {
            None
        };
        Ok(Decision::Ready(Notice {
            idle,
            outcome,
            text,
            outstanding: tree.running,
            round: self,
        }))
    }

    fn extract<'m>(
        &self,
        messages: impl IntoIterator<Item = (u64, &'m Value)>,
    ) -> Result<Option<String>, Error> {
        let mut last_seq = None;
        let mut last = None;
        let mut final_answer = None;
        let mut parts = Vec::new();
        for (seq, row) in messages {
            if last_seq.replace(seq).is_some_and(|prior| prior >= seq) {
                return Err(Error::Response);
            }
            if self.after.is_some_and(|after| seq <= after) {
                continue;
            }
            match field(row, "type")? {
                "assistant" => {
                    let complete = row["time"]["completed"].is_u64() && row.get("error").is_none();
                    if self.policy == Policy::Join || complete {
                        last = complete.then_some(row);
                    }
                }
                "idle" if self.policy == Policy::Join => {
                    if self.after.is_none() {
                        final_answer = last.take().or(final_answer);
                    } else {
                        append(&mut parts, last.take())?;
                    }
                }
                _ => {}
            }
        }
        append(&mut parts, last.or(final_answer))?;
        Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
    }
}

fn append<'a>(parts: &mut Vec<&'a str>, last: Option<&'a Value>) -> Result<(), Error> {
    if let Some(row) = last {
        for part in row["content"].as_array().ok_or(Error::Response)? {
            if part["type"] == "text" {
                let text = part["text"].as_str().ok_or(Error::Response)?;
                if !text.is_empty() {
                    parts.push(text);
                }
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct Tree<'a> {
    wake: bool,
    blocked: bool,
    running: Vec<Running<'a>>,
}

impl<'a> Work<'a> {
    #[cfg(feature = "relay")]
    pub(crate) fn busy_child(&self, root: &Value) -> Result<bool, Error> {
        let tree = self.inspect(
            field(root, "id")?,
            field(root, "parentID")?,
            field(root, "projectID")?,
        )?;
        Ok(!tree.running.is_empty()
            || self.inbox.iter().any(|item| {
                matches!(item["type"].as_str(), Some("user" | "synthetic"))
                    && matches!(item["delivery"].as_str(), Some("steer" | "queue"))
            }))
    }

    /// Return running jobs and otherwise untracked active descendants
    /// for a top-level session. Exclude the root from the active list.
    ///
    /// # Errors
    /// Rejects a child root, inconsistent ownership, duplicate jobs or
    /// unrelated descendants.
    pub fn outstanding(&self, root: &Value) -> Result<Vec<Running<'a>>, Error> {
        let id = super::super::Session::check_owner(root, None)?;
        if root.get("parentID").is_some() || self.active.contains(&id) {
            return Err(Error::Response);
        }
        Ok(self.inspect(id, "", field(root, "projectID")?)?.running)
    }

    fn inspect(&self, child: &str, parent_id: &str, project: &str) -> Result<Tree<'a>, Error> {
        let mut parents = BTreeMap::from([(child, parent_id)]);
        for info in self.descendants {
            let id = field(info, "id")?;
            let parent = field(info, "parentID")?;
            if !identifier(id, "ses")
                || id == parent_id
                || !parents.contains_key(parent)
                || info["projectID"] != project
                || parents.insert(id, parent).is_some()
            {
                return Err(Error::Response);
            }
        }
        let mut tree = Tree::default();
        let mut seen = BTreeSet::new();
        let mut tracked = BTreeSet::new();
        for job in self.jobs {
            let owner = field(job, "sessionID")?;
            let kind = field(job, "kind")?;
            let status = field(job, "status")?;
            if !parents.contains_key(owner)
                || !seen.insert(field(job, "id")?)
                || !matches!(kind, "codemode" | "shell" | "image" | "video" | "subagent")
                || !matches!(status, "running" | "completed" | "error" | "cancelled")
            {
                return Err(Error::Response);
            }
            if kind == "subagent" {
                let id = field(job, "childSessionID")?;
                if parents.get(id) != Some(&owner) {
                    return Err(Error::Response);
                }
                if status == "running" {
                    tracked.insert(id);
                }
            }
            tree.blocked |= kind != "shell" || job["persistent"] != true;
            if status == "running" {
                tree.running.push(Running::Job(job));
            }
        }
        for &id in self.active {
            if !parents.contains_key(id) {
                return Err(Error::Response);
            }
            tree.blocked = true;
            if tracked.insert(id) {
                tree.running.push(Running::Session(id));
            }
        }
        for item in self.inbox {
            let owner = field(item, "sessionID")?;
            if !parents.contains_key(owner) {
                return Err(Error::Response);
            }
            if matches!(field(item, "type")?, "user" | "synthetic")
                && matches!(field(item, "delivery")?, "steer" | "queue")
            {
                tree.blocked = true;
                tree.wake |= owner == child;
            }
        }
        Ok(tree)
    }
}
