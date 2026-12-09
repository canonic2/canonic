//! Explicit resource evidence boundary; unavailable facts never prove containment.
use crate::{
    effects::DockerExecTarget,
    policy::{Error, rules::patterns::Provider},
};
use serde_json::{Value, json};

pub(crate) trait Resources {
    /// Capture an outside-location witness for one requirement predicate.
    fn begin_location_check(&self) {}

    fn finish_location_check(&self) -> Option<Value> {
        None
    }

    /// Check an MCP path against one validated `field_paths` selection, in the
    /// declared server coordinate system. A caller without project-relative
    /// observations cannot infer that base.
    fn field_path(
        &self,
        _pointer: Option<&str>,
        path: &str,
        selection: &Value,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        if selection["relative_to"].as_str().unwrap_or("cwd") != "cwd" {
            return Ok(Some("evidence_unavailable"));
        }
        self.argument_path(
            path,
            &selection["path"],
            selection["recursive"] == true,
            false,
            patterns,
        )
    }
    /// Bounded facts retained by the resource owner, never raw OS errors.
    fn predicate_evidence(&self, _key: &str) -> Option<Value> {
        None
    }
    /// Explain an unavailable location check for a single explicit file target.
    fn unavailable_file_evidence(
        &self,
        _key: &str,
        _predicate: &Value,
        _patterns: &dyn Provider,
    ) -> Option<Value> {
        None
    }
    /// Check one explicitly parsed argument path, without claiming a complete
    /// runtime filesystem footprint for the executable.
    fn argument_path(
        &self,
        _path: &str,
        _predicate: &Value,
        _recursive: bool,
        _existing_file: bool,
        _patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Ok(Some("evidence_unavailable"))
    }
    /// Check a Git directory argument, a Git folder or a linked worktree's
    /// Git file, with every repository folder Git reads through it.
    fn git_dir_argument(
        &self,
        _path: &str,
        _predicate: &Value,
        _patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Ok(Some("evidence_unavailable"))
    }
    fn command_environment_path(
        &self,
        _path: &str,
        _launch_cwd: &str,
        _predicate: &Value,
        _patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Ok(Some("evidence_unavailable"))
    }
    /// Whether the observed tool resolves this option against earlier directory switches.
    fn chains_argument_directory(&self, _name: &str) -> bool {
        false
    }
    fn executable(&self, _reference: &Value) -> Option<&'static str> {
        Some("evidence_unavailable")
    }
    fn executable_location(
        &self,
        _predicate: &Value,
        _patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Ok(Some("evidence_unavailable"))
    }
    fn supabase_test_db(&self, _container: &str, _path: &str) -> bool {
        false
    }
    fn project_file(
        &self,
        _path: &str,
        _predicate: &Value,
        _patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Ok(Some("evidence_unavailable"))
    }
    fn cwd(
        &self,
        _predicate: &Value,
        _patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Ok(Some("evidence_unavailable"))
    }
    fn predicate(
        &self,
        _key: &str,
        _predicate: &Value,
        _patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Ok(Some("evidence_unavailable"))
    }
    fn coverage(&self, _predicates: &[&Value]) -> bool {
        false
    }
    fn ensure_budget(&self) -> Result<(), Error> {
        Ok(())
    }
}

// Pure source/argv evaluation cannot manufacture mutable filesystem observations.
pub(in crate::policy) struct Unavailable;
impl Resources for Unavailable {}

/// Evidence about container reads. Only reviewed stock reader rules may use
/// the modeled read; other rules retain an unavailable filesystem scope.
pub(crate) struct ContainerRead<'a> {
    pub(crate) target: Option<DockerExecTarget<'a>>,
    /// The reviewed Baseline behavior a reader rule needs to use the read.
    pub(crate) authorizes_rule: Option<crate::policy::baseline::Behaviors>,
}

impl ContainerRead<'_> {
    pub(crate) fn authorizes(&self, reviewed: crate::policy::baseline::Behaviors) -> bool {
        self.authorizes_rule
            .is_some_and(|required| reviewed.contains(required))
    }
}

impl Resources for ContainerRead<'_> {
    fn predicate_evidence(&self, key: &str) -> Option<Value> {
        if key != "targets" {
            return None;
        }
        let mut evidence = json!({"namespace": "container"});
        if let Some(target) = self.target {
            for (key, value) in [
                ("docker_context", target.context),
                ("container_selector", Some(target.container)),
            ] {
                if let Some(value) = value.filter(|value| {
                    value.len() <= 128
                        && value
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"._-/".contains(&byte))
                }) {
                    evidence[key] = json!(value);
                }
            }
        }
        if self.authorizes_rule.is_none() {
            evidence["resource"] =
                json!({"kind": "container_filesystem", "code": "scope_unverified"});
        }
        Some(evidence)
    }

    fn predicate(
        &self,
        key: &str,
        predicate: &Value,
        _patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Ok(
            (self.authorizes_rule.is_none() || key != "targets" || predicate["action"] != "read")
                .then_some("evidence_unavailable"),
        )
    }

    fn coverage(&self, _predicates: &[&Value]) -> bool {
        self.authorizes_rule.is_some()
    }
}
