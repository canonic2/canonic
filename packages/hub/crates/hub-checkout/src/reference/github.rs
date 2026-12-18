//! Bounded GitHub metadata lookup and exact PR object acquisition.
use super::{Git, Path, Result, invalid};
use crate::git;
use std::{
    io::{Read, Seek},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(super) fn read(
    root: &Path,
    repository: &str,
    number: u64,
    pull: bool,
) -> Result<serde_json::Value> {
    let endpoint = format!(
        "repos/{repository}/{}/{number}",
        if pull { "pulls" } else { "issues" }
    );
    let output = tempfile::tempfile()?;
    let errors = tempfile::tempfile()?;
    let mut command = Command::new(if cfg!(windows) { "gh.exe" } else { "gh" });
    command
        .current_dir(root)
        .args(["api", "--hostname", "github.com", &endpoint])
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_PAGER", "cat")
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(errors.try_clone()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let _trace = canonic_hub_foundation::trace::spawn(command.get_program());
    let mut child = command.spawn().map_err(|_| {
        invalid("install and authenticate gh to resolve GitHub workspace references")
    })?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline
            || output.metadata()?.len() > 1024 * 1024
            || errors.metadata()?.len() > 1024 * 1024
        {
            #[cfg(unix)]
            if let Ok(pid) = i32::try_from(child.id()) {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(pid),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(invalid(
                "GitHub reference lookup exceeded its 30-second or 1 MiB limit",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if !status.success() {
        return Err(invalid(
            "GitHub reference lookup failed; check gh authentication and repository access",
        ));
    }
    if output.metadata()?.len() > 1024 * 1024 {
        return Err(invalid("GitHub reference response exceeded 1 MiB"));
    }
    let mut output = output;
    output.rewind()?;
    let mut bytes = Vec::new();
    output.read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes)
        .map_err(|_| invalid("GitHub reference lookup returned invalid JSON"))
}

pub(super) fn fetch_pull(
    git: &Git,
    entry: &Path,
    remote: &str,
    number: u64,
    oid: &str,
    no_fetch: bool,
) -> Result<()> {
    if !no_fetch {
        let reference = format!("refs/pull/{number}/head");
        let advertised = git.network(
            entry,
            &["ls-remote", "--refs", "--", remote, &reference],
            Duration::from_secs(30),
        )?;
        if !advertised
            .lines()
            .any(|line| line == format!("{oid}\t{reference}"))
        {
            return Err(invalid(
                "PR head changed during lookup; retry with its current metadata",
            ));
        }
        git.network(
            entry,
            &[
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-recurse-submodules",
                "--",
                remote,
                &reference,
            ],
            Duration::from_secs(30),
        )?;
    }
    let pinned = git::base::pin(git, entry, oid)
        .map_err(|_| invalid("PR commit is unavailable; retry without --no-fetch"))?;
    if pinned != oid {
        return Err(invalid("PR head did not resolve to its selected commit"));
    }
    Ok(())
}
