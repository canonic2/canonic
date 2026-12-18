//! Human-reviewed policy administration without terminal dependencies.
use crate::review::{
    Checkpoint, Context, Error, project,
    storage::{Store, history},
};
use serde_json::{Value, json};
use std::path::Path;

pub(in crate::review) struct History {
    before: Value,
    enabled: Option<bool>,
    limit: Option<usize>,
    purge: bool,
}

impl History {
    pub(in crate::review) fn new(
        context: &Context,
        enabled: Option<bool>,
        limit: Option<usize>,
        purge: bool,
    ) -> Result<Self, Error> {
        if limit.is_some_and(|v| !(1..=10000).contains(&v)) {
            return Err(Error::Invalid("history limit must be 1..10000"));
        }
        let state = project::checkpoint(context)?;
        Ok(Self {
            before: json!({"enabled":state.settings.history_enabled,"limit":state.settings.history_limit,"generation":state.history_generation}),
            enabled,
            limit,
            purge,
        })
    }

    pub(in crate::review) fn review(&self) -> Value {
        json!({"operation":"history settings","before":self.before,
            "after":{"enabled":self.enabled.unwrap_or(self.before["enabled"].as_bool().unwrap_or(true)),"limit":self.limit.map_or_else(||self.before["limit"].clone(),|v|json!(v))},"purge":self.purge})
    }

    pub(in crate::review) fn commit(
        self,
        context: &Context,
        checkpoint: Checkpoint<'_>,
    ) -> Result<Value, Error> {
        Store::open(Path::new(&context.project_root))?.update_checkpoint(context, checkpoint, |state| {
            if json!({"enabled":state.settings.history_enabled,"limit":state.settings.history_limit,"generation":state.history_generation}) != self.before { return Err(Error::StaleSnapshot); }
            // The settings live in the policy files; this writes them there.
            let enabled = self.enabled.unwrap_or(state.settings.history_enabled);
            let limit = self.limit.unwrap_or(state.settings.history_limit);
            if (enabled, limit) != (state.settings.history_enabled, state.settings.history_limit) {
                crate::review::settings::write(context, &crate::review::settings::history(enabled, limit))?;
            }
            state.history_previous_limit = Some(state.settings.history_limit);
            state.settings.history_enabled = enabled;
            state.settings.history_limit = limit;
            if self.purge {
                state.events.clear();
                state.operator["history_retired_generations"] = json!(state.operator["bootstrap"]["history_recovery"]
                    .as_array().into_iter().flatten().take(2).cloned().collect::<Vec<_>>());
            }
            state.trim();
            state.history_control = true;
            if self.purge || self.limit.is_some() {
                state.history_generation = history::generation()?;
                state.history_owner = None;
                state.history_rewrite = Some(self.purge);
            }
            Ok(json!({"schema_version":1,"enabled":state.settings.history_enabled,"limit":state.settings.history_limit,"purged":self.purge}))
        })
    }
}

pub(in crate::review) struct Reject {
    entries: Vec<(String, Value)>,
    batch: bool,
    revision: String,
    reason: Option<String>,
}

impl Reject {
    pub(in crate::review) fn new(
        context: &Context,
        id: &str,
        reason: Option<&str>,
    ) -> Result<Self, Error> {
        Self::new_many(context, &[id.to_owned()], false, reason)
    }

    pub(in crate::review) fn new_many(
        context: &Context,
        ids: &[String],
        batch: bool,
        reason: Option<&str>,
    ) -> Result<Self, Error> {
        let ids =
            crate::review::batch::validate_items(ids, crate::review::batch::MAX_REVIEW_ITEMS)?;
        if reason.is_some_and(|r| r.len() > 4096) {
            return Err(crate::policy::Error::Limit.into());
        }
        let store = Store::open(Path::new(&context.project_root))?;
        let mut state = project::checkpoint(context)?;
        let mut entries = Vec::with_capacity(ids.len());
        for id in ids {
            let proposal = state
                .proposals
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or(Error::Missing)?;
            store.hydrate_proposal(proposal)?;
            if proposal.status != "pending" {
                return Err(Error::Invalid("proposal is terminal or stale"));
            }
            if proposal.policy_revision != state.policy_revision {
                return Err(Error::StaleSnapshot);
            }
            entries.push((id, proposal.public()));
        }
        Ok(Self {
            entries,
            batch,
            revision: state.policy_revision,
            reason: reason.map(str::to_owned),
        })
    }

    pub(in crate::review) fn review(&self) -> Value {
        if !self.batch && self.entries.len() == 1 {
            return json!({"operation":"reject policy proposal","proposal":self.entries[0].1,"reason":self.reason});
        }
        let proposals: Vec<&Value> = self.entries.iter().map(|(_, before)| before).collect();
        json!({"operation":"reject policy proposals","proposals":proposals,"reason":self.reason})
    }

    pub(in crate::review) fn commit(
        self,
        context: &Context,
        checkpoint: Checkpoint<'_>,
    ) -> Result<Value, Error> {
        let store = Store::open(Path::new(&context.project_root))?;
        store.update_checkpoint(context, checkpoint, |state| {
            if state.policy_revision != self.revision {
                return Err(Error::StaleSnapshot);
            }
            let mut indices = Vec::with_capacity(self.entries.len());
            for (id, before) in &self.entries {
                let index = state
                    .proposals
                    .iter()
                    .position(|p| p.id == *id)
                    .ok_or(Error::Missing)?;
                store.hydrate_proposal(&mut state.proposals[index])?;
                if state.proposals[index].public() != *before {
                    return Err(Error::StaleSnapshot);
                }
                indices.push(index);
            }
            let operator = crate::review::approvals::operator_identity(context);
            let mut outcomes = Vec::with_capacity(indices.len());
            for ((id, _), index) in self.entries.iter().zip(indices) {
                crate::review::proposal_lifecycle::close(
                    &mut state.proposals[index],
                    "rejected",
                    "rejected",
                );
                state.proposals[index].operator = Some(operator.clone());
                let mut event = state.event(
                    "proposal_rejected",
                    context,
                    json!({"proposal_id":id}),
                    json!({"operator_reason":self.reason}),
                    json!({"policy_revision":state.policy_revision}),
                );
                event["operator"] = operator.clone();
                state.record(event);
                outcomes.push(crate::review::batch::ItemOutcome {
                    item: id.clone(),
                    result: Ok(state.proposals[index].public()),
                });
            }
            if !self.batch && outcomes.len() == 1 {
                return outcomes.pop().expect("single reject outcome").result;
            }
            Ok(crate::review::batch::envelope(
                outcomes,
                Some(json!(state.policy_revision)),
            ))
        })
    }
}
