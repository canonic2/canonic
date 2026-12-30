//! Receipt-gated construction of a native child command.
use super::model::Executable;
use canonic_hub_foundation::{Error, Result};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use {super::model::Command, std::process::Command as Process};

pub fn executable_receipt(path: &Path) -> Result<Executable> {
    let path: PathBuf = path
        .canonicalize()
        .map_err(|_| Error::new("runtime_executable", "executable does not exist"))?;
    let metadata = std::fs::metadata(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            return Err(Error::new(
                "runtime_executable",
                "executable is not a runnable regular file",
            ));
        }
        Ok(Executable {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        Err(Error::new(
            "runtime_platform",
            "executable identity is unavailable",
        ))
    }
}

#[cfg(unix)]
/// Refuses an executable whose device or inode changed since the plan froze
/// it. Every launch path, PTY terminals included, checks this before starting.
pub fn verify_executable(command: &Command) -> Result<()> {
    let observed = executable_receipt(&command.executable.path)?;
    if observed.device != command.executable.device || observed.inode != command.executable.inode {
        return Err(Error::new(
            "runtime_executable",
            "executable identity changed after planning",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub fn process(command: &Command) -> Result<Process> {
    canonic_hub_foundation::filesystem::verify(&command.cwd)?;
    verify_executable(command)?;
    canonic_hub_foundation::trace::spawned(command.executable.path.as_os_str());
    let mut process = if let Some(sandbox) = &command.sandbox {
        // The helper confines itself, then executes the verified path with the
        // same PID, so the application's birth receipt is unchanged.
        let mut helper = Process::new(std::env::current_exe()?);
        helper
            .arg("sandbox-child")
            .arg("--profile")
            .arg(super::sandbox::profile(sandbox)?)
            .arg("--program")
            .arg(command.program())
            .arg("--")
            .arg(&command.executable.path);
        helper
    } else {
        let mut process = Process::new(&command.executable.path);
        std::os::unix::process::CommandExt::arg0(&mut process, command.program());
        process
    };
    process
        .args(&command.arguments)
        .current_dir(&command.cwd.path)
        .env_clear()
        .envs(&command.environment);
    Ok(process)
}
