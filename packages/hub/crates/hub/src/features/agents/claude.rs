#[cfg(target_os = "macos")]
pub(crate) mod profile;

#[cfg(target_os = "macos")]
pub(crate) fn attended_command(
    root: &std::path::Path,
    workspace: &str,
    executable: &str,
) -> String {
    use crate::interface::output::shell_quote;
    crate::workspaces::project::command(
        root,
        &format!(
            "-w {} -- {}",
            shell_quote(workspace),
            shell_quote(executable)
        ),
    )
}
