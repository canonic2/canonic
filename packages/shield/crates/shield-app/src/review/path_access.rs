//! Protected file access: the `protection` key of the policy files, and its
//! noninteractive current-state read.
use crate::review::{Context, Error, integrations, settings, storage::Store};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(crate) use crate::configuration::settings::{Change, Read};

/// What agents may do with protected files beyond the defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PathAccess {
    /// `.mcp.json` and each agent's hook and MCP settings files.
    #[serde(default)]
    pub(crate) agent_settings_read: Read,
    #[serde(default)]
    pub(crate) agent_settings_change: Change,
    /// Earlier releases let the operator open `.shield` policy files to agent
    /// edits. Those files are the enforced policy, so agent writes to them are
    /// always blocked; a saved record that still names the choice loads, and
    /// its value is ignored and never written again.
    #[serde(default, rename = "shield_config_change", skip_serializing)]
    pub(crate) retired_policy_file_change: Option<Change>,
}

/// The access in effect, read under the project state lock. Policy files that
/// cannot be read give the defaults.
pub(crate) fn current(root: &Path) -> Result<PathAccess, Error> {
    let context = crate::review::open(root)?;
    Store::open(root)?.inspect_checkpoint(&context, &|| Ok(()), |state| {
        Ok(super::settings::path_access(&state.settings))
    })
}

/// The protected-file check and default mode of a single native decision. The
/// earlier native evaluation supplies the project ID; each use checks a fresh
/// checkpoint under authority and rereads the settings files.
pub(crate) struct NativeSettings {
    store: Store,
    context: Context,
    reader: settings::Reader,
}

impl NativeSettings {
    pub(crate) fn open(root: &Path, project_id: &str) -> Result<Self, Error> {
        let store = Store::open(root)?;
        let context = Context::new(project_id.into(), store.root().into(), "hook");
        Ok(Self {
            store,
            context,
            reader: settings::Reader::default(),
        })
    }

    fn inspect<T>(
        &mut self,
        operation: impl FnOnce(&crate::review::model::State) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.store
            .inspect_checkpoint_using(&self.context, &|| Ok(()), &mut self.reader, operation)
    }

    pub(crate) fn path_access(&mut self) -> Result<PathAccess, Error> {
        self.inspect(|state| Ok(settings::path_access(&state.settings)))
    }

    /// The `claude_auto_mode_review` setting, read like
    /// [`Self::with_default_mode`] once the protected-file access is still
    /// `checked`.
    pub(crate) fn claude_auto_mode_review(&mut self, checked: PathAccess) -> Result<bool, Error> {
        self.inspect(|state| {
            if settings::path_access(&state.settings) != checked {
                return Err(Error::StaleSnapshot);
            }
            Ok(state.settings.claude_auto_mode_review)
        })
    }

    /// Run `handoff` with `agent`'s default mode, as
    /// [`integrations::default_mode`] gives it, once the protected-file access
    /// is still `checked`.
    pub(crate) fn with_default_mode<T>(
        &mut self,
        agent: &str,
        checked: PathAccess,
        handoff: impl FnOnce(Option<integrations::DefaultMode>) -> T,
    ) -> Result<T, Error> {
        self.inspect(|state| {
            if settings::path_access(&state.settings) != checked {
                return Err(Error::StaleSnapshot);
            }
            Ok(handoff(Some(integrations::default_mode(
                &state.operator,
                &state.settings,
                agent,
            )?)))
        })
    }
}

/// Set the access in `config.local.yml`, as `shield protection set` does.
#[cfg(test)]
pub(crate) fn configure_fixture(root: &Path, access: PathAccess) {
    let context = crate::review::open(root).unwrap();
    super::settings::write(&context, &super::settings::protection(access)).unwrap();
}

/// Store a raw access record the way an earlier release did, in the
/// checkpoint's operator metadata, including invalid ones.
#[cfg(test)]
pub(crate) fn store_fixture(root: &Path, record: serde_json::Value) {
    let context = crate::review::open(root).unwrap();
    Store::open(root)
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            state.operator["path_access"] = record;
            Ok(serde_json::json!({}))
        })
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_earlier_policy_file_choice_loads_but_is_never_written_again() {
        let saved: PathAccess = serde_json::from_value(json!({
            "agent_settings_change":"allow","shield_config_change":"allow"
        }))
        .unwrap();
        assert_eq!(saved.agent_settings_change, Change::Allow);
        assert!(json!(saved).get("shield_config_change").is_none());
    }

    #[test]
    fn native_default_mode_rechecks_protection_changes_after_the_footprint() {
        let (root, context) = crate::review::tests::enrolled();
        let local = root.path().join(".shield/config.local.yml");
        std::fs::write(
            &local,
            "schema_version: 1\nprotection: {agent_settings_read: allow}\n",
        )
        .unwrap();
        let mut settings = NativeSettings::open(root.path(), &context.project_id).unwrap();
        let checked = settings.path_access().unwrap();
        assert_eq!(checked.agent_settings_read, Read::Allow);
        assert_eq!(
            settings
                .with_default_mode("codex", checked, |value| value)
                .unwrap(),
            Some(integrations::DefaultMode::DenyAsks)
        );

        for replacement in [Some("schema_version: 1\nprotection: invalid\n"), None] {
            if let Some(text) = replacement {
                std::fs::write(&local, text).unwrap();
            } else {
                std::fs::remove_file(&local).unwrap();
            }
            assert!(matches!(
                settings.with_default_mode("claude", checked, |_| unreachable!("obsolete access")),
                Err(Error::StaleSnapshot)
            ));
        }
    }
}
