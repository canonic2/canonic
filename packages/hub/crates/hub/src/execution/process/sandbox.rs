//! Opt-in write guard: frozen writable roots, the Seatbelt profile and the
//! launch helper that applies it before executing the verified program.
//!
//! The guard never confines itself. It starts `hub sandbox-child`, a fresh
//! single-threaded process that applies the profile and then replaces itself
//! with the planned executable, keeping its PID, birth identity and `argv[0]`.

use super::model::{Sandbox, Writable};
use crate::features::configuration::model::Sandbox as Declared;
#[cfg(unix)]
use crate::features::configuration::model::SandboxMode;
use crate::workspaces::model::{Error, Result};
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
mod seatbelt;
#[cfg(test)]
#[cfg(unix)]
mod tests;

/// Setuid tools that macOS refuses to start inside a profile. They run
/// unconfined: read-only process inspection that package installers call.
#[cfg(unix)]
const UNCONFINED: &[&str] = &["/bin/ps", "/usr/bin/top"];

/// The user's own `/private/var/folders/<xx>/<id>` folder, holding the
/// temporary and cache directories macOS tools use regardless of `TMPDIR`.
/// It is derived from the manager's temporary directory.
fn user_folder() -> Option<PathBuf> {
    let temporary = std::env::temp_dir().canonicalize().ok()?;
    let base = Path::new("/private/var/folders");
    let rest = temporary.strip_prefix(base).ok()?;
    let mut components = rest.components();
    let bucket = components.next()?;
    let id = components.next()?;
    Some(base.join(bucket).join(id))
}

/// Where a command runs, for the writable roots every sandbox includes.
pub(crate) struct Roots<'a> {
    pub(crate) checkout: &'a Path,
    pub(crate) git_entries: &'a [PathBuf],
    /// The workspace data root; only its managed `config`, `data` and `cache`
    /// folders are writable, never Hub's plans, receipts, reports or logs.
    pub(crate) data: &'a Path,
    /// The command's own generation temporary folder.
    pub(crate) tmp: &'a Path,
    pub(crate) home: Option<&'a str>,
}

/// Freezes a declared sandbox into canonical writable roots.
///
/// Every sandbox may write to the checkout, the workspace's managed config, data,
/// cache and temporary paths, the checkout's Git objects and references, and
/// the user's own system temporary folder, besides the declared paths.
pub(crate) fn resolve(
    declared: &Declared,
    roots: &Roots<'_>,
    expand: &impl Fn(&str) -> Result<String>,
) -> Result<Sandbox> {
    if confined() {
        return Err(Error::new(
            "sandbox_unavailable",
            "Hub's manager already runs inside a sandbox, and macOS refuses a nested one; start the manager outside any sandbox",
        ));
    }
    let mut writable = Vec::new();
    for path in [
        roots.checkout.to_path_buf(),
        roots.data.join("config"),
        roots.data.join("data"),
        roots.data.join("cache"),
        roots.tmp.to_path_buf(),
    ] {
        writable.push(Writable {
            path: lenient(&path)?,
            prefix: false,
        });
    }
    writable.extend(git_metadata(roots.checkout, roots.git_entries));
    if let Some(path) = user_folder() {
        writable.push(Writable {
            path,
            prefix: false,
        });
    }
    for entry in &declared.writable {
        writable.push(declared_path(entry, roots.home, expand)?);
    }
    writable.sort();
    writable.dedup();
    Ok(Sandbox {
        mode: declared.mode,
        writable,
    })
}

/// Whether a declared `writable` entry covers `path`, with `~/` resolved
/// against `home`. Entries with `${hub.*}` tokens are skipped, because those
/// paths exist only once a launch is planned.
#[cfg(target_os = "macos")]
pub(crate) fn declares_writable(declared: &Declared, home: &str, path: &Path) -> Result<bool> {
    let path = lenient(path)?;
    let literal = |text: &str| {
        if text.contains("${") {
            Err(Error::new("sandbox_path", "planned path"))
        } else {
            Ok(text.to_owned())
        }
    };
    Ok(declared
        .writable
        .iter()
        .filter_map(|entry| declared_path(entry, Some(home), &literal).ok())
        .any(|writable| {
            if writable.prefix {
                path.to_string_lossy()
                    .starts_with(writable.path.to_string_lossy().as_ref())
            } else {
                path.starts_with(&writable.path)
            }
        }))
}

fn declared_path(
    entry: &str,
    home: Option<&str>,
    expand: &impl Fn(&str) -> Result<String>,
) -> Result<Writable> {
    let (body, prefix) = entry
        .strip_suffix('*')
        .map_or((entry, false), |body| (body, true));
    let expanded = expand(body)?;
    let path = if let Some(rest) = expanded.strip_prefix("~/") {
        let home = home.filter(|home| home.starts_with('/')).ok_or_else(|| {
            Error::new(
                "sandbox_path",
                format!("{entry}: HOME is unavailable for a ~/ path"),
            )
        })?;
        Path::new(home).join(rest)
    } else {
        PathBuf::from(&expanded)
    };
    if !path.is_absolute()
        || path
            .components()
            .any(|component| component == std::path::Component::ParentDir)
    {
        return Err(Error::new(
            "sandbox_path",
            format!("{entry}: writable paths must be absolute without traversal"),
        ));
    }
    let path = if prefix {
        // Keep the partial final name: `~/.claude*` covers `.claude/` and `.claude.json`.
        let name = path.file_name().unwrap_or_default().to_owned();
        lenient(path.parent().unwrap_or(Path::new("/")))?.join(name)
    } else {
        lenient(&path)?
    };
    Ok(Writable { path, prefix })
}

/// Canonicalizes the deepest existing ancestor and keeps the rest, because
/// Seatbelt matches resolved paths (`/private/tmp`, not `/tmp`) and a writable
/// folder a tool creates later may not exist yet.
fn lenient(path: &Path) -> Result<PathBuf> {
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        if let Ok(canonical) = current.canonicalize() {
            return Ok(missing
                .iter()
                .rev()
                .fold(canonical, |path: PathBuf, name| path.join(name)));
        }
        let name = current
            .file_name()
            .ok_or_else(|| Error::new("sandbox_path", "writable path has no existing ancestor"))?;
        missing.push(name.to_owned());
        current = current
            .parent()
            .ok_or_else(|| Error::new("sandbox_path", "writable path has no existing ancestor"))?;
    }
}

/// The shared repository paths a linked worktree writes when it commits,
/// fetches or moves references. `config` and `hooks` stay read-only, so a
/// confined program cannot plant code that later runs in another checkout.
const COMMON_WRITABLE: &[&str] = &["objects", "refs", "logs"];

/// Git metadata outside the checkout that its linked worktrees write: each
/// worktree's own administration directory, and in the shared repository only
/// objects, references, reflogs and `packed-refs`. Covers the checkout's own
/// `.git` file and the provider's public Git navigation entries.
fn git_metadata(checkout: &Path, provider_entries: &[PathBuf]) -> Vec<Writable> {
    let mut entries = vec![checkout.to_path_buf()];
    entries.extend(provider_entries.iter().cloned());
    let mut found = Vec::new();
    for entry in entries {
        let Ok(text) = std::fs::read_to_string(entry.join(".git")) else {
            // A `.git` directory inside the checkout is already writable.
            continue;
        };
        let Some(gitdir) = text.trim().strip_prefix("gitdir:") else {
            continue;
        };
        let Ok(gitdir) = entry.join(gitdir.trim()).canonicalize() else {
            continue;
        };
        let common = std::fs::read_to_string(gitdir.join("commondir"))
            .ok()
            .and_then(|common| gitdir.join(common.trim()).canonicalize().ok());
        found.push(Writable {
            path: gitdir.clone(),
            prefix: false,
        });
        // Without `commondir` the gitdir is the checkout's whole repository.
        if let Some(common) = common
            && common != gitdir
        {
            for name in COMMON_WRITABLE {
                found.push(Writable {
                    path: common.join(name),
                    prefix: false,
                });
            }
            // `packed-refs` and its `packed-refs.lock`.
            found.push(Writable {
                path: common.join("packed-refs"),
                prefix: true,
            });
        }
    }
    found
}

/// The Seatbelt profile for a frozen sandbox. Later rules win, so the denial of
/// every write comes first and the allowed roots follow.
#[cfg(unix)]
pub(crate) fn profile(sandbox: &Sandbox) -> String {
    use std::fmt::Write;
    let SandboxMode::WriteGuard = sandbox.mode;
    let mut text = String::from(
        "(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write*\n  (subpath \"/dev\")",
    );
    for writable in &sandbox.writable {
        let path = writable.path.to_string_lossy();
        if writable.prefix {
            let _ = write!(text, "\n  (regex #\"^{}\")", regex(&path));
        } else {
            let _ = write!(text, "\n  (subpath {})", quote(&path));
        }
    }
    text.push_str(")\n");
    for program in UNCONFINED {
        let _ = writeln!(
            text,
            "(allow process-exec (literal {}) (with no-sandbox))",
            quote(program)
        );
    }
    text
}

#[cfg(unix)]
fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(unix)]
fn regex(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if "\\.+*?()|[]{}^$\"".contains(character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// Whether this process already runs inside a sandbox, where macOS refuses another.
pub(crate) fn confined() -> bool {
    #[cfg(target_os = "macos")]
    return seatbelt::confined();
    #[cfg(not(target_os = "macos"))]
    false
}

/// Applies `profile` to this process, then executes `command` with `program`
/// as `argv[0]`. Returns only on failure.
#[cfg(unix)]
pub(crate) fn child(profile: &str, program: Option<&str>, command: &[String]) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let (path, arguments) = command
        .split_first()
        .ok_or_else(|| Error::new("sandbox_child", "a command is required"))?;
    apply(profile)?;
    let error = std::process::Command::new(path)
        .arg0(program.unwrap_or(path))
        .args(arguments)
        .exec();
    Err(Error::new("sandbox_child", format!("exec failed: {error}")))
}

#[cfg(not(unix))]
pub(crate) fn child(_profile: &str, _program: Option<&str>, _command: &[String]) -> Result<()> {
    apply("")
}

/// Confines this process and every descendant it starts.
pub(crate) fn apply(profile: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    return seatbelt::apply(profile)
        .map_err(|reason| Error::new("sandbox_unavailable", format!("sandbox_init: {reason}")));
    #[cfg(not(target_os = "macos"))]
    {
        let _ = profile;
        Err(Error::new("runtime_platform", "sandboxes require macOS"))
    }
}
