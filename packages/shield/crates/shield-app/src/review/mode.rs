//! Native interception mode, the `enforcement` key of the policy files,
//! changed by an exact human-reviewed action.
use super::{Checkpoint, Context, Error, integrations, project, storage::Store};
use crate::configuration::settings::Enforcement;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The mode as earlier checkpoints recorded it; read once to move it into
/// `config.local.yml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mode {
    pub(crate) enabled: bool,
    generation: u64,
}

impl Mode {
    pub(crate) fn with(enabled: bool) -> Self {
        Self {
            enabled,
            generation: 0,
        }
    }
}

/// Whether native checks are on, read with the project's state. Invalid state
/// is an error, never an implicit request to bypass protection.
pub(crate) fn current(root: &Path) -> Result<bool, Error> {
    Ok(Store::open(root)?.read_checkpoint()?.settings.enabled())
}

/// The protection floor kept while enforcement is disabled. These values come
/// from the same checked authority checkpoint as the setting, never tool input.
pub(crate) struct Disabled {
    pub(crate) root: PathBuf,
    pub(crate) cache: Option<PathBuf>,
    pub(crate) access: super::path_access::PathAccess,
}

pub(super) fn disabled(state: &super::model::State) -> Option<Disabled> {
    if state.settings.enabled() {
        return None;
    }
    Some(Disabled {
        root: PathBuf::from(&state.project_root),
        // The folder the policy files' compiled plans live in.
        cache: super::files::cache_for(&state.operator).ok(),
        access: super::settings::path_access(&state.settings),
    })
}

pub(super) struct Prepared {
    root: String,
    project_id: String,
    before: bool,
    enabled: bool,
    metadata: Value,
    files: Vec<integrations::files::Change>,
    access_roots: Option<integrations::access_roots::Ownership>,
    codex_prefixes: Vec<crate::policy::rules::agent_outputs::CodexPrefix>,
    home_prefix_destination: Option<&'static str>,
    /// The policy files this change was reviewed against, which hold the mode.
    policy_files: Option<String>,
}

impl Prepared {
    pub(super) fn new(context: &Context, enabled: bool) -> Result<Self, Error> {
        let state = project::checkpoint(context)?;
        let metadata = project::metadata(&state);
        let root = Path::new(&context.project_root);
        let mut codex_prefixes = Vec::new();
        let mut home_prefix_destination = None;
        let mut access_roots = None;
        let files = if enabled == state.settings.enabled() {
            Vec::new()
        } else {
            let snapshot = enabled
                .then(|| {
                    crate::runtime::Project::open_without_maintenance(root)
                        .and_then(|project| project.snapshot())
                })
                .transpose()
                .map_err(|_| {
                    Error::Invalid("active policy is unavailable; repair it before enabling Shield")
                })?;
            let prefixes = snapshot
                .as_ref()
                .map_or(&[][..], crate::runtime::Snapshot::codex_prefixes);
            let mut files = integrations::prefix_rules::plan(root, &metadata, prefixes)?;
            if let Some(registered) = integrations::registration(&metadata)? {
                let roots = if enabled {
                    integrations::access_roots::for_enabled(
                        root,
                        Some(&registered),
                        &super::files::load(root)?.evaluator,
                    )?
                } else {
                    integrations::access_roots::Ownership::new()
                };
                let mut desired = registered.clone();
                integrations::access_roots::prepare(
                    root,
                    &mut files,
                    Some(&registered),
                    Some(&mut desired),
                    &roots,
                )?;
                let ownership = integrations::access_roots::owned(Some(&desired))?;
                let changed = ownership != integrations::access_roots::owned(Some(&registered))?;
                access_roots = Some(ownership);
                if integrations::pending(&metadata)?.is_some()
                    && (changed
                        || files.iter().any(|file| {
                            integrations::access_roots::agent_for(&file.path).is_some()
                                && file.before != file.after
                        }))
                {
                    return Err(Error::Invalid(
                        "agent setup is pending; continue, review or cancel it with shield mcp setup before changing enforcement",
                    ));
                }
            }
            let codex_path = integrations::prefix_rules::codex_path().filter(|path| {
                files
                    .iter()
                    .any(|file| file.path == *path && file.after.is_some())
            });
            home_prefix_destination = codex_path.filter(|_| {
                prefixes
                    .iter()
                    .any(crate::policy::rules::agent_outputs::CodexPrefix::has_home_executable)
            });
            if snapshot
                .as_ref()
                .is_some_and(crate::runtime::Snapshot::explicit_access)
                && codex_path.is_some()
            {
                codex_prefixes = prefixes.to_vec();
            }
            files
        };
        Ok(Self {
            root: context.project_root.clone(),
            project_id: context.project_id.clone(),
            before: state.settings.enabled(),
            enabled,
            metadata,
            files,
            access_roots,
            codex_prefixes,
            home_prefix_destination,
            policy_files: super::files::digest(root).ok(),
        })
    }

    /// Whether the mode, policy or files this review saw changed since.
    fn stale(&self, state: &super::model::State, root: &Path) -> bool {
        state.settings.enabled() != self.before
            || project::metadata(state) != self.metadata
            || super::files::digest(root).ok() != self.policy_files
    }

    /// Reviews and results name the setting by its `enforcement` values, the
    /// words of the policy files and `status`, never a boolean.
    pub(super) fn review(&self) -> Value {
        json!({"operation":if self.enabled {"enable Shield"} else {"disable Shield"},
            "project":self.root,
            "before":Enforcement::from(self.before),"after":Enforcement::from(self.enabled),"scope":"project",
            "effect":if self.enabled {"Native hooks apply active policy and session modes again."} else {"Native hooks stop applying policy and session modes, and keep only the protection floor: protected-file and operator-command guards. Other requests defer to the agent's own permissions and sandbox; Shield does not approve them."},
            "state_trust":self.enabled.then_some("Enabling trusts the saved local policy and authority state, including any edits made while enforcement was disabled outside intercepted requests. Hooks do not authenticate those edits or isolate same-user processes."),
            "preserved":"Policy, packs, history, grants and agent registrations are retained. Shield MCP remains available and administrative changes still require human confirmation. Explicit checked execution and SDK consumers continue to enforce policy.",
            "files":self.files.iter().map(|file|json!({"path":file.path,"before":file.before,"after":file.after,"change":if self.enabled {"restore policy permission rules"} else {"remove policy permission rules"}})).collect::<Vec<_>>(),
            "codex_prefixes":self.codex_prefixes,
            "restart":"Restart connected agents to refresh cached permission rules. Native hooks read the setting on their next invocation."})
    }

    pub(super) fn commit(
        self,
        context: &Context,
        checkpoint: Checkpoint<'_>,
    ) -> Result<Value, Error> {
        if context.project_root != self.root || context.project_id != self.project_id {
            return Err(Error::StaleSnapshot);
        }
        let root = Path::new(&context.project_root);
        let store = Store::open(root)?;
        store.read_checkpoint()?.check(context)?;
        let publication = super::publication::ProjectionLease::acquire(root)?;
        publication.check(context)?;
        let changed = self.before != self.enabled;
        if !self.enabled {
            // Under the writer and following the files, as the review was.
            store.update_checkpoint_if_changed(context, checkpoint, |state| {
                if self.stale(state, root) {
                    return Err(Error::StaleSnapshot);
                }
                Ok(false)
            })?;
            integrations::files::validate_before(root, &self.files)?;
            if super::uses_explicit_policy(root) {
                integrations::prefix_rules::retain(context, &self.files, None)?;
            }
            integrations::files::publish(root, &self.files)?;
        }
        let expected_files: Vec<_> = self
            .files
            .iter()
            .cloned()
            .map(|mut file| {
                if !self.enabled {
                    file.before.clone_from(&file.after);
                }
                file
            })
            .collect();
        store.update_checkpoint_if_changed(context, checkpoint, |state| {
            if self.stale(state, root) {
                return Err(Error::StaleSnapshot);
            }
            integrations::files::validate_before(root, &expected_files)?;
            // Remove derived permissions before bypassing native checks. A
            // failed file write then leaves enforcement on with fewer grants.
            if changed {
                super::settings::write(context, &super::settings::enforcement(self.enabled))?;
                state.settings.enforcement = super::settings::enforcement(self.enabled)
                    .values()
                    .enforcement;
            }
            if !self.enabled {
                return self.record_roots(state);
            }
            Ok(false)
        })?;
        let mut receipt = json!({"schema_version":1,"enforcement":Enforcement::from(self.enabled),"changed":changed,
            "restart_required":!self.files.is_empty(),"scope":"project"});
        if self.enabled && !self.files.is_empty() {
            // Enable checks before restoring derived grants. Failure remains
            // restrictive, and a competing toggle cannot restore these files.
            let repair = self.publish_enabled(context, &store);
            if let Err(error) = repair {
                receipt["repair_needed"] = json!(true);
                receipt["setup_error"] = json!(error.to_string());
                receipt["repair_route"] = json!("shield mcp setup");
                if self
                    .access_roots
                    .as_ref()
                    .is_some_and(|roots| !roots.is_empty())
                {
                    receipt["potential_unmanaged_write_roots"] = json!(self.access_roots);
                    receipt["setup_error"] = json!(format!(
                        "{error}. Review possible unowned directory-access roots in the listed candidates. Keep user-owned entries; to return an intended grant to Shield management, remove that entry manually before running shield mcp setup."
                    ));
                }
            }
        }
        Ok(receipt)
    }

    fn publish_enabled(&self, context: &Context, store: &Store) -> Result<(), Error> {
        let root = Path::new(&self.root);
        let state = store.read_checkpoint()?;
        state.check(context)?;
        if state.settings.enabled() != self.enabled || project::metadata(&state) != self.metadata {
            return Err(Error::StaleSnapshot);
        }
        integrations::files::validate_before(root, &self.files)?;
        // Git can stage the destination while confirmation is open without
        // changing the reviewed worktree bytes.
        if let Some(path) = self.home_prefix_destination {
            integrations::prefix_rules::require_untracked(root, path)?;
        }
        if super::uses_explicit_policy(root) {
            integrations::prefix_rules::retain(context, &self.files, None)?;
        }
        integrations::files::publish(root, &self.files)?;
        // Claim only the exact reviewed additions after publication. An
        // interrupted write leaves no new ownership to remove user roots.
        store.update_checkpoint_if_changed(context, &|| Ok(()), |state| {
            if state.settings.enabled() != self.enabled || project::metadata(state) != self.metadata
            {
                return Err(Error::StaleSnapshot);
            }
            let published: Vec<_> = self
                .files
                .iter()
                .cloned()
                .map(|mut file| {
                    file.before.clone_from(&file.after);
                    file
                })
                .collect();
            integrations::files::validate_before(root, &published)?;
            self.record_roots(state)
        })
    }

    fn record_roots(&self, state: &mut super::model::State) -> Result<bool, Error> {
        let Some(roots) = &self.access_roots else {
            return Ok(false);
        };
        let Some(mut registered) = integrations::registration(&state.operator)? else {
            return Err(Error::StaleSnapshot);
        };
        if &integrations::access_roots::owned(Some(&registered))? == roots {
            return Ok(false);
        }
        integrations::access_roots::record(&mut registered, roots.clone());
        state.operator["integration"] = json!(registered);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_write_roots_enable_reviews_outputs_and_requires_restart() {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle = crate::configuration::Bundle::capture(
            "schema_version: 2\npacks: []\naccess_paths: {write: [.] }\n",
            &[],
            None,
        )
        .unwrap();
        let context = super::super::mcp::initialize_fixture(root.path(), &bundle);
        let metadata = project::metadata(&project::checkpoint(&context).unwrap());
        let setup = integrations::setup::prepare(
            root.path(),
            &metadata,
            integrations::IntegrationChoice::agent("codex"),
        )
        .unwrap()
        .unwrap();
        integrations::apply(&context, &metadata, &setup).unwrap();
        let store = Store::open(root.path()).unwrap();
        let committed = project::metadata(&project::checkpoint(&context).unwrap());
        let mut pending = setup.clone();
        pending.previous = integrations::registration(&committed).unwrap();
        pending.desired.clone_from(&pending.previous);
        store
            .update_checkpoint(&context, &|| Ok(()), |state| {
                state.operator["integration_pending"] = json!(pending);
                Ok(json!({}))
            })
            .unwrap();
        let before = std::fs::read(root.path().join(".codex/config.toml")).unwrap();
        assert!(
            matches!(Prepared::new(&context, false), Err(Error::Invalid(message)) if message.contains("setup is pending"))
        );
        assert_eq!(
            std::fs::read(root.path().join(".codex/config.toml")).unwrap(),
            before
        );
        store
            .update_checkpoint(&context, &|| Ok(()), |state| {
                state.operator["integration_pending"] = Value::Null;
                Ok(json!({}))
            })
            .unwrap();
        Prepared::new(&context, false)
            .unwrap()
            .commit(&context, &|| Ok(()))
            .unwrap();

        let enable = Prepared::new(&context, true).unwrap();
        let review = enable.review();
        assert!(
            review["files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|file| file["path"] == ".codex/config.toml"
                    && file["after"].as_str().unwrap().contains("writable_roots"))
        );
        let receipt = enable.commit(&context, &|| Ok(())).unwrap();
        assert_eq!(receipt["restart_required"], true, "{receipt}");
        assert!(receipt["repair_needed"].is_null(), "{receipt}");
        let metadata = project::metadata(&project::checkpoint(&context).unwrap());
        assert!(
            !integrations::registration(&metadata)
                .unwrap()
                .unwrap()
                .codex_write_roots
                .is_empty()
        );
        Prepared::new(&context, false)
            .unwrap()
            .commit(&context, &|| Ok(()))
            .unwrap();
        let config = std::fs::read_to_string(root.path().join(".codex/config.toml")).unwrap();
        // Withdrawing the last owned root removes the emptied setting.
        assert!(!config.contains("writable_roots"), "{config}");
    }

    fn fixture() -> (assert_fs::TempDir, Context) {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle =
            crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None)
                .unwrap();
        let context = super::super::mcp::initialize_fixture(root.path(), &bundle);
        (root, context)
    }

    #[cfg(not(windows))]
    #[test]
    fn enabling_rechecks_the_codex_prefix_index_after_review() {
        let project = assert_fs::TempDir::new().unwrap();
        let root = project.path();
        let git = |args: &[&str]| {
            let result = crate::test_support::git()
                .current_dir(root)
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "{args:?}: {result:?}");
            String::from_utf8(result.stdout).unwrap()
        };
        git(&["init", "--quiet"]);
        std::fs::write(root.join("basename.rules"), "portable rules fixture").unwrap();
        let blob = git(&["hash-object", "-w", "--", "basename.rules"]);
        let rules = json!({"schema_version":1,"kind":"custom",
            "capabilities":["structured-rules-v1","argument-rules-v1","agent-outputs-v1"],
            "rules":[{"id":"check","decision":"allow",
                "agents":{"codex":{"prefixes":[["~/bin/acme","check"]]}},
                "conditions":{"domain":"argv","executable":"~/bin/acme",
                    "arguments":{"kind":"prefix","values":["check"]}}}]});
        let config =
            "schema_version: 2\npacks: []\nrules: rules.yml\naccess_paths: {write: [.] }\n";
        let bundle =
            crate::configuration::Bundle::capture(config, &[], Some(&rules.to_string())).unwrap();
        let context = super::super::mcp::initialize_fixture(root, &bundle);
        let meta = project::metadata(&project::checkpoint(&context).unwrap());
        let setup = integrations::setup::prepare(
            root,
            &meta,
            integrations::IntegrationChoice::agent("codex"),
        )
        .unwrap()
        .unwrap();
        integrations::apply(&context, &meta, &setup).unwrap();
        Prepared::new(&context, false)
            .unwrap()
            .commit(&context, &|| Ok(()))
            .unwrap();

        // An operator invocation opens the project and completes launcher
        // maintenance before it prepares the mode review.
        let context = super::super::open(root).unwrap();
        let plan = Prepared::new(&context, true).unwrap();
        let path = integrations::prefix_rules::codex_path().unwrap();
        assert_eq!(plan.home_prefix_destination, Some(path));
        let destination = root.join(path);
        assert!(!destination.exists());
        git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            blob.trim(),
            path,
        ]);
        let index = root.join(".git/index");
        let before = std::fs::read(&index).unwrap();

        let state = project::checkpoint(&context).unwrap();
        assert!(!plan.stale(&state, Path::new(&context.project_root)));
        let receipt = plan.commit(&context, &|| Ok(())).unwrap();
        assert_eq!(receipt["enforcement"], "enabled", "{receipt}");
        assert_eq!(receipt["repair_needed"], true, "{receipt}");
        assert!(
            receipt["setup_error"]
                .as_str()
                .unwrap()
                .contains("from the Git index"),
            "{receipt}"
        );
        assert_eq!(std::fs::read(index).unwrap(), before);
        assert!(!destination.exists());
    }

    #[test]
    fn disabling_writes_the_local_file_and_the_checkpoint_keeps_no_copy() {
        let (root, context) = crate::review::tests::enrolled();
        std::fs::write(
            root.path().join(".shield/config.yml"),
            "schema_version: 1\npacks: []\n",
        )
        .unwrap();
        Prepared::new(&context, false)
            .unwrap()
            .commit(&context, &|| Ok(()))
            .unwrap();
        let local = std::fs::read_to_string(root.path().join(".shield/config.local.yml")).unwrap();
        assert!(local.contains("enforcement: disabled"), "{local}");
        let stored: Value = serde_json::from_slice(
            &std::fs::read(root.path().join(".shield/state/state.json")).unwrap(),
        )
        .unwrap();
        assert_ne!(stored["enforcement"]["enabled"], false, "{stored}");
        // The next hook read follows the file.
        assert!(!current(root.path()).unwrap());
    }

    #[test]
    fn shield_mode_is_local_preserves_authority_and_rejects_stale_reviews() {
        let (root, context) = fixture();
        let before = project::checkpoint(&context).unwrap();
        let stale = Prepared::new(&context, false).unwrap();
        let plan = Prepared::new(&context, false).unwrap();
        let review = plan.review();
        assert_eq!(
            (&review["before"], &review["after"]),
            (&json!("enabled"), &json!("disabled"))
        );
        assert!(review.get("enabled").is_none(), "{review}");
        assert!(current(root.path()).unwrap());
        let receipt = plan.commit(&context, &|| Ok(())).unwrap();
        assert_eq!(receipt["enforcement"], "disabled");
        assert!(receipt.get("enabled").is_none(), "{receipt}");
        assert_eq!(
            project::status(&context).unwrap()["enforcement"],
            "disabled"
        );
        assert!(!current(root.path()).unwrap());
        Prepared::new(&context, true)
            .unwrap()
            .commit(&context, &|| Ok(()))
            .unwrap();
        assert!(matches!(
            stale.commit(&context, &|| Ok(())),
            Err(Error::StaleSnapshot)
        ));
        let after = project::checkpoint(&context).unwrap();
        assert_eq!(before.policy_revision, after.policy_revision);
        assert_eq!(before.operator, after.operator);
        assert_eq!(before.read_requests.len(), after.read_requests.len());
        assert_eq!(before.run_requests.len(), after.run_requests.len());
        let state_path = root.path().join(".shield/state/state.json");
        let unchanged = std::fs::read(&state_path).unwrap();
        assert_eq!(
            Prepared::new(&context, true)
                .unwrap()
                .commit(&context, &|| Ok(()))
                .unwrap()["changed"],
            false
        );
        assert_eq!(std::fs::read(state_path).unwrap(), unchanged);
        let status = project::status(&context).unwrap();
        assert_eq!(status["enforcement"], "enabled");
        assert!(status.get("enabled").is_none(), "{status}");
        assert!(status["integration_state"].is_string(), "{status}");
    }

    #[test]
    fn shield_mode_defaults_to_enabled_but_malformed_state_cannot_disable_it() {
        let (root, context) = fixture();
        let path = root.path().join(".shield/state/state.json");
        let mut value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value.as_object_mut().unwrap().remove("enforcement");
        std::fs::write(&path, value.to_string()).unwrap();
        assert!(current(root.path()).unwrap());
        value["enforcement"] = json!({"enabled":"false","generation":0});
        std::fs::write(&path, value.to_string()).unwrap();
        assert!(current(root.path()).is_err());
        assert!(Prepared::new(&context, false).is_err());
    }
}
