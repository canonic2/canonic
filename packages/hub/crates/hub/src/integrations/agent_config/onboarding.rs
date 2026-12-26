//! Project setup composes the existing configuration and workspace owners.
//! Preparation reads only; application never launches configured targets.

use super::{
    Error, Result,
    layout::{Root, Scope},
};
use crate::{
    features::configuration,
    interface::cli::{Cli, Command, WorkspaceCommand},
    workspaces,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) struct Plan {
    cli: Cli,
    root: Root,
    create: bool,
    inputs: Vec<(String, String)>,
    workspace: Option<String>,
    provider: &'static str,
    project_root: bool,
}

fn failure(error: impl std::fmt::Display) -> Error {
    Error::Other(anyhow::anyhow!("{error}"))
}

fn inputs(cli: &Cli, root: &Root) -> Result<Vec<(String, String)>> {
    Ok(
        configuration::load_at(&root.path, cli.config.as_deref(), &BTreeMap::new())
            .map_err(failure)?
            .inputs
            .into_iter()
            .map(|input| (input.file, input.sha256))
            .collect(),
    )
}

/// Workspaces need a Unix host. Elsewhere setup still creates the project
/// configuration and publishes, without registering this directory.
const REGISTERS: bool = cfg!(unix);

/// The registration once setup is applied, for results.
const OUTCOME: &str = if REGISTERS {
    "registered"
} else {
    "unsupported"
};

fn registered(root: &Root, project: &workspaces::project::Location) -> Result<Option<String>> {
    if !REGISTERS {
        return Ok(None);
    }
    match workspaces::select_directory(&project.state, root.path.clone()) {
        Ok(id) => Ok(Some(id)),
        Err(error) if error.code == "workspace_selection" && project.linked_checkout.is_none() => {
            Ok(None)
        }
        Err(error) => Err(Error::Project(error)),
    }
}

impl Plan {
    pub(crate) fn prepare(cli: &Cli, root: &Root) -> Result<Option<Self>> {
        if root.scope != Scope::Project {
            return Ok(None);
        }
        let create = configuration::location::select(&root.path, cli.config.as_deref())
            .map_err(failure)?
            .is_none();
        let inputs = if create {
            Vec::new()
        } else {
            inputs(cli, root)?
        };
        let provider = if workspaces::project::gate_project(&root.path) {
            "gate"
        } else if root.path.join(".git").exists() {
            "git"
        } else {
            "directory"
        };
        let project = workspaces::project::exact(&root.path).map_err(Error::Project)?;
        let workspace = registered(root, &project)?;
        // Registration needs a manager endpoint. Refuse in the review, before
        // any configuration is written.
        #[cfg(unix)]
        if workspace.is_none() {
            workspaces::manager::transport::check_host(&project.state).map_err(failure)?;
        }
        Ok(Some(Self {
            cli: cli.clone(),
            root: root.clone(),
            create,
            inputs,
            workspace,
            provider,
            project_root: project.linked_checkout.is_none(),
        }))
    }

    /// Whether this setup's review covers future managed workspaces: at the
    /// project root, on a host that has workspaces.
    pub(super) fn covers_workspaces(&self) -> bool {
        REGISTERS && self.project_root
    }

    /// The folder this setup prepares.
    pub(super) fn root(&self) -> &std::path::Path {
        &self.root.path
    }

    fn workspace(&self) -> Result<Option<String>> {
        let project = workspaces::project::exact(&self.root.path).map_err(Error::Project)?;
        if self.project_root != project.linked_checkout.is_none() {
            return Err(Error::Stale(
                "Run setup again because the directory's project changed during review".into(),
            ));
        }
        registered(&self.root, &project)
    }

    pub(crate) fn changes(&self) -> bool {
        self.create || self.registers()
    }

    /// Whether applying this plan registers the directory as a workspace.
    fn registers(&self) -> bool {
        REGISTERS && self.workspace.is_none()
    }

    pub(crate) fn review(&self) -> Value {
        json!({"configuration": if self.create { "create" } else { "present" },
            "provider": self.provider,
            "workspace": if self.registers() { "register" } else { OUTCOME }})
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.create {
            if configuration::location::configured(&self.root.path, self.cli.config.as_deref()) {
                return Err(Error::Stale(
                    "Project configuration appeared during setup; run setup again".into(),
                ));
            }
        } else if inputs(&self.cli, &self.root)? != self.inputs {
            return Err(Error::Stale(
                "Project configuration changed during setup; run setup again".into(),
            ));
        }
        if self.workspace.is_some() && self.workspace()? != self.workspace {
            return Err(Error::Stale(
                "Workspace registration changed during setup; run setup again".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn apply(&self) -> Result<Value> {
        // The caller validates before any marker write. A registered,
        // unchanged project needs no effects and no second registry read.
        if !self.changes() {
            return Ok(
                json!({"configuration":"present", "workspace":OUTCOME, "workspace_id":self.workspace}),
            );
        }
        self.validate()?;
        if self.create {
            configuration::initialize(
                &self.root.path,
                self.cli.config.as_deref(),
                false,
                Some(self.provider),
            )
            .map_err(failure)?;
            // A pre-existing local overlay also participates in readiness.
            inputs(&self.cli, &self.root)?;
        }
        let mut selected = self.workspace()?;
        if self.workspace.is_some() && selected != self.workspace {
            return Err(Error::Stale(
                "Workspace registration changed during setup; run setup again".into(),
            ));
        }
        if REGISTERS && selected.is_none() {
            let mut cli = self.cli.clone();
            cli.root.clone_from(&self.root.path);
            cli.root_explicit = true;
            cli.json = true;
            cli.command = Command::Workspace {
                command: WorkspaceCommand::Attach {
                    initial: crate::features::task::initial::Initial::default(),
                    name: "main".into(),
                    path: self.root.path.clone(),
                    request_id: None,
                    no_wait: false,
                    provider: "directory".into(),
                },
            };
            let outcome = workspaces::command(&cli, &mut |_| {}).map_err(failure)?;
            if outcome["operation"]["phase"] != "succeeded" {
                return Err(Error::RecoveryRequired(format!(
                    "Workspace registration is unfinished; inspect operation {}",
                    outcome["operation"]["id"]
                )));
            }
            selected = self.workspace()?;
        }
        Ok(json!({"configuration":"present", "workspace":OUTCOME, "workspace_id": selected}))
    }
}
