//! Members recreated since their group started.
//!
//! A group's plan is immutable, so this record holds what recreation changed: each
//! member's current settings and the containers it replaced. The recreation writes it
//! before every Docker effect. The group's monitor, later container operations and
//! cleanup read it, so they all follow the same containers.

use super::{Input, Object, Plan, Receipt, Result, storage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{borrow::Cow, collections::BTreeMap, path::Path};

const FILE: &str = "members.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Members {
    recreated: BTreeMap<String, Member>,
    /// Identifies the configuration the group matches when recreation left no
    /// other change unapplied.
    applied: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Member {
    spec: Value,
    /// The files and folders it was recreated with.
    inputs: Vec<Input>,
    retired: BTreeMap<String, Object>,
    /// The verified replacement. Absent until recreation confirms one.
    container: Option<Object>,
}

impl Member {
    fn retire(&self, receipt: &mut Receipt) {
        receipt
            .containers
            .retain(|id, _| !self.retired.contains_key(id));
    }
}

impl Members {
    /// Starts the record. Its presence shows that the group's guard follows it.
    pub(super) fn create(directory: &Path) -> Result<()> {
        Self::default().save(directory)
    }

    /// `None` when the group's guard came from a Hub that keeps no record.
    pub(super) fn find(directory: &Path) -> Result<Option<Self>> {
        let path = directory.join(FILE);
        if !path.try_exists()? {
            return Ok(None);
        }
        storage::decode(&storage::read(&path)?).map(Some)
    }

    pub(super) fn load(directory: &Path) -> Result<Self> {
        Self::find(directory).map(Option::unwrap_or_default)
    }

    pub(super) fn save(&self, directory: &Path) -> Result<()> {
        storage::atomic(&directory.join(FILE), &storage::encode(self)?)
    }

    /// The record of a group with at least one recreated member.
    pub(crate) fn recreated(directory: &Path) -> Result<Option<Self>> {
        Ok(Self::find(directory)?.filter(|members| !members.recreated.is_empty()))
    }

    /// `None` while a member lacks its replacement: its container, if any, still has
    /// other settings.
    pub(crate) fn applied(&self) -> Option<&str> {
        self.applied.as_deref().filter(|_| !self.recreating())
    }

    /// The files and folders a member's container was created with.
    pub(super) fn inputs<'a>(&'a self, plan: &'a Plan, service: &str) -> &'a [Input] {
        self.recreated
            .get(service)
            .map_or(&plan.inputs, |member| &member.inputs)
    }

    /// The group's plan with the current settings of its recreated members.
    pub(super) fn apply<'a>(&self, plan: &'a Plan) -> Cow<'a, Plan> {
        if self.recreated.is_empty() {
            return Cow::Borrowed(plan);
        }
        let mut plan = plan.clone();
        for (service, member) in &self.recreated {
            plan.model["services"][service] = member.spec.clone();
            if member.container.is_none() {
                plan.replacing.insert(service.clone());
            }
        }
        Cow::Owned(plan)
    }

    /// Moves a receipt from the replaced containers to their confirmed replacements.
    /// Until a member has one, its old container stays, because Docker can still fail
    /// to remove it.
    pub(super) fn admit(&self, receipt: &mut Receipt) {
        for member in self.recreated.values() {
            if let Some(container) = &member.container {
                member.retire(receipt);
                receipt
                    .containers
                    .insert(container.id.clone(), container.clone());
            }
        }
    }

    /// Like [`Self::admit`], once no recreation is running. An unconfirmed replacement
    /// reopens the receipt, so cleanup takes it in by its owner and generation labels.
    pub(super) fn admit_for_cleanup(&self, receipt: &mut Receipt) {
        self.admit(receipt);
        for member in self.recreated.values() {
            member.retire(receipt);
        }
        receipt.sealed &= !self.recreating();
    }

    /// Whether a member still lacks a verified replacement.
    pub(super) fn recreating(&self) -> bool {
        self.recreated
            .values()
            .any(|member| member.container.is_none())
    }

    pub(super) fn begin(
        &mut self,
        service: &str,
        spec: &Value,
        inputs: &[Input],
        replaced: impl Iterator<Item = Object>,
        applied: Option<&str>,
    ) {
        let mut retired = self
            .recreated
            .remove(service)
            .map_or_default(|member| member.retired);
        retired.extend(replaced.map(|container| (container.id.clone(), container)));
        self.recreated.insert(
            service.to_owned(),
            Member {
                spec: spec.clone(),
                inputs: inputs.to_vec(),
                retired,
                container: None,
            },
        );
        self.applied = applied.map(str::to_owned);
    }

    pub(super) fn retired(&self, service: &str, container: &Object) -> bool {
        self.recreated
            .get(service)
            .is_some_and(|member| member.retired.contains_key(&container.id))
    }

    pub(super) fn confirm(&mut self, service: &str, container: &Object) {
        if let Some(member) = self.recreated.get_mut(service) {
            member.container = Some(container.clone());
        }
    }
}
