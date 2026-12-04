//! Preconditions for writing exact Claude Code project connection approvals.

use super::{
    Effect, Error, Operation, Receipt, Receipts, Result, Root, codec, document, files, hosts,
    inherited_text, observed, projection,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

/// Claude stores its state in the home folder or in the explicitly selected folder.
pub(crate) enum UserConfigDir {
    Home(PathBuf),
    Override(PathBuf),
}

impl UserConfigDir {
    pub(crate) fn settings_dir(&self) -> PathBuf {
        match self {
            Self::Home(home) => home.join(".claude"),
            Self::Override(directory) => directory.clone(),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn state_dir(&self) -> &std::path::Path {
        match self {
            Self::Home(directory) | Self::Override(directory) => directory,
        }
    }
}

pub(super) fn config_dir(home: impl FnOnce() -> Result<PathBuf>) -> Result<UserConfigDir> {
    if let Some(directory) = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(UserConfigDir::Override(directory));
    }
    home().map(UserConfigDir::Home)
}

pub(crate) fn user_config_dir() -> Result<UserConfigDir> {
    config_dir(|| {
        dirs::home_dir()
            .and_then(|path| path.canonicalize().ok())
            .ok_or_else(|| {
                Error::OwnershipConflict(
                    "Could not locate Claude Code user settings. Check the home directory or set an absolute CLAUDE_CONFIG_DIR.".into(),
                )
            })
    })
}

pub(super) fn is_approval(effect: &Effect) -> bool {
    effect.list && effect.key == [projection::CLAUDE_CONNECTION_APPROVALS]
}

#[cfg(target_os = "macos")]
pub(super) fn is_project_connection_approval(receipt: &Receipt) -> bool {
    receipt.destination == projection::CLAUDE_PROJECT_SETTINGS
        && receipt.format == hosts::Format::Json
        && receipt.list
        && receipt.key == [projection::CLAUDE_CONNECTION_APPROVALS]
        && receipt.value == true
        && receipt.surfaces == ["claude"]
}

pub(super) fn adds_approval(effect: &Effect) -> bool {
    is_approval(effect) && effect.before.is_none() && effect.desired.is_some()
}

pub(super) fn native_file() -> hosts::File {
    hosts::get("claude")
        .and_then(|host| host.file(hosts::Scope::Project).ok())
        .expect("Claude Code has a project registration")
}

pub(super) fn registration<'a>(receipts: &'a Receipts, alias: &str) -> Option<&'a Receipt> {
    let file = native_file();
    let key = projection::EntryKey {
        destination: file.path.into(),
        key: vec![file.key.into()],
        alias: alias.into(),
        list: false,
    };
    receipts.entries.get(&key.id())
}

pub(super) fn check_catalog_launch(item: &projection::Desired, receipts: &Receipts) -> Result<()> {
    let Some(agent) = item.catalog_agent.filter(|agent| *agent != "claude") else {
        return Ok(());
    };
    let file = native_file();
    let entry = &item.entry;
    if entry.destination != file.path || entry.key != [file.key] {
        return Ok(());
    }
    // Claude reads this shared alias too. A native registration can be
    // written before a rule is withdrawn, so check the existing ownership.
    let has_allow = receipts.entries.values().any(|receipt| {
        receipt.list
            && receipt.key == ["permissions", "allow"]
            && receipt.alias.strip_prefix("mcp__").is_some_and(|rule| {
                let alias = rule.split_once("__").map_or(rule, |(alias, _)| alias);
                alias == entry.alias
            })
    });
    if has_allow {
        return Err(Error::CapabilityUnavailable(format!(
            "{} on {agent}: shared alias {} has a Hub-owned Claude Code tool allowance. Configure a distinct alias for {agent} or withdraw the allowance through Claude Code setup first",
            item.server, entry.alias
        )));
    }
    Ok(())
}

fn settings(
    root: &Root,
    homes: &BTreeMap<String, PathBuf>,
) -> impl Iterator<Item = (PathBuf, &'static str)> {
    let local = projection::claude_settings(root, homes);
    [
        (root.path.join(local), projection::CLAUDE_PROJECT_SETTINGS),
        (
            root.path.join(".claude/settings.json"),
            ".claude/settings.json",
        ),
    ]
    .into_iter()
    .chain(
        homes
            .get("claude")
            .map(|home| (home.join("settings.json"), "Claude Code user settings")),
    )
}

pub(super) fn read_paths(
    root: &Root,
    homes: &BTreeMap<String, PathBuf>,
) -> impl Iterator<Item = PathBuf> {
    settings(root, homes)
        .map(|(path, _)| path)
        .chain([root.path.join(native_file().path)])
}

pub(super) fn rejections(
    root: &Root,
    inputs: &mut BTreeMap<PathBuf, Option<String>>,
    homes: &BTreeMap<String, PathBuf>,
) -> Result<BTreeSet<String>> {
    let mut rejected = BTreeSet::new();
    for (path, label) in settings(root, homes) {
        let Some(text) = inherited_text(inputs, path).map_err(|_| unreadable(label))? else {
            continue;
        };
        let (value, _) = document::edit_path(
            text,
            hosts::Format::Json,
            &[],
            "disabledMcpjsonServers",
            None,
        )
        .map_err(|error| codec(&error, label))?;
        if let Some(value) = value {
            let aliases = serde_json::from_value::<Vec<String>>(value).map_err(|_| {
                Error::OwnershipConflict(format!(
                    "{label}: disabledMcpjsonServers must be a list of strings; fix the file, then review again"
                ))
            })?;
            rejected.extend(aliases);
        }
    }
    Ok(rejected)
}

/// The approvals `approved` authorizes for a new checkout, judged by the
/// project's current Claude settings. A preexisting approval stands for the
/// developer's own item, so it holds only while that item is present and
/// unrejected there; without this, an item they revoke would keep reaching
/// new checkouts until setup ran again. Receipts written before Hub recorded
/// preexisting approvals lack them; derive them from the same evidence and a
/// Hub-owned Claude registration, without writing the project. The next
/// setup there records them.
pub(super) fn with_preexisting(
    project: &Root,
    approved: &Receipts,
    homes: &BTreeMap<String, PathBuf>,
) -> Result<Receipts> {
    let mut receipts = approved.clone();
    let file = native_file();
    let registrations: Vec<&Receipt> = if project.scope == super::Scope::Project
        && approved.agents.iter().any(|agent| agent == "claude")
    {
        approved
            .entries
            .values()
            .filter(|receipt| {
                !receipt.list
                    && receipt.destination == file.path
                    && receipt.key == [file.key]
                    && receipt.surfaces.iter().any(|surface| surface == "claude")
            })
            .collect()
    } else {
        Vec::new()
    };
    if registrations.is_empty() && !approved.entries.values().any(|r| r.preexisting) {
        return Ok(receipts);
    }
    let mut inputs = BTreeMap::new();
    let rejected = rejections(project, &mut inputs, homes)?;
    let destination = projection::CLAUDE_PROJECT_SETTINGS;
    let settings = inherited_text(&mut inputs, project.path.join(destination))
        .map_err(|_| unreadable(destination))?;
    let key = vec![projection::CLAUDE_CONNECTION_APPROVALS.to_owned()];
    let present = |alias: &str| -> Result<bool> {
        Ok(!rejected.contains(alias)
            && observed(
                settings,
                hosts::Format::Json,
                &key,
                alias,
                true,
                destination,
            )?
            .is_some())
    };
    let mut revoked = Vec::new();
    for (id, receipt) in &receipts.entries {
        if receipt.preexisting && !present(&receipt.alias)? {
            revoked.push(id.clone());
        }
    }
    for id in revoked {
        receipts.entries.remove(&id);
    }
    for registration in registrations {
        let entry = projection::EntryKey {
            destination: destination.into(),
            key: key.clone(),
            alias: registration.alias.clone(),
            list: true,
        };
        if receipts.entries.contains_key(&entry.id()) || !present(&entry.alias)? {
            continue;
        }
        receipts.entries.insert(
            entry.id(),
            Receipt {
                bundle_root: None,
                destination: entry.destination,
                format: hosts::Format::Json,
                key: entry.key,
                alias: entry.alias,
                list: true,
                retired_private: super::state::RetiredPrivate,
                server: registration.server.clone(),
                surfaces: vec!["claude".into()],
                value: serde_json::Value::Bool(true),
                identity: registration.identity.clone(),
                catalog: hosts::REVISION.into(),
                retired_tool_review: super::state::RetiredToolReview::default(),
                managed_grant: None,
                operation: registration.operation.clone(),
                preexisting: true,
            },
        );
    }
    Ok(receipts)
}

fn unreadable(label: &str) -> Error {
    Error::OwnershipConflict(format!(
        "Could not read {label}. Check the file and review again."
    ))
}

pub(super) struct Inputs {
    rejected: BTreeSet<String>,
    registrations: Option<String>,
}

impl Inputs {
    /// Status needs only the Claude settings location and reads no setup lock
    /// or authentication configuration.
    pub(super) fn read_native(root: &Root) -> Result<Self> {
        let settings = user_config_dir()?.settings_dir();
        Self::read(root, &BTreeMap::from([("claude".into(), settings)]))
    }

    pub(super) fn read(root: &Root, homes: &BTreeMap<String, PathBuf>) -> Result<Self> {
        let registration_path = native_file().path;
        Ok(Self {
            rejected: rejections(root, &mut BTreeMap::new(), homes)?,
            registrations: files::read(&root.path.join(registration_path), false)
                .map_err(|_| unreadable(registration_path))?,
        })
    }

    pub(super) fn permits(
        &self,
        operation: &Operation,
        approval: &Effect,
        pending_registration: bool,
    ) -> Result<bool> {
        if self.rejected.contains(&approval.alias) {
            return Ok(false);
        }
        self.registration_matches(operation, approval, pending_registration)
    }

    /// Inspection may recognize a registration the journal will write before
    /// a pending approval. Writing or finalizing one needs the final value.
    pub(super) fn registration_matches(
        &self,
        operation: &Operation,
        approval: &Effect,
        pending_registration: bool,
    ) -> Result<bool> {
        let alias = &approval.alias;
        let Some(owned) = registration(&operation.receipts, alias) else {
            return Ok(false);
        };
        let current = observed(
            self.registrations.as_deref(),
            owned.format,
            &owned.key,
            alias,
            false,
            &owned.destination,
        )?;
        Ok(current.as_ref() == Some(&owned.value)
            || pending_registration
                && operation.effects.iter().any(|effect| {
                    effect.destination == owned.destination
                        && effect.key == owned.key
                        && effect.alias == *alias
                        && effect.before == current
                }))
    }
}
