//! The settings a single native decision reads after its path footprint:
//! each agent's default mode and Shield review of Claude Code auto mode.
use crate::review::{Context, Error, integrations, settings, storage::Store};
use serde_json::{Value, json};
use std::path::Path;

/// The protected-file access record one-time approvals and session grants
/// bind, as earlier releases wrote it under their defaults. `access_paths`
/// decides agent settings files now; binding this fixed value keeps stored
/// approvals current and readable by earlier releases.
pub(crate) fn recorded_access() -> Value {
    json!({"agent_settings_read":"ask","agent_settings_change":"block"})
}

/// The default mode of a single native decision. The earlier native
/// evaluation supplies the project ID; each use checks a fresh checkpoint
/// under authority and rereads the settings files.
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

    /// The `claude_auto_mode_review` setting.
    pub(crate) fn claude_auto_mode_review(&mut self) -> Result<bool, Error> {
        self.inspect(|state| Ok(state.settings.claude_auto_mode_review))
    }

    /// Run `handoff` with `agent`'s default mode, as
    /// [`integrations::default_mode`] gives it.
    pub(crate) fn with_default_mode<T>(
        &mut self,
        agent: &str,
        handoff: impl FnOnce(Option<integrations::DefaultMode>) -> T,
    ) -> Result<T, Error> {
        self.inspect(|state| {
            Ok(handoff(Some(integrations::default_mode(
                &state.operator,
                &state.settings,
                agent,
            )?)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_default_mode_reads_with_a_retired_protection_key() {
        let (root, context) = crate::review::tests::enrolled();
        std::fs::write(
            root.path().join(".shield/config.local.yml"),
            "schema_version: 1\nprotection: {agent_settings_read: allow}\n",
        )
        .unwrap();
        let mut settings = NativeSettings::open(root.path(), &context.project_id).unwrap();
        assert_eq!(
            settings.with_default_mode("codex", |value| value).unwrap(),
            Some(integrations::DefaultMode::DenyAsks)
        );
    }
}
