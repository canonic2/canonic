//! Pure, conservative tool-effect hints from submitted arguments.

use crate::policy::Request;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
mod arguments;
mod docker;
pub(crate) use docker::isolated_bind_source;
mod evidence;
mod git;
#[cfg(test)]
mod tests;

/// Reusable possible-effect predicates. These carry no allow/deny/profile values.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    /// Repository object/index/reference mutation.
    RepositoryWrite,
    /// Checkout/host file mutation.
    WorktreeWrite,
    /// Removal of repository, checkout, daemon, or image data.
    DataRemoval,
    /// Rewrite of existing references/history.
    HistoryRewrite,
    /// Transfer to/from a remote service.
    Network,
    /// Hooks, helpers, plugins, arbitrary processes or container commands.
    CodeExecution,
    /// Docker daemon objects/lifecycle mutation.
    DaemonWrite,
    /// Image construction from a build definition.
    ImageBuild,
    /// Host directories/devices exposed to a runtime.
    HostExposure,
    /// Elevated runtime privileges requested.
    PrivilegedRuntime,
    /// Configuration/credential changes or injection.
    Configuration,
}

/// Possible tool effects classified from literal executable names and arguments.
#[derive(Debug, Serialize)]
pub struct Hints {
    model: &'static str,
    tool_hint: &'static str,
    command: Option<String>,
    effects: BTreeSet<Effect>,
    complete: bool,
    unresolved: Vec<&'static str>,
    global_options: Vec<arguments::OptionValue>,
    command_path: Vec<String>,
    /// Inspectable possible nested execution with its own runtime namespace.
    pub nested: Vec<NestedExecution>,
    /// The exact request remains available; options/config/paths are never discarded.
    pub request: Request,
}

pub(crate) const DOCKER_IMAGE_COMMAND: &str = "image-command";

/// The submitted Docker selectors. These do not bind a daemon or container ID.
#[derive(Clone, Copy)]
pub(crate) struct DockerExecTarget<'a> {
    pub(crate) context: Option<&'a str>,
    pub(crate) container: &'a str,
    pub(crate) plain_exec: bool,
}

/// Retained indirect code with declared uncertainty; never a host launch request.
#[derive(Debug, Serialize)]
pub struct NestedExecution {
    /// Origin of the possible execution (alias or container argv).
    pub kind: &'static str,
    /// Shell source when explicitly supplied as an executable shell alias.
    pub source: Option<String>,
    /// Literal words for the other runtime. Image command words need not name a program.
    pub argv: Vec<String>,
    /// Index in the original argv supplying this evidence.
    pub argument_index: usize,
    /// Runtime namespace; no mapping to host paths is asserted.
    pub namespace: &'static str,
}

impl Hints {
    pub(crate) fn review_scope(&self) -> impl Serialize + '_ {
        (
            &self.tool_hint,
            &self.command,
            &self.effects,
            self.complete,
            &self.unresolved,
        )
    }

    pub(crate) fn docker_context(&self) -> Option<&str> {
        let mut contexts = self
            .global_options
            .iter()
            .filter(|option| option.name == "--context");
        let context = contexts.next()?.value.as_deref()?;
        contexts.next().is_none().then_some(context)
    }

    pub(crate) fn default_docker_run_without_mounts(&self) -> bool {
        self.tool_hint == "docker"
            && matches!(self.command.as_deref(), Some("run" | "container run"))
            && self.global_options.is_empty()
            && !self.may(Effect::HostExposure)
    }

    pub(crate) fn docker_exec_target(
        &self,
        nested: &NestedExecution,
    ) -> Option<DockerExecTarget<'_>> {
        if self.tool_hint != "docker"
            || nested.kind != "container-exec"
            || !matches!(self.command.as_deref(), Some("exec" | "container exec"))
        {
            return None;
        }
        let container_index = nested.argument_index.checked_sub(1)?;
        let container = self.request.arguments.get(container_index)?;
        let context = self.docker_context();
        let context_words = 1 + usize::from(self.request.arguments[0] == "--context");
        let plain_exec = context.is_some()
            && self.global_options.len() == 1
            && container_index == context_words + self.command_path.len();
        Some(DockerExecTarget {
            context,
            container,
            plain_exec,
        })
    }

    pub(crate) fn private_input_view(&self) -> impl serde::Serialize + '_ {
        evidence::PrivateInput(self)
    }
    /// Test a possible effect without choosing a permission or profile.
    #[must_use]
    pub fn may(&self, effect: Effect) -> bool {
        self.effects.contains(&effect)
    }

    pub(crate) fn symbolic(request: &Request, effects: &[Effect]) -> Self {
        Self {
            model: "symbolic-possible-effects-proof-v1",
            tool_hint: "symbolic",
            command: None,
            effects: effects.iter().copied().collect(),
            complete: false,
            unresolved: vec!["symbolic-comparison-only"],
            global_options: Vec::new(),
            command_path: Vec::new(),
            nested: Vec::new(),
            request: request.clone(),
        }
    }
}

/// Annotate recognizable Git/Docker names and retain the original request.
/// Unknown commands/options and implicit helpers retain incomplete coverage.
#[must_use]
pub fn classify(request: &Request) -> Option<Hints> {
    let name = request.executable.rsplit('/').next()?;
    if !matches!(name, "git" | "docker") {
        return None;
    }
    let mut hints = Hints {
        model: "possible-tool-effects-v2",
        tool_hint: if name == "git" { "git" } else { "docker" },
        command: None,
        effects: BTreeSet::new(),
        complete: false,
        unresolved: Vec::new(),
        global_options: Vec::new(),
        command_path: Vec::new(),
        nested: Vec::new(),
        request: request.clone(),
    };
    if name == "git" {
        git::classify(&mut hints);
    } else {
        docker::classify(&mut hints);
    }
    Some(hints)
}
