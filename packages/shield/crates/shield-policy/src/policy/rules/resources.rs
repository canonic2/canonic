//! Explicit resource evidence boundary; unavailable facts never prove containment.
use crate::policy::{Error, rules::patterns::Provider};
use serde_json::Value;

/// Options controlling one `argument_paths` selection check.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ArgumentPathOptions {
    pub(crate) recursive: bool,
    pub(crate) existing_file: bool,
    pub(crate) accept_session_temp: bool,
}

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
            ArgumentPathOptions {
                recursive: selection["recursive"] == true,
                ..Default::default()
            },
            patterns,
        )
    }
    /// Bounded facts retained by the resource owner, never raw OS errors.
    fn predicate_evidence(&self, _key: &str) -> Option<Value> {
        None
    }
    /// Explain the first target whose location check is unavailable.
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
        _options: ArgumentPathOptions,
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
    /// The original submitted argv before directory-option normalization, when
    /// a retry replaced the matched request.
    fn submitted_argv(&self) -> Option<(&str, &[String])> {
        None
    }
    /// Check the destination repository of a verified `git fast-export | git
    /// fast-import` pipeline, resolving any `-C` chain or `--git-dir` and
    /// verifying every repository folder against `predicate` and protected roots.
    fn git_fast_import_destination(
        &self,
        _dirs: &[&str],
        _git_dir: Option<&str>,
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
    fn executable_blake3(&self, _expected: &str) -> Option<&'static str> {
        Some("evidence_unavailable")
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
