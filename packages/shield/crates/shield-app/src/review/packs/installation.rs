//! Captured pack installation and required settings, independent of presentation.
use crate::{
    policy,
    review::{Context, Error, changes, inspection},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::review) struct Selection {
    pub(in crate::review) reference: String,
    #[serde(default)]
    pub(in crate::review) settings: Vec<String>,
    #[serde(default)]
    pub(in crate::review) set: BTreeMap<String, Value>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::review) struct Setting {
    pub(in crate::review) key: String,
    pub(in crate::review) name: String,
    pub(in crate::review) pack: String,
    pub(in crate::review) declaration: Value,
    index: usize,
}

fn requested_settings(selection: &Selection) -> Result<BTreeSet<String>, Error> {
    let mut names = BTreeSet::new();
    for name in &selection.settings {
        if selection.set.contains_key(name) {
            return Err(Error::Invalid(
                "a supplied setting cannot also be requested",
            ));
        }
        if !names.insert(name.clone()) {
            return Err(Error::Invalid("select each setting only once"));
        }
    }
    Ok(names)
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Installation {
    pub(in crate::review) settings: Vec<Setting>,
    pub(in crate::review) revision: String,
    pub(in crate::review) changes: Vec<Value>,
    binding: String,
    candidate: Value,
    metadata: Value,
    local: bool,
}

impl Installation {
    /// Repair missing executable bindings with one frozen policy review, rather
    /// than an input form for every setting and rule in a development pack.
    pub(in crate::review) fn discover(context: &Context, reference: &str) -> Result<Self, Error> {
        let before = crate::review::project::load(context)?;
        let scope = super::discovery::Scope::for_candidate(
            &crate::review::project::root(context),
            &before.candidates["project"],
        )?;
        let (candidate, metadata) =
            super::prepare_configure(&before, reference, |artifact, settings| {
                super::discovery::settings(artifact, settings, &scope)?;
                Ok(())
            })?;
        Ok(Self {
            settings: Vec::new(),
            revision: before.policy_revision.clone(),
            changes: vec![json!({"kind":"pack_configure","reference":reference})],
            binding: changes::prepared_binding(&before),
            candidate,
            metadata,
            local: true,
        })
    }
    pub(in crate::review) fn source_bytes(&self) -> usize {
        ["config", "local_config", "rules", "local_rules"]
            .into_iter()
            .filter_map(|key| self.candidate[key].as_str())
            .chain(["packs", "disabled"].into_iter().flat_map(|key| {
                self.candidate[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
            }))
            .map(str::len)
            .sum()
    }

    pub(in crate::review) fn prepare(
        context: &Context,
        selections: &[Selection],
        local: bool,
    ) -> Result<Self, Error> {
        let _trace = crate::diagnostics::trace::span("pack.install.prepare");
        if !(1..=16).contains(&selections.len()) {
            return Err(Error::Invalid("select 1-16 packs"));
        }
        let mut before = crate::review::project::load(context)?;
        let revision = before.policy_revision.clone();
        let binding = changes::prepared_binding(&before);
        let original = before.candidates["project"].clone();
        let original_meta = before.operator.clone();
        let mut requested = BTreeMap::new();
        let mut supplied = Vec::new();
        let mut changes = Vec::new();
        for selection in selections {
            let (candidate, metadata) =
                super::prepare_add_unconfigured(context, &before, &selection.reference, false)?;
            let rows = metadata["installed"]
                .as_array()
                .ok_or(Error::Invalid("installed packs missing"))?;
            let index =
                super::addition_selection(&metadata, &before.settings, &selection.reference)?;
            let selector = rows[index]["selector"]
                .as_str()
                .ok_or(Error::Invalid("pack selector missing"))?
                .to_owned();
            let names = requested_settings(selection)?;
            if requested.insert(selector.clone(), names).is_some() {
                return Err(Error::Invalid("select each pack only once"));
            }
            supplied.push((selector, &selection.set));
            let mut change = json!({"kind":"pack_add","reference":selection.reference});
            if local {
                change["layer"] = json!("local");
            }
            changes.push(change);
            before.candidates.insert("project".into(), candidate);
            before.operator = metadata;
        }
        let candidate = before
            .candidates
            .insert("project".into(), original)
            .ok_or(Error::Invalid("project candidate missing"))?;
        let metadata = std::mem::replace(&mut before.operator, original_meta);
        let (candidate, metadata) = super::add_layer(&before, candidate, metadata, local)?;
        before.candidates.insert("project".into(), candidate);
        before.operator = metadata;
        for (selector, values) in supplied {
            if values.is_empty() {
                continue;
            }
            let layer_local = before.operator["installed"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|row| row["selector"] == selector && row["layer"] == "local");
            let (candidate, metadata) =
                super::prepare_configure(&before, &selector, |artifact, settings| {
                    settings.edit(local || layer_local, |binding| {
                        super::settings::assign(artifact, binding, values, &[])
                    })
                })?;
            before.candidates.insert("project".into(), candidate);
            before.operator = metadata;
        }
        let candidate = before
            .candidates
            .remove("project")
            .ok_or(Error::Invalid("project candidate missing"))?;
        let metadata = before.operator;
        let (candidate, metadata) = discover_executables(context, candidate, metadata, &requested)?;
        let settings = collect_settings(&candidate, &metadata, &requested)?;
        Ok(Self {
            settings,
            revision,
            changes,
            binding,
            candidate,
            metadata,
            local,
        })
    }

    /// Capture an update before asking for settings introduced by its closure.
    pub(in crate::review) fn update(
        context: &Context,
        reference: Option<&str>,
    ) -> Result<Self, Error> {
        let refs: Vec<String> = reference.map_or_default(|r| vec![r.to_owned()]);
        Self::update_many(context, &refs)
    }

    /// Capture an update of 0 (all direct), 1, or 2-16 selected packs in one closure.
    pub(in crate::review) fn update_many(
        context: &Context,
        references: &[String],
    ) -> Result<Self, Error> {
        let before = crate::review::project::load(context)?;
        let (candidate, metadata) = super::prepare_update_many(context, &before, references)?;
        let settings = collect_settings(&candidate, &metadata, &BTreeMap::new())?;
        let changes = if references.is_empty() {
            vec![json!({"kind":"pack_update"})]
        } else {
            references
                .iter()
                .map(|reference| json!({"kind":"pack_update","reference":reference}))
                .collect()
        };
        Ok(Self {
            settings,
            revision: before.policy_revision.clone(),
            changes,
            binding: changes::prepared_binding(&before),
            candidate,
            metadata,
            local: false,
        })
    }

    pub(in crate::review) fn complete(&self, values: &Value) -> Result<changes::Prepared, Error> {
        let values = values
            .as_object()
            .ok_or(Error::Invalid("invalid installation settings"))?;
        if values.len() != self.settings.len()
            || self.settings.iter().any(|s| !values.contains_key(&s.key))
        {
            return Err(Error::Invalid(
                "answer every installation setting exactly once",
            ));
        }
        // Preparation already resolved and validated this exact candidate.
        // With no answers to apply, rebuilding every installed pack does no
        // additional work on the settings and can exhaust the MCP deadline.
        if self.settings.is_empty() {
            return Ok(changes::Prepared {
                binding: self.binding.clone(),
                candidate: self.candidate.clone(),
                metadata: self.metadata.clone(),
                comparison: None,
            });
        }
        let mut metadata = self.metadata.clone();
        let rows = metadata["installed"]
            .as_array_mut()
            .ok_or(Error::Invalid("installed packs missing"))?;
        for (index, row) in rows.iter_mut().enumerate() {
            let selected: BTreeMap<_, _> = self
                .settings
                .iter()
                .filter(|s| s.index == index)
                .map(|s| (s.name.clone(), values[&s.key].clone()))
                .collect();
            if selected.is_empty() {
                continue;
            }
            let artifact = self.candidate["packs"][index]
                .as_str()
                .ok_or(Error::Invalid("pack bytes missing"))?;
            let mut settings = inspection::selection_settings(&self.candidate, index)?;
            settings.edit(self.local || row["layer"] == "local", |binding| {
                super::settings::assign(artifact, binding, &selected, &[])
            })?;
            super::bind(row, &settings);
        }
        let artifacts: Vec<String> = serde_json::from_value(self.candidate["packs"].clone())
            .map_err(|_| Error::Invalid("pack artifacts missing"))?;
        let candidate = super::rebuild(&self.candidate, rows, &artifacts, None)?;
        super::unbind(rows);
        Ok(changes::Prepared {
            binding: self.binding.clone(),
            candidate,
            metadata,
            comparison: None,
        })
    }
}

fn discover_executables(
    context: &Context,
    mut candidate: Value,
    mut metadata: Value,
    requested: &BTreeMap<String, BTreeSet<String>>,
) -> Result<(Value, Value), Error> {
    let root = crate::review::project::root(context);
    let selected: Vec<usize> = metadata["installed"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, row)| {
            row["selector"]
                .as_str()
                .filter(|selector| requested.contains_key(*selector))
                .map(|_| index)
        })
        .collect();
    for index in selected {
        (candidate, metadata) =
            super::discovery::candidate(&root, candidate, metadata, Some(index))?;
    }
    Ok((candidate, metadata))
}

fn collect_settings(
    candidate: &Value,
    metadata: &Value,
    requested: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Vec<Setting>, Error> {
    let _trace = crate::diagnostics::trace::span("pack.install.settings");
    // Add/update preparation already enforces Bundle's aggregate source and
    // artifact limits. The captured candidate stays internal; the MCP reply
    // limit must not become a second limit on the project's installed policy.
    let mut settings = Vec::new();
    for (index, row) in metadata["installed"]
        .as_array()
        .ok_or(Error::Invalid("installed packs missing"))?
        .iter()
        .enumerate()
    {
        let artifact = candidate["packs"][index]
            .as_str()
            .ok_or(Error::Invalid("pack bytes missing"))?;
        let binding = inspection::selection_settings(candidate, index)?.effective();
        let declarations = policy::ordered_declarations(artifact)?;
        let requested = row["selector"]
            .as_str()
            .and_then(|selector| requested.get(selector));
        if requested.is_some_and(|names| {
            names
                .iter()
                .any(|name| !declarations.iter().any(|(declared, _)| declared == name))
        }) {
            return Err(Error::Invalid(
                "unknown setting; inspect pack_info settings before installation",
            ));
        }
        for (name, declaration) in declarations {
            if (declaration.required() && !binding.settings.contains_key(&name))
                || requested.is_some_and(|names| names.contains(&name))
            {
                settings.push(Setting {
                    key: format!("setting_{}", settings.len()),
                    name,
                    pack: row["id"]
                        .as_str()
                        .ok_or(Error::Invalid("pack identity missing"))?
                        .into(),
                    declaration: json!(declaration),
                    index,
                });
            }
        }
    }
    Ok(settings)
}
