//! Owns MCP process startup: the enrolled project context, diagnostics and
//! the stdio connection's lifetime.
use crate::{
    cli::{McpServe, ReviewContext},
    mcp,
};
use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

#[cfg(test)]
mod tests;
pub(crate) mod update;

pub(crate) fn internal(input: &McpServe) -> Option<ExitCode> {
    let result = if let Some(path) = &input.publish_installation {
        update::installation::publish(path)
    } else if let Some(path) = &input.implementation_worker {
        update::worker_main(path, input.implementation_parent.unwrap_or_default())
    } else {
        return None;
    };
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Shield MCP setup failed: {error}");
            ExitCode::FAILURE
        }
    })
}

#[expect(
    clippy::bufreader_stdin,
    reason = "the transport moves the input reader to a thread, and StdinLock is not Send"
)]
fn process_input() -> io::BufReader<io::Stdin> {
    io::BufReader::new(io::stdin())
}

pub(crate) fn run(
    project: Option<&Path>,
    input: &McpServe,
    log: &Arc<crate::diagnostics::Log>,
) -> ExitCode {
    let lifecycle = mcp::lifecycle::Log::start(log);
    let mut options = mcp::options(Some(log.clone()));
    options.observations = lifecycle.as_ref().map(mcp::lifecycle::Log::sender);
    if input.skills_only {
        return match mcp::serve_static(process_input(), io::stdout().lock(), &options) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    crate::review::retire_user_records();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let agent = input.agent.as_deref().map(crate::agents::canonical_id);
    let session = session_dir(agent);
    let target = match serve_project(project, &cwd, session.as_deref()) {
        Ok(target) => target,
        Err(error) => {
            eprintln!("Cannot start Shield MCP server: {error}");
            return ExitCode::FAILURE;
        }
    };
    let context = ReviewContext {
        project: target.clone(),
        agent: agent.map(str::to_owned),
        session_id: input.session_id.clone(),
        tool_use_id: input.tool_use_id.clone(),
    };
    if !crate::layout::discovery_root(&target) {
        return match mcp::onboarding::serve(
            context,
            log.clone(),
            process_input(),
            io::stdout().lock(),
            &options,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    log.event(
        "mcp_start",
        || serde_json::json!({"session_id":context.session_id,"agent":context.agent}),
    );
    let mismatch = session_mismatch(project, &target, &cwd, session.as_deref());
    let context = match review_context(&context) {
        Ok(mut context) => {
            context.session_project = mismatch.map(|path| path.display().to_string());
            context
        }
        Err(error) => {
            if matches!(
                error,
                crate::review::Error::StateFormat { .. }
                    | crate::review::Error::StateCorrupt { .. }
            ) {
                eprintln!("{error}");
            } else {
                eprintln!("Cannot start Shield MCP server: no Shield project; run shield init");
            }
            return ExitCode::FAILURE;
        }
    };
    let Ok(server) = mcp::Server::for_review(context).map(|server| server.with_log(log.clone()))
    else {
        eprintln!("Cannot start Shield project review server");
        return ExitCode::FAILURE;
    };
    match mcp::serve(server, process_input(), io::stdout().lock(), &options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// A validated integration-review receipt retains human forms across
/// connections, without importing native registration or caller claims.
pub(crate) fn review_context(
    input: &ReviewContext,
) -> Result<crate::review::Context, crate::review::Error> {
    let mut context = crate::review::cli::context(input)?;
    context.confirmed_mcp_forms = crate::agents::review::resolve(context.agent.as_deref())
        .confirmation()
        == crate::agents::review::Confirmation::Terminal
        && crate::review::bootstrap::forms_reviewed_at(Path::new(&context.project_root));
    Ok(context)
}

/// An explicit project selection, else the nearest project holding `cwd`.
pub(crate) fn project_path(
    project: Option<&Path>,
    cwd: &Path,
) -> Result<PathBuf, crate::review::Error> {
    let cwd = cwd.canonicalize()?;
    Ok(match explicit(project) {
        Some(project) => absolute_project(project, &cwd),
        None => nearest_project(&cwd).unwrap_or(&cwd).into(),
    })
}

/// The agent's session folder from this process's host-set environment.
fn session_dir(agent: Option<&str>) -> Option<PathBuf> {
    crate::agents::find(agent?)?
        .session_dir(&serde_json::Value::Null, &|name| std::env::var_os(name))
}

/// The project an MCP server serves. An explicit `--project` always selects
/// it, whatever the folder and environment the server inherited. Without one,
/// or with the published `--project .`, the server finds its project like a
/// native hook: the nearest project holding the agent's session folder, else
/// its launch folder, so the server and hooks agree in a fresh worktree.
pub(crate) fn serve_project(
    project: Option<&Path>,
    cwd: &Path,
    session: Option<&Path>,
) -> Result<PathBuf, crate::review::Error> {
    if explicit(project).is_some() {
        return project_path(project, cwd);
    }
    match session_project(session.unwrap_or(cwd)) {
        Some(found) => Ok(found),
        None => project_path(project, cwd),
    }
}

/// A `--project` that names a folder; the published `.` defers to discovery.
fn explicit(project: Option<&Path>) -> Option<&Path> {
    project.filter(|path| *path != Path::new("."))
}

/// The project holding the session folder (else the launch folder) when an
/// explicit selection serves another one.
fn session_mismatch(
    project: Option<&Path>,
    served: &Path,
    cwd: &Path,
    session: Option<&Path>,
) -> Option<PathBuf> {
    explicit(project)?;
    session_project(session.unwrap_or(cwd)).filter(|found| found != served)
}

/// The nearest folder at or above a canonical `cwd` that holds Shield project files.
fn nearest_project(cwd: &Path) -> Option<&Path> {
    cwd.ancestors()
        .find(|path| crate::layout::discovery_root(path))
}

/// The project holding the folder a host started its session in, found the way
/// Git finds a repository. A native hook uses it instead of its `--project`:
/// after a move, or in a worktree that inherited ignored agent settings, an
/// absolute `--project` names a folder that does not hold the session.
pub(crate) fn session_project(session: &Path) -> Option<PathBuf> {
    nearest_project(&session.canonicalize().ok()?).map(Path::to_path_buf)
}

fn absolute_project(project: &Path, cwd: &Path) -> PathBuf {
    let selected = if project.is_absolute() {
        project.into()
    } else {
        cwd.join(project)
    };
    selected.canonicalize().unwrap_or(selected)
}
