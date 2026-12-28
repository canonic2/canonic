//! An interrupted publication, assessed before `hub setup` prepares its own
//! review. When every affected entry still holds its accepted prior or desired
//! value, setup finishes it exactly as accepted. When an entry holds another
//! value, the review lists the changed entries and offers to discard the
//! unfinished publication: changed entries keep their current values, written
//! entries keep their values and ownership, unwritten effects are dropped and
//! the operation is recorded as discarded.

use super::{
    Environment, Error, Operation, OperationState, Result, Root, claude_approvals,
    finish_operation, hooks, lock, observed, projection::EntryKey, state,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// What one accepted effect's entry holds now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Observation {
    /// The accepted desired value: already written.
    Desired,
    /// The accepted prior value: finishing writes it.
    Before,
    /// Another value, or a file Hub cannot read: the publication cannot be
    /// finished as accepted.
    Changed,
    /// The approval is present but its registration no longer matches. A
    /// journaled write still holds ownership if the operation is discarded.
    UnverifiedApproval { written: bool },
}

impl Observation {
    fn conflicts(self) -> bool {
        matches!(self, Self::Changed | Self::UnverifiedApproval { .. })
    }
}

/// The one unfinished publication at a scope, with its effects observed.
pub(crate) struct Unfinished {
    root: Root,
    operation: Operation,
    receipts: Option<Vec<u8>>,
    documents: BTreeMap<String, Option<String>>,
    observations: Vec<Observation>,
    source: Option<(Option<String>, Observation)>,
    diagnostics: BTreeSet<String>,
}

impl Unfinished {
    pub(crate) fn retained_bytes(&self, limit: usize) -> usize {
        let inputs = self.receipts.as_ref().map_or(0, Vec::len)
            + self.diagnostics.iter().map(String::len).sum::<usize>()
            + self
                .documents
                .values()
                .flatten()
                .map(String::len)
                .sum::<usize>();
        let inputs = inputs
            + self
                .source
                .as_ref()
                .and_then(|(text, _)| text.as_ref())
                .map_or(0, String::len);
        let bytes =
            canonic_mcp_kit::json::measure(&self.operation, limit.saturating_sub(inputs), &|| {
                Ok(())
            });
        inputs + bytes.unwrap_or(limit + 1)
    }
}

fn pending_approval_inputs(
    root: &Root,
    operation: &Operation,
    environment: Option<&Environment>,
) -> Result<Option<claude_approvals::Inputs>> {
    if operation
        .effects
        .iter()
        .any(claude_approvals::adds_approval)
    {
        match environment {
            Some(environment) => claude_approvals::Inputs::read(root, &environment.agent_homes),
            None => claude_approvals::Inputs::read_native(root),
        }
        .map(Some)
    } else {
        Ok(None)
    }
}

/// The unfinished publication at this scope, if any. Reads its journal, the
/// receipts, destinations and pending approval inputs; writes nothing.
pub(crate) fn assess(root: &Root, environment: Option<&Environment>) -> Result<Option<Unfinished>> {
    let Some(operation) = state::operations(root)?
        .into_iter()
        .find(|operation| !operation.state.terminal())
    else {
        return Ok(None);
    };
    let mut diagnostics = BTreeSet::new();
    if let Err(error) = hooks::check_recovery(root, &operation) {
        diagnostics.insert(error.to_string());
    }
    let approvals =
        pending_approval_inputs(root, &operation, environment).unwrap_or_else(|error| {
            diagnostics.insert(error.to_string());
            None
        });
    let mut approval_matches = |effect, present| {
        let Some(inputs) = &approvals else {
            return false;
        };
        let checked = if present {
            inputs.registration_matches(&operation, effect, false)
        } else {
            inputs.permits(&operation, effect, true)
        };
        match checked {
            Ok(matches) => matches,
            Err(error) => {
                diagnostics.insert(error.to_string());
                false
            }
        }
    };
    let mut documents: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut observations = Vec::new();
    for effect in &operation.effects {
        if !documents.contains_key(&effect.destination) {
            // An unreadable destination reads as changed below.
            let text =
                super::files::read(&root.path.join(&effect.destination), effect.key.is_empty())
                    .ok()
                    .flatten();
            documents.insert(effect.destination.clone(), text);
        }
        let current = observed(
            documents[&effect.destination].as_deref(),
            effect.format,
            &effect.key,
            &effect.alias,
            effect.list,
            &effect.destination,
        );
        observations.push(match current {
            Ok(value)
                if super::files::same(
                    effect.key.is_empty(),
                    effect.desired.as_ref(),
                    value.as_ref(),
                ) =>
            {
                if claude_approvals::adds_approval(effect) && !approval_matches(effect, true) {
                    Observation::UnverifiedApproval {
                        written: effect.done,
                    }
                } else {
                    Observation::Desired
                }
            }
            Ok(value) if effect.before.as_ref() == value.as_ref() => {
                if claude_approvals::adds_approval(effect) && !approval_matches(effect, false) {
                    Observation::Changed
                } else {
                    Observation::Before
                }
            }
            _ => Observation::Changed,
        });
    }
    let source = operation.source_edit.as_ref().map(|edit| {
        let text = edit.read(root).ok().flatten();
        let observed = match text.as_deref() {
            Some(value) if value == edit.after.as_str() => Observation::Desired,
            Some(value) if value == edit.before.as_str() => Observation::Before,
            _ => Observation::Changed,
        };
        (text, observed)
    });
    Ok(Some(Unfinished {
        root: root.clone(),
        operation,
        receipts: state::receipts(root)?.0,
        documents,
        observations,
        source,
        diagnostics,
    }))
}

impl Unfinished {
    pub(crate) fn root(&self) -> &Root {
        &self.root
    }

    pub(crate) fn id(&self) -> &str {
        &self.operation.id
    }

    /// Whether the publication can be finished exactly as accepted.
    pub(crate) fn finishable(&self) -> bool {
        self.diagnostics.is_empty()
            && !self.observations.iter().any(|seen| seen.conflicts())
            && self
                .source
                .as_ref()
                .is_none_or(|(_, seen)| *seen != Observation::Changed)
    }

    fn entries(&self, observation: Observation) -> Vec<Value> {
        let source = self
            .operation
            .source_edit
            .iter()
            .zip(&self.source)
            .filter(|(_, (_, seen))| *seen == observation)
            .map(|(edit, _)| json!({"destination": edit.relative, "alias": "MCP definition"}));
        let entries = self
            .operation
            .effects
            .iter()
            .zip(&self.observations)
            .filter(|(_, seen)| {
                **seen == observation || observation == Observation::Changed && seen.conflicts()
            })
            .map(|(effect, _)| json!({"destination": effect.destination, "alias": super::reported_alias(&effect.key, &effect.alias)}));
        source.chain(entries).collect()
    }

    /// The review: what finishing would write, or the changed entries and the
    /// offer to discard. Native values are never shown.
    pub(crate) fn review(&self) -> Value {
        if self.finishable() {
            json!({
                "operation": self.operation.id,
                "action": "finish",
                "writes": self.entries(Observation::Before),
                "message": "An interrupted publication is finished exactly as it was accepted; it needs no new confirmation.",
            })
        } else {
            let mut review = json!({
                "operation": self.operation.id,
                "action": "discard",
                "changed": self.entries(Observation::Changed),
                "message": "Reviewed configuration changed after an interrupted publication, so it cannot be finished as accepted. Discarding it keeps current values and drops unwritten changes. Setup then reviews the publication again.",
            });
            if !self.diagnostics.is_empty() {
                review["diagnostics"] = json!(self.diagnostics);
            }
            review
        }
    }

    /// Finish every pending write from the accepted bytes.
    pub(crate) fn finish(self, environment: &Environment) -> Result<Value> {
        finish_operation(&self.root, &self.operation.id, environment)
    }

    /// Record the publication as discarded after the person confirmed the
    /// review. Entries at their accepted desired value keep the ownership the
    /// operation established; every other receipt and native file stays.
    pub(crate) fn discard(mut self, environment: &Environment) -> Result<Value> {
        let paths: Vec<_> = self
            .documents
            .keys()
            .map(|path| self.root.path.join(path))
            .collect();
        let source = self
            .operation
            .source_edit
            .as_ref()
            .map(|edit| edit.path(&self.root))
            .transpose()?;
        let _locks = lock(
            &self.root,
            paths
                .iter()
                .map(std::path::PathBuf::as_path)
                .chain(source.as_deref()),
            environment,
            false,
        )?;
        let (receipts_bytes, mut receipts) = state::receipts(&self.root)?;
        if state::load(&self.root, &self.operation.id)? != self.operation
            || receipts_bytes != self.receipts
        {
            return Err(Error::Stale(
                "The unfinished publication or its ownership records changed after review; run `hub setup` again".into(),
            ));
        }
        for (path, before) in &self.documents {
            let whole = self
                .operation
                .effects
                .iter()
                .any(|e| &e.destination == path && e.key.is_empty());
            if super::files::read(&self.root.path.join(path), whole)
                .ok()
                .flatten()
                != *before
            {
                return Err(Error::Stale(format!(
                    "{path} changed after review; run `hub setup` again"
                )));
            }
        }
        if let Some((edit, (before, _))) = self
            .operation
            .source_edit
            .as_ref()
            .zip(self.source.as_ref())
            && edit.read(&self.root).ok().flatten() != *before
        {
            return Err(Error::Stale(format!(
                "{} changed after review. Run `hub setup` again",
                edit.relative.display()
            )));
        }
        for (effect, seen) in self.operation.effects.iter().zip(&self.observations) {
            if !matches!(
                seen,
                Observation::Desired | Observation::UnverifiedApproval { written: true }
            ) {
                continue;
            }
            let id = EntryKey {
                destination: effect.destination.clone(),
                key: effect.key.clone(),
                alias: effect.alias.clone(),
                list: effect.list,
            }
            .id();
            match self.operation.receipts.entries.get(&id) {
                Some(receipt) => receipts.entries.insert(id, receipt.clone()),
                None => receipts.entries.remove(&id),
            };
        }
        // A first publication that wrote entries also records the agents the
        // person accepted, so the entries it owns keep a choice.
        if receipts_bytes.is_none() {
            receipts.agents.clone_from(&self.operation.receipts.agents);
        }
        receipts.next_sequence = receipts
            .next_sequence
            .max(self.operation.receipts.next_sequence);
        if receipts_bytes.is_some() || !receipts.entries.is_empty() {
            state::save_receipts(&self.root, &receipts)?;
        }
        self.operation.state = OperationState::Discarded;
        state::save(&self.root, &self.operation)?;
        state::retire(&self.root)?;
        let mut review = self.review();
        review["state"] = json!(self.operation.state);
        review["applied"] = json!(true);
        Ok(review)
    }
}
