//! Policy requirement adapter for verified local `git fast-export | git fast-import` pipelines.
use super::{Error, Facts, Provider, selectors, validation};
use crate::{location::StdinSource, policy::resolution::normalized::Input};
use serde_json::Value;

pub(crate) const KEY: &str = "git_fast_import_pipeline";
pub(crate) const CAPABILITY: &str = "git-fast-import-pipeline-v1";
pub(crate) const LOCAL_GIT_FAST_EXPORT: &str = "local_git_fast_export";

pub(crate) fn validate(value: &Value) -> Result<(), Error> {
    selectors::fields(value, &["producer", "destination"])?;
    if value["producer"].as_str() != Some(LOCAL_GIT_FAST_EXPORT) {
        return Err(Error::Contract(
            "git_fast_import_pipeline requires producer: local_git_fast_export",
        ));
    }
    let destination = value.get("destination").ok_or(Error::Syntax)?;
    validation::path_predicate(destination)?;
    if destination.get("within").is_none() {
        return Err(Error::Contract(
            "git_fast_import_pipeline destination requires a within path predicate",
        ));
    }
    Ok(())
}

pub(crate) fn evaluate(
    predicate: &Value,
    facts: &Facts<'_>,
    patterns: &dyn Provider,
) -> Result<Option<&'static str>, Error> {
    let Input::Argv {
        executable,
        arguments,
        ..
    } = facts.input
    else {
        return Ok(Some("evidence_unavailable"));
    };
    let Some(locations) = facts
        .locations
        .filter(|_| facts.known_arguments && facts.known_cwd)
    else {
        return Ok(Some("evidence_unavailable"));
    };
    if !facts
        .context
        .working_files
        .as_ref()
        .is_some_and(|scope| scope.stdin == StdinSource::GitFastExport)
    {
        return Ok(Some("predicate_mismatch"));
    }
    let (submitted_exe, submitted_args) = locations
        .submitted_argv()
        .unwrap_or((executable.as_str(), arguments.as_slice()));
    let Some(target) = crate::effects::parse_fast_import_consumer(submitted_exe, submitted_args)
    else {
        return Ok(Some("predicate_mismatch"));
    };
    let dirs: Vec<&str> = target.dirs.iter().map(String::as_str).collect();
    locations.git_fast_import_destination(
        &dirs,
        target.git_dir.as_deref(),
        &predicate["destination"],
        patterns,
    )
}
