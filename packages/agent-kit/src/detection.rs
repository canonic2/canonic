//! Local CLI discovery for catalog-driven MCP setup defaults, without execution.
use super::{Context, Options, agents};
use std::path::PathBuf;

/// Read the process `PATH` entries without executing any candidate.
#[must_use]
pub fn search_path() -> Vec<PathBuf> {
    std::env::var_os("PATH").map_or_default(|value| std::env::split_paths(&value).collect())
}

/// Explicit selections and removal never infer intent from installed CLIs.
pub(super) fn defaults(context: &Context, options: &Options) -> Vec<String> {
    defaults_on_path(context, options, &search_path())
}

/// Resolve install-picker defaults from an explicit PATH snapshot without execution.
/// Explicit agents remain authoritative and removal receives no inferred marks.
#[must_use]
pub fn defaults_on_path(
    context: &Context,
    options: &Options,
    search_path: &[PathBuf],
) -> Vec<String> {
    if options.remove || !options.agents.is_empty() {
        return options.agents.clone();
    }
    // In a Hub project, Hub publishes to each developer's agents.
    if let Some(host) = agents::CONFIG_HOSTS
        .iter()
        .find(|host| agents::definition_path(host, context, options.scope, false).is_ok())
    {
        return vec![host.id.to_owned()];
    }
    agents::SURFACES
        .iter()
        .filter(|surface| {
            surface.auto_discoverable(options.scope)
                && surface
                    .executables
                    .iter()
                    .any(|name| on_path(name, search_path))
                && agents::destination(context, surface.id, options.scope).is_ok()
        })
        .map(|surface| surface.id.to_owned())
        .collect()
}

/// Check native executable candidates on an explicit `PATH` snapshot without executing them.
///
/// Relative entries are ignored on every platform. On Unix, candidates must be regular
/// executable files (following symlinks). On Windows, candidates match standard executable
/// and command-shim extensions (`.exe`, `.com`, `.cmd`, `.bat`), excluding PowerShell-only
/// scripts and directories.
#[must_use]
pub fn on_path(name: &str, search_path: &[PathBuf]) -> bool {
    #[cfg(windows)]
    return windows_on_path(name, search_path);
    #[cfg(not(windows))]
    search_path.iter().any(|directory| {
        if !directory.is_absolute() {
            return false;
        }
        let path = directory.join(name);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            path.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            false
        }
    })
}

// Windows agent installers provide either an executable or an npm command shim.
// PowerShell scripts alone are not ordinary executable PATH candidates.
#[cfg(any(windows, test))]
fn windows_on_path(name: &str, search_path: &[PathBuf]) -> bool {
    search_path.iter().any(|directory| {
        directory.is_absolute()
            && ["exe", "com", "cmd", "bat"]
                .iter()
                .any(|extension| directory.join(format!("{name}.{extension}")).is_file())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_path_detection_matches_executables_and_command_shims_only() {
        let root = tempfile::tempdir().expect("temp dir");
        let paths = vec![root.path().to_owned()];
        assert!(!windows_on_path("claude", &paths));
        std::fs::write(root.path().join("claude.exe"), "fixture").expect("write exe");
        std::fs::write(root.path().join("codex.cmd"), "fixture").expect("write cmd");
        std::fs::write(root.path().join("gemini.bat"), "fixture").expect("write bat");
        std::fs::write(root.path().join("kimi.com"), "fixture").expect("write com");
        std::fs::create_dir(root.path().join("dirtool.exe")).expect("mkdir");
        std::fs::write(root.path().join("psonly.ps1"), "fixture").expect("write ps1");

        assert!(windows_on_path("claude", &paths));
        assert!(windows_on_path("codex", &paths));
        assert!(windows_on_path("gemini", &paths));
        assert!(windows_on_path("kimi", &paths));
        assert!(!windows_on_path("dirtool", &paths));
        assert!(!windows_on_path("psonly", &paths));
        assert!(!windows_on_path("claude", &[PathBuf::from(".")]));
        assert!(!windows_on_path("claude", &[]));
    }
}
