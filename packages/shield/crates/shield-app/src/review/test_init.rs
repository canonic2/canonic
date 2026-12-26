//! Development-build-only non-interactive enrollment for throwaway temporary
//! test projects. Compiled out of release builds, which keep controlling-terminal
//! confirmation as the sole enrollment boundary.
use super::{Error, initialization};
use crate::cli::TestInit;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

const REFUSAL: &str = "test-init requires --project and HOME inside the system temporary folder; use interactive `shield init` for real projects";

const OPTIONAL_ENV_VARS: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "SHIELD_DEBUG_LOG_DIR",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "COPILOT_HOME",
    "GEMINI_CLI_HOME",
];

pub(crate) fn run(
    input: &TestInit,
    cache_dir: Option<&Path>,
    debug_log_dir: Option<&Path>,
) -> Result<Value, Error> {
    let roots = system_temp_roots();
    if roots.is_empty() {
        return Err(Error::Invalid(REFUSAL));
    }
    let home = check_environment(&roots)?;
    let project_target = require_in_temp(&input.project, &roots)?;
    let cache_target = cache_dir
        .map(|dir| require_in_temp(dir, &roots))
        .transpose()?;
    if let Some(dir) = debug_log_dir {
        let _ = require_in_temp(dir, &roots)?;
    }
    let _ = require_in_temp(&crate::layout::init_destination(&project_target), &roots)?;
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project_target)?;
    let home = require_in_temp(&home.canonicalize()?, &roots)?;
    let project = require_in_temp(&project_target.canonicalize()?, &roots)?;
    let _ = require_in_temp(&crate::layout::init_destination(&project), &roots)?;
    let cache_dir = cache_target.as_deref();

    let mut receipt = if input.agents.is_empty() {
        enroll_without_agents(&project, cache_dir, input.baseline)?
    } else {
        let onboarding =
            initialization::Onboarding::prepare(&project, input.baseline, &input.agents)?;
        let mut receipt = onboarding.commit(&|| Ok(()), "cli", cache_dir)?;
        receipt["committed"] = json!(receipt.get("setup_error").is_none());
        receipt
    };
    receipt["schema_version"] = json!(1);
    receipt["project"] = json!(project);
    receipt["home"] = json!(home);
    Ok(receipt)
}

fn enroll_without_agents(
    project: &Path,
    cache_dir: Option<&Path>,
    baseline: bool,
) -> Result<Value, Error> {
    if crate::layout::state(project).join("state.json").exists() {
        let context = super::open(project)?;
        return super::project::status(&context);
    }
    let initial = initialization::prepare_candidate(project, cache_dir, baseline, || Ok(()))?;
    let prepared = initialization::Prepared::new(
        project,
        initial.policy,
        initial.metadata,
        initial.checkpoints,
    )?;
    prepared.commit(&|| Ok(())).map(|(_, receipt)| receipt)
}

fn require_env(name: &str, roots: &[PathBuf]) -> Result<PathBuf, Error> {
    let value = std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .ok_or(Error::Invalid(REFUSAL))?;
    require_in_temp(Path::new(&value), roots)
}

fn check_environment(roots: &[PathBuf]) -> Result<PathBuf, Error> {
    #[cfg(windows)]
    let home = {
        let _ = require_env("LOCALAPPDATA", roots)?;
        require_env("USERPROFILE", roots)?
    };
    #[cfg(not(windows))]
    let home = require_env("HOME", roots)?;
    for name in OPTIONAL_ENV_VARS {
        if let Some(value) = std::env::var_os(name).filter(|value| !value.is_empty()) {
            let _ = require_in_temp(Path::new(&value), roots)?;
        }
    }
    Ok(home)
}

fn system_temp_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = crate::agents::temporary_candidates()
        .into_iter()
        .filter_map(|candidate| candidate.canonicalize().ok())
        .filter(|resolved| resolved.is_dir() && is_system_temp_root(resolved))
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

fn is_system_temp_root(resolved: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        resolved == Path::new("/private/tmp")
            || resolved == Path::new("/private/var/tmp")
            || resolved.starts_with("/private/var/folders")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        resolved.starts_with("/tmp") || resolved.starts_with("/var/tmp")
    }
    #[cfg(windows)]
    {
        resolved.parent().is_some()
            && resolved.components().any(|component| {
                matches!(component, Component::Normal(name) if name.to_str().is_some_and(|s| {
                    s.eq_ignore_ascii_case("temp")
                        || s.eq_ignore_ascii_case("tmp")
                        || s.eq_ignore_ascii_case("_temp")
                }))
            })
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component.as_os_str());
                }
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

fn in_temp(resolved: &Path, roots: &[PathBuf]) -> bool {
    !resolved
        .components()
        .any(|component| matches!(component, Component::ParentDir))
        && roots
            .iter()
            .any(|root| crate::location::native_path_within(resolved, root) && resolved != *root)
}

fn require_in_temp(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, Error> {
    let absolute = std::path::absolute(path).map_err(|_| Error::Invalid(REFUSAL))?;
    let lexical = crate::location::resolve_existing(&lexical_normalize(&absolute));
    let resolved = crate::location::resolve_existing(&absolute);
    if in_temp(&lexical, roots) && in_temp(&resolved, roots) {
        Ok(resolved)
    } else {
        Err(Error::Invalid(REFUSAL))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_in_temp_accepts_children_and_refuses_roots_and_outside_paths() {
        let roots = system_temp_roots();
        assert_ne!(roots, Vec::<PathBuf>::new());
        let scratch = assert_fs::TempDir::new().unwrap();
        let child = scratch.path().join("project");
        assert!(require_in_temp(&child, &roots).is_ok());
        assert!(require_in_temp(&child.join("../../../../../../etc/shield.yml"), &roots).is_err());
        for root in &roots {
            assert!(require_in_temp(root, &roots).is_err(), "{root:?}");
        }
        #[cfg(unix)]
        {
            assert!(require_in_temp(Path::new("/"), &roots).is_err());
            assert!(require_in_temp(Path::new("/etc/shield-test"), &roots).is_err());
            let link = scratch.path().join("escape");
            std::os::unix::fs::symlink("/etc", &link).unwrap();
            assert!(require_in_temp(&link.join("project"), &roots).is_err());
        }
    }
}
