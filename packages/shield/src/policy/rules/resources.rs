//! Explicit resource evidence boundary; unavailable facts never prove containment.
use crate::policy::{Error, rules::patterns::Provider};
use serde_json::Value;

pub(crate) trait Resources {
    /// Check an MCP path in the declared server coordinate system. A caller
    /// without project-relative observations cannot infer that base.
    fn field_path(
        &self,
        path: &str,
        predicate: &Value,
        recursive: bool,
        relative_to: &str,
        patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        if relative_to != "cwd" {
            return Ok(Some("evidence_unavailable"));
        }
        self.argument_path(path, predicate, recursive, false, patterns)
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
    /// Whether the observed tool resolves this option against earlier directory switches.
    fn chains_argument_directory(&self, _name: &str) -> bool {
        false
    }
    fn executable(&self, _reference: &Value) -> Option<&'static str> {
        Some("evidence_unavailable")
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

/// A parsed read in an approved container namespace. Used only for reviewed
/// stock reader rules. No host path or executable identity is established.
pub(in crate::policy) struct ContainerRead;
impl Resources for ContainerRead {
    fn predicate_evidence(&self, key: &str) -> Option<Value> {
        (key == "targets").then(|| serde_json::json!({"namespace": "container"}))
    }

    fn predicate(
        &self,
        key: &str,
        predicate: &Value,
        _patterns: &dyn Provider,
    ) -> Result<Option<&'static str>, Error> {
        Ok((key != "targets" || predicate["action"] != "read").then_some("evidence_unavailable"))
    }

    fn coverage(&self, _predicates: &[&Value]) -> bool {
        true
    }
}
