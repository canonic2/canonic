//! Operator CLI workflows for configuring Shield's pre-evaluation reviewer agent.
use super::terminal::Terminal;
use crate::{
    cli::public::{Reviewer, ReviewerCommand},
    configuration::settings::Reviewer as ReviewerConfig,
    review::{Error, settings},
    reviewer::config,
};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn run(
    start: &Path,
    explicit_project: bool,
    input: &Reviewer,
    json_mode: bool,
) -> Result<Value, Error> {
    match &input.command {
        ReviewerCommand::Show => {
            let root = discover_root(start, explicit_project)?;
            config::status(root.as_deref())
        }
        ReviewerCommand::Set {
            agent,
            model,
            executable,
            timeout_seconds,
            local,
            dry_run,
        } => {
            let desired = ReviewerConfig {
                agent: agent.clone(),
                model: model.clone(),
                executable: executable.clone(),
                timeout_seconds: *timeout_seconds,
            };
            set(start, &desired, *local, *dry_run, json_mode)
        }
        ReviewerCommand::Remove { local, dry_run } => remove(start, *local, *dry_run, json_mode),
    }
}

fn set(
    start: &Path,
    desired: &ReviewerConfig,
    local: bool,
    dry_run: bool,
    json_mode: bool,
) -> Result<Value, Error> {
    desired.validate()?;
    let resolved = config::resolve_executable(desired);
    let resolved_str = resolved.as_ref().map(|p| p.display().to_string());
    let desired_json = config::reviewer_json(desired);
    if local {
        let context = super::project(start)?;
        let current = config::read_local(Path::new(&context.project_root))?;
        let review = json!({
            "operation": "set reviewer",
            "scope": "project",
            "layer": "local",
            "project": context.project_root,
            "previous": current.as_ref().map(config::reviewer_json),
            "reviewer": desired_json,
            "available": resolved.is_some(),
            "resolved_executable": resolved_str,
        });
        if dry_run {
            return Ok(json!({
                "dry_run": true,
                "scope": "local",
                "review": review,
                "reviewer": desired_json,
                "available": resolved.is_some(),
                "resolved_executable": resolved_str,
            }));
        }
        let mut tty = Terminal::required(json_mode)?;
        tty.confirm_admin(&review, &context.project_root)?;
        settings::write(&context, &settings::reviewer(desired.clone()))?;
        return Ok(json!({
            "status": "configured",
            "scope": "local",
            "project": context.project_root,
            "reviewer": desired_json,
            "available": resolved.is_some(),
            "resolved_executable": resolved_str,
        }));
    }
    let path = config::user_path()?;
    let current = config::read_user()?;
    let target_file = path.display().to_string();
    let review = json!({
        "operation": "set reviewer",
        "scope": "user",
        "layer": "user",
        "target_file": target_file,
        "previous": current.as_ref().map(config::reviewer_json),
        "reviewer": desired_json,
        "available": resolved.is_some(),
        "resolved_executable": resolved_str,
    });
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "scope": "user",
            "target_file": target_file,
            "review": review,
            "reviewer": desired_json,
            "available": resolved.is_some(),
            "resolved_executable": resolved_str,
        }));
    }
    let mut tty = Terminal::required(json_mode)?;
    let label = review_root(start)?;
    tty.confirm_admin(&review, &label)?;
    let written = config::write_user(desired)?;
    Ok(json!({
        "status": "configured",
        "scope": "user",
        "target_file": written.display().to_string(),
        "reviewer": desired_json,
        "available": resolved.is_some(),
        "resolved_executable": resolved_str,
    }))
}

fn remove(start: &Path, local: bool, dry_run: bool, json_mode: bool) -> Result<Value, Error> {
    if local {
        let context = super::project(start)?;
        let current = config::read_local(Path::new(&context.project_root))?;
        if current.is_none() {
            return Ok(json!({
                "status": "unchanged",
                "scope": "local",
                "project": context.project_root,
                "removed": false,
            }));
        }
        let review = json!({
            "operation": "remove reviewer",
            "scope": "project",
            "layer": "local",
            "project": context.project_root,
            "previous": current.as_ref().map(config::reviewer_json),
        });
        if dry_run {
            return Ok(json!({
                "dry_run": true,
                "scope": "local",
                "review": review,
                "removed": true,
            }));
        }
        let mut tty = Terminal::required(json_mode)?;
        tty.confirm_admin(&review, &context.project_root)?;
        let removed = settings::remove_reviewer(&context)?;
        return Ok(json!({
            "status": if removed { "removed" } else { "unchanged" },
            "scope": "local",
            "project": context.project_root,
            "removed": removed,
        }));
    }
    let path = config::user_path()?;
    let target_file = path.display().to_string();
    let current = config::read_user()?;
    if current.is_none() {
        return Ok(json!({
            "status": "unchanged",
            "scope": "user",
            "target_file": target_file,
            "removed": false,
        }));
    }
    let review = json!({
        "operation": "remove reviewer",
        "scope": "user",
        "layer": "user",
        "target_file": target_file,
        "previous": current.as_ref().map(config::reviewer_json),
    });
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "scope": "user",
            "target_file": target_file,
            "review": review,
            "removed": true,
        }));
    }
    let mut tty = Terminal::required(json_mode)?;
    let label = review_root(start)?;
    tty.confirm_admin(&review, &label)?;
    let removed = config::remove_user()?;
    Ok(json!({
        "status": if removed { "removed" } else { "unchanged" },
        "scope": "user",
        "target_file": target_file,
        "removed": removed,
    }))
}

fn discover_root(start: &Path, explicit: bool) -> Result<Option<std::path::PathBuf>, Error> {
    if explicit {
        return Ok(Some(super::selected_root(start)?));
    }
    let Ok(canonical) = start.canonicalize() else {
        return Ok(None);
    };
    Ok(canonical
        .ancestors()
        .find(|dir| crate::layout::configured(dir))
        .map(Path::to_path_buf))
}

fn review_root(start: &Path) -> Result<String, Error> {
    let dir = start.canonicalize().or_else(|_| std::env::current_dir())?;
    dir.to_str()
        .map(str::to_owned)
        .ok_or(Error::Invalid("review directory must be UTF-8"))
}
