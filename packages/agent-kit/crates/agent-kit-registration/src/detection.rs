//! Inspect local CLI candidates without running them. Registration defaults
//! and a single interactive launch are separate choices.
use super::{Context, Options, agents};
use std::path::PathBuf;

mod choice;
pub use choice::{Choice, choose};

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
                && locate(surface.executables, search_path).is_ok()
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
    candidates(name, search_path).any(|path| executable(&path) == Ok(true))
}

/// Why metadata inspection or a host's later compatibility check refused a launch.
/// Values contain no executable path, process output or account information.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// No unambiguous command name was supplied.
    NoCommand,
    /// No entry with the requested name was found on the eligible search path.
    Missing,
    /// A matching name was present but was not a runnable file.
    NotExecutable,
    /// Metadata could not be read, or inspection is unsupported on this platform.
    Unverified,
    /// A host-provided version or protocol check rejected the provider.
    Incompatible,
}

/// A private discovery result. Check compatibility and consent separately.
pub type Probe = Result<PathBuf, Unavailable>;

/// Find the first executable by alias, then by absolute directory. On Windows
/// each directory is checked for native programs and command shims. Does not
/// run, log or authorize the result. Returns the original path through a symlink.
///
/// # Errors
/// Returns a path-free reason if no name resolves. A later successful
/// match wins over a broken, inaccessible or non-executable candidate.
/// Supply bare command names without path separators.
pub fn locate(names: impl IntoIterator<Item = impl AsRef<str>>, search_path: &[PathBuf]) -> Probe {
    let mut reason = Unavailable::NoCommand;
    for alias in names {
        let name = alias.as_ref();
        if name.trim().is_empty()
            || name.contains(['/', '\\', ':'])
            || name.chars().any(char::is_control)
            || matches!(name, "." | "..")
        {
            return Err(Unavailable::NoCommand);
        }
        if reason == Unavailable::NoCommand {
            reason = Unavailable::Missing;
        }
        for path in candidates(name, search_path) {
            match executable(&path) {
                Ok(true) => return Ok(path),
                Ok(false) => reason = Unavailable::NotExecutable,
                Err(Unavailable::Unverified) if reason != Unavailable::NotExecutable => {
                    reason = Unavailable::Unverified;
                }
                Err(_) => {}
            }
        }
    }
    Err(reason)
}

fn candidates<'a>(name: &'a str, search_path: &'a [PathBuf]) -> impl Iterator<Item = PathBuf> + 'a {
    let directories = search_path.iter().filter(|path| path.is_absolute());
    #[cfg(windows)]
    return directories.flat_map(move |directory| windows_candidates(directory, name));
    #[cfg(not(windows))]
    directories.map(move |directory| directory.join(name))
}

fn executable(path: &std::path::Path) -> Result<bool, Unavailable> {
    let metadata = match path.symlink_metadata() {
        Ok(meta) if meta.is_symlink() => match path.metadata() {
            Ok(target) => target,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(Unavailable::Unverified),
        },
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Unavailable::Missing);
        }
        Err(_) => return Err(Unavailable::Unverified),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        Ok(metadata.is_file())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = metadata;
        Err(Unavailable::Unverified)
    }
}

// The supported Windows package types share this order. A PowerShell-only
// script is not a native PATH match.
#[cfg(any(windows, test))]
fn windows_candidates(directory: &std::path::Path, name: &str) -> [PathBuf; 4] {
    ["exe", "com", "cmd", "bat"].map(|ext| directory.join(format!("{name}.{ext}")))
}

#[cfg(test)]
fn windows_on_path(name: &str, search_path: &[PathBuf]) -> bool {
    search_path.iter().any(|directory| {
        directory.is_absolute()
            && windows_candidates(directory, name)
                .iter()
                .any(|path| path.is_file())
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
