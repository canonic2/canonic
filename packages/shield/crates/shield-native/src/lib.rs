//! Native executable binding and bounded ownership of checked child processes.
use shield_policy::policy;

#[cfg(target_os = "macos")]
mod binding;
#[cfg(any(target_os = "linux", test))]
mod elf;
#[cfg(target_os = "linux")]
mod linux_binding;
#[cfg(any(target_os = "linux", test))]
mod linux_cache;
#[cfg(any(target_os = "macos", test))]
mod macho;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod process;
#[cfg(target_os = "linux")]
use linux_binding as binding;
#[cfg(windows)]
mod windows_binding;
#[cfg(windows)]
mod windows_git;
#[cfg(any(windows, test))]
mod windows_pe;
#[cfg(windows)]
mod windows_process;
#[cfg(windows)]
use windows_binding as binding;
#[cfg(windows)]
use windows_process as process;

mod git;
#[cfg(not(windows))]
pub use git::EXECUTABLE as GIT_EXECUTABLE;
/// Fixed settings for Git inspection. Windows callers use `NUL` in place of `/dev/null`.
pub const GIT_SETTINGS: [&str; 15] = git::SETTINGS;
#[cfg(windows)]
pub use windows_git::{git_path as windows_git_path, inspection_command as windows_git_command};
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod launch;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub use {
    binding::Binding,
    launch::EffectiveLaunch,
    process::{Outcome, OwnedChild, Signals},
};
#[cfg(windows)]
pub mod windows_console;
#[cfg(windows)]
pub mod windows_security;

#[cfg(not(windows))]
fn supported(request: &crate::policy::Request) -> bool {
    match request.executable.as_str() {
        "/bin/echo" => true,
        "/usr/bin/true" | "/usr/bin/false" => request.arguments.is_empty(),
        "/bin/sleep" => {
            request.arguments.len() == 1
                && request.arguments[0]
                    .parse::<f64>()
                    .is_ok_and(|n| n.is_finite() && (0.0..=86_400.0).contains(&n))
                && request.arguments[0]
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'.')
        }
        git::EXECUTABLE => git::supported(request),
        _ => false,
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unsupported native execution binding")]
    Unsupported,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[error("execution binding changed")]
    Changed,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[error("owned processes did not stop within the cleanup observation window")]
    CleanupIncomplete,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[error("execution interrupted before launch")]
    Interrupted(u8),
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn launch_request(request: &policy::Request) -> policy::Request {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if request.executable == git::EXECUTABLE {
        return git::launch(request);
    }
    #[cfg(windows)]
    if windows_git::application_directory(request).is_some() {
        return git::launch(request);
    }
    request.clone()
}

#[cfg(not(any(windows, target_os = "linux")))]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Resources {
    model: String,
    executable: String,
    sha256: String,
    executable_identity: (u64, u64, u64, i64, i64),
    loader: String,
    loader_sha256: String,
    loader_identity: (u64, u64, u64, i64, i64),
    cwd_identity: (u64, u64),
    library_contract: String,
    environment: String,
    #[serde(default)]
    git: Option<serde_json::Value>,
}

/// Validate the retained platform-specific resource shape before a native recheck.
#[must_use]
pub fn valid_resource(request: &policy::Request, resources: serde_json::Value) -> bool {
    #[cfg(windows)]
    {
        windows_binding::valid(request, resources)
    }
    #[cfg(target_os = "linux")]
    {
        linux_binding::valid(request, resources)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let Ok(resources) = serde_json::from_value::<Resources>(resources) else {
            return false;
        };
        supported(request)
            && (if request.executable == git::EXECUTABLE {
                resources.model == "macos-clt-git-inspection-v1"
                    && resources.git.is_some()
                    && resources.library_contract == "OS Git libraries/shared cache"
                    && resources.environment == "cleared-git-inspection-v1"
            } else {
                resources.model == "macos-readonly-system-leaf-v1"
                    && resources.git.is_none()
                    && resources.library_contract == "OS libSystem/shared cache"
                    && resources.environment == "cleared-lc-all-c"
            })
            && resources.executable == request.executable
            && resources.loader == "/usr/lib/dyld"
            && [&resources.sha256, &resources.loader_sha256]
                .iter()
                .all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            && resources.executable_identity.2 <= 16_777_216
            && resources.loader_identity.2 <= 16_777_216
            && resources.cwd_identity.1 != 0
    }
}
