//! Per-user signing defaults shared by runner setup, CLI and MCP clients.
use crate::error::{Error, Result};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod identities;
mod storage;
#[cfg(test)]
pub(crate) mod tests;

type Teams = BTreeMap<String, String>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Selection {
    pub runner_team_id: String,
    /// The bundle ID the runner is built with; Xcode adds `.xctrunner`.
    pub runner_bundle_id: String,
    pub source: &'static str,
}

/// A change to the saved runner bundle ID, made with the saved team.
pub(crate) enum BundleChange {
    Keep,
    Set(String),
    Reset,
}

/// The runner's bundle ID unless the host saved another. An App ID belongs to
/// one team worldwide, so each team builds the runner under its own.
pub(crate) fn default_bundle(team: &str) -> String {
    format!("com.canonic.testrun.RunnerTests.{team}")
}

pub(crate) fn validate_bundle(id: &str) -> Result<()> {
    let valid = id.len() <= 128
        && id.contains('.')
        && !id.ends_with(".xctrunner")
        && id.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if valid {
        Ok(())
    } else {
        Err(Error::invalid(
            "A reverse-DNS runner bundle ID such as com.example.testrun.RunnerTests is required; Xcode adds .xctrunner itself",
        ))
    }
}

pub(crate) fn validate_team(team: &str) -> Result<()> {
    if team.len() == 10
        && team
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        Ok(())
    } else {
        Err(Error::invalid(
            "A ten-character signing team ID is required",
        ))
    }
}

fn choose(requested: Option<&str>, teams: &Teams) -> Result<String> {
    if let Some(team) = requested {
        validate_team(team)?;
        if teams.contains_key(team) {
            return Ok(team.into());
        }
        return Err(Error::new("SIGNING_IDENTITY_REQUIRED", "The selected team has no valid local Apple Development signing identity; repair signing in Xcode Settings > Accounts or change the default with testrun signing setup")
            .details(json!({"runnerTeamId":team,"availableTeamIds":teams.keys().collect::<Vec<_>>(),"availableTeams":teams,"nextAction":"testrun signing setup"})));
    }
    if teams.len() == 1 {
        return Ok(teams.keys().next().unwrap().clone());
    }
    Err(Error::new("SIGNING_TEAM_REQUIRED", if teams.is_empty() {
        "Configure an Apple Development signing identity in Xcode Settings > Accounts, then run testrun signing setup"
    } else {
        "Choose a default with testrun signing setup --runner-team-id TEAM_ID --non-interactive, or supply runnerTeamId for this connection only"
    }).details(json!({"availableTeamIds":teams.keys().collect::<Vec<_>>(),"availableTeams":teams,"nextAction":"testrun signing setup"})))
}

/// Explicit connection overrides do not read or change host preferences.
/// A connection's bundle ID, from the request or its project, replaces the
/// selected team's ID for that connection only.
pub(crate) async fn select(requested: Option<&str>, bundle: Option<&str>) -> Result<Selection> {
    if let Some(team) = requested {
        validate_team(team)?;
    }
    if let Some(id) = bundle {
        validate_bundle(id)?;
    }
    let teams = identities::discover().await?;
    let requested = requested.map(str::to_owned);
    let mut selection = tokio::task::spawn_blocking(move || {
        storage::Store::host()?.connection(&teams, requested.as_deref())
    })
    .await
    .map_err(|_| Error::new("HOST_IO", "Signing settings task failed"))??;
    if let Some(id) = bundle {
        id.clone_into(&mut selection.runner_bundle_id);
    }
    Ok(selection)
}

/// Applies the working directory's project signing to a `connect` request. The
/// manager serves every project, so each client supplies its own.
pub(crate) fn working_project_signing(
    name: &str,
    args: &mut Value,
    project: Option<&std::path::Path>,
    config: Option<&std::path::Path>,
) -> Result<()> {
    if name != "connect" {
        return Ok(());
    }
    if let Some(root) = project {
        return project_signing_at(root, config, args);
    }
    let root = std::env::current_dir()
        .map_err(|_| Error::new("HOST_IO", "Cannot read the working directory"))?;
    project_signing(&root, args)
}

/// Fills a physical iPhone connection's signing from the project's
/// `ios.signing`, after `testrun.local.yml` is merged, unless the request
/// names its own. A folder without configuration adds nothing.
pub(crate) fn project_signing(root: &std::path::Path, args: &mut Value) -> Result<()> {
    project_signing_at(root, None, args)
}

fn project_signing_at(
    root: &std::path::Path,
    config: Option<&std::path::Path>,
    args: &mut Value,
) -> Result<()> {
    let device = args["targetId"]
        .as_str()
        .is_some_and(|target| target.starts_with("device:"));
    if !device || args["setup"] != true {
        return Ok(());
    }
    let loaded = match crate::configuration::load_at(root, config) {
        Ok(loaded) => loaded,
        Err(error) if config.is_none() && error.code == "CONFIG_IO" && !has_configuration(root) => {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let signing = &loaded.value["ios"]["signing"];
    for (field, key) in [
        ("runnerTeamId", "team_id"),
        ("runnerBundleId", "runner_bundle_id"),
    ] {
        if args[field].is_null()
            && let Some(value) = signing[key].as_str()
        {
            args[field] = json!(value);
        }
    }
    Ok(())
}

fn has_configuration(root: &std::path::Path) -> bool {
    ["testrun.yml", ".config/testrun.yml"]
        .iter()
        .any(|name| root.join(name).exists())
}

/// Set a host default, or validate/reuse it and select a sole candidate.
pub(crate) async fn setup(requested: Option<&str>, bundle: BundleChange) -> Result<Selection> {
    if let Some(team) = requested {
        validate_team(team)?;
    }
    if let BundleChange::Set(id) = &bundle {
        validate_bundle(id)?;
    }
    let teams = identities::discover().await?;
    let requested = requested.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        storage::Store::host()?.resolve_with(&teams, requested.as_deref(), bundle)
    })
    .await
    .map_err(|_| Error::new("HOST_IO", "Signing settings task failed"))?
}

/// Discovery and saved preference without selecting a different account.
pub(crate) async fn inspect() -> Result<Value> {
    let teams = identities::discover().await?;
    tokio::task::spawn_blocking(move || inspect_store(&teams, &storage::Store::host()?))
        .await
        .map_err(|_| Error::new("HOST_IO", "Signing settings task failed"))?
}

fn inspect_store(teams: &Teams, store: &storage::Store) -> Result<Value> {
    let saved = store.saved()?;
    let bundle = store.saved_bundle()?;
    Ok(
        json!({"savedTeamId":saved,"savedRunnerBundleId":bundle,"availableTeams":teams,"availableTeamIds":teams.keys().collect::<Vec<_>>(),"settingsPath":store.path}),
    )
}
