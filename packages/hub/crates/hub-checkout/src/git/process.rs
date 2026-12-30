//! Bounded, noninteractive installed Git execution without inherited Git overrides.

use super::{Error, Intent, Result};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub struct Git {
    pub(crate) executable: PathBuf,
}

impl Git {
    pub fn installed() -> Result<Self> {
        let name = format!("git{}", std::env::consts::EXE_SUFFIX);
        let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|path| path.join(&name))
            .find(|path| path.is_file())
            .ok_or_else(|| {
                Error::new(
                    "git_unavailable",
                    "installed Git was not found on the manager's PATH",
                )
            })?
            .canonicalize()?;
        Ok(Self { executable })
    }

    #[must_use]
    pub fn for_intent(intent: &Intent) -> Self {
        Self {
            executable: intent.executable.clone(),
        }
    }

    pub fn text(&self, root: &Path, args: &[&str]) -> Result<String> {
        let bytes = self.run(root, args)?;
        String::from_utf8(bytes)
            .map(|s| s.strip_suffix('\n').unwrap_or(&s).to_owned())
            .map_err(|_| Error::new("git_encoding", "Git output is not UTF-8"))
    }

    pub fn run(&self, root: &Path, args: &[&str]) -> Result<Vec<u8>> {
        self.execute(root, args, None, &[], &[])
            .map(|(_, stdout)| stdout)
    }

    /// [`Git::text`] with `input` on standard input.
    pub(crate) fn text_with_input(
        &self,
        root: &Path,
        args: &[&str],
        input: Vec<u8>,
    ) -> Result<String> {
        String::from_utf8(self.run_with_input(root, args, input)?)
            .map(|s| s.strip_suffix('\n').unwrap_or(&s).to_owned())
            .map_err(|_| Error::new("git_encoding", "Git output is not UTF-8"))
    }

    /// [`Git::run`] with `input` on standard input.
    pub(super) fn run_with_input(
        &self,
        root: &Path,
        args: &[&str],
        input: Vec<u8>,
    ) -> Result<Vec<u8>> {
        self.execute(root, args, Some(input), &[], &[])
            .map(|(_, stdout)| stdout)
    }

    /// Batch lookup reports a missing object explicitly, apart from Git errors.
    pub(super) fn object_missing(&self, root: &Path, oid: &str) -> Result<bool> {
        let input = format!("{oid}\n").into_bytes();
        let (_, output) =
            self.execute(root, &["cat-file", "--batch-check"], Some(input), &[], &[])?;
        Ok(output == format!("{oid} missing\n").as_bytes())
    }

    /// Git's quiet ref/config queries use exit 1 for absence. Other failures
    /// must remain errors rather than looking like an absent branch/config.
    pub(crate) fn optional_text(&self, root: &Path, args: &[&str]) -> Result<Option<String>> {
        let (code, bytes) = self.execute(root, args, None, &[1], &[])?;
        if code == 1 {
            return Ok(None);
        }
        String::from_utf8(bytes)
            .map(|text| Some(text.trim_end_matches('\n').to_owned()))
            .map_err(|_| Error::new("git_encoding", "Git output is not UTF-8"))
    }

    /// Transport commands use the user's credential, proxy and URL configuration.
    /// Hooks, automatic maintenance and recursive submodules remain disabled.
    pub(crate) fn network(
        &self,
        root: &Path,
        args: &[&str],
        remaining: Duration,
    ) -> Result<String> {
        use canonic_agent_kit::worktree::fetch::{Failure, retry_once};

        let operation = match args.first() {
            Some(&"fetch") => "fetch",
            Some(&"ls-remote") => "ls-remote",
            _ => {
                return Err(Error::new(
                    "git_failed",
                    "expected a read from a Git remote",
                ));
            }
        };
        let budget = remaining.min(Duration::from_secs(30));
        let started = Instant::now();
        let (_, bytes) = retry_once(|_| {
            let Some(timeout) = budget.checked_sub(started.elapsed()).filter(|left| !left.is_zero()) else {
                return Err((Failure::Other, Error::new("git_timeout", "Git remote deadline elapsed")));
            };
            let mut failure = Failure::Other;
            self.execute_for(
                root, args, None,
                |status, stderr| {
                    if status.success() {
                        return Ok(());
                    }
                    if status.code().is_some() {
                        failure = Failure::git(&String::from_utf8_lossy(stderr));
                    }
                    // The transport can echo credentials, URLs and arbitrary
                    // remote output. Return only a fixed description.
                    let detail = match failure {
                        Failure::Interrupted => "the transfer was interrupted",
                        Failure::Unavailable => "the remote was unreachable or disconnected",
                        Failure::RefChanged => "a reference changed during the transfer",
                        Failure::Other => "check the remote address, access and repository settings",
                    };
                    Err(Error::new("git_failed", format!("Git {operation} failed: {detail}")))
                },
                &[], timeout,
            ).map_err(|error| {
                // Hub publishes tracking refs separately under its own
                // compare-and-swap check. Do not replay a local ref update.
                let kind = if failure == Failure::Interrupted { failure } else { Failure::Other };
                (kind, error)
            })
        }).map_err(|mut error| {
            error.message.push_str("; resolve the remote error, or use --no-fetch to explicitly select available cached refs");
            error
        })?;
        String::from_utf8(bytes).map_err(|_| Error::new("git_encoding", "Git output is not UTF-8"))
    }

    /// Ignore queries legitimately exit 1 when none of the paths are ignored.
    pub fn check_ignore(&self, root: &Path, paths: &[&str]) -> Result<Vec<u8>> {
        let input = paths
            .iter()
            .flat_map(|path| path.bytes().chain([0]))
            .collect();
        self.execute(
            root,
            &["check-ignore", "-z", "--stdin"],
            Some(input),
            &[1],
            &[],
        )
        .map(|(_, stdout)| stdout)
    }

    /// The tree a merge of `theirs` into `ours` would write, or `None` when it
    /// conflicts (exit 1) or this Git has no `merge-tree --write-tree` (usage
    /// exit 129, before Git 2.38). The repository is left unchanged: the
    /// merge's objects go to a temporary object folder that reads the
    /// repository's `objects` folder as an alternate, and are deleted with it.
    /// `settings` are `-c` values set before the command, such as replaced
    /// merge drivers.
    pub(crate) fn merged_tree(
        &self,
        root: &Path,
        objects: &Path,
        settings: &[String],
        ours: &str,
        theirs: &str,
    ) -> Result<Option<String>> {
        let scratch = tempfile::tempdir()?;
        let mut args: Vec<&str> = settings
            .iter()
            .flat_map(|setting| ["-c", setting.as_str()])
            .collect();
        args.extend(["merge-tree", "--write-tree", "--no-messages", ours, theirs]);
        let (code, stdout) = self.execute(
            root,
            &args,
            None,
            &[1, 129],
            &[
                ("GIT_OBJECT_DIRECTORY", scratch.path()),
                ("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects),
            ],
        )?;
        if code != 0 {
            return Ok(None);
        }
        let stdout = String::from_utf8(stdout)
            .map_err(|_| Error::new("git_encoding", "Git output is not UTF-8"))?;
        Ok(stdout.lines().next().map(str::to_owned))
    }

    fn command(&self, root: &Path, args: &[&str], input: bool) -> Command {
        let mut command = Command::new(&self.executable);
        for (key, _) in
            std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("GIT_"))
        {
            command.env_remove(key);
        }
        command
            .current_dir(root)
            .args([
                "--no-pager",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "submodule.recurse=false",
                "-c",
                "worktree.useRelativePaths=false",
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
            ])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(if input { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if matches!(args.first(), Some(&"fetch" | &"ls-remote")) {
            // Native user transport configuration is intentional for these two
            // operations; no checkout/filter, alias or hook is executed by them.
            command
                .env("LC_ALL", "C")
                .env_remove("GIT_CONFIG_GLOBAL")
                .env_remove("GIT_CONFIG_NOSYSTEM");
            if cfg!(any(test, feature = "test-support"))
                || (cfg!(debug_assertions) && std::env::var_os("HUB_TEST_USER_DIR").is_some())
            {
                command
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1");
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command
    }

    /// Runs Git and returns its exit code with standard output. Exit codes in
    /// `accepted` are outcomes, not failures. `environment` sets Git variables
    /// after inherited ones are removed.
    fn execute(
        &self,
        root: &Path,
        args: &[&str],
        input: Option<Vec<u8>>,
        accepted: &[i32],
        environment: &[(&str, &Path)],
    ) -> Result<(i32, Vec<u8>)> {
        self.execute_for(
            root,
            args,
            input,
            |status, stderr| {
                if status.success() || status.code().is_some_and(|code| accepted.contains(&code)) {
                    Ok(())
                } else {
                    Err(exit_error(root, args, status, stderr))
                }
            },
            environment,
            Duration::from_secs(30),
        )
    }

    fn execute_for(
        &self,
        root: &Path,
        args: &[&str],
        input: Option<Vec<u8>>,
        check: impl FnOnce(std::process::ExitStatus, &[u8]) -> Result<()>,
        environment: &[(&str, &Path)],
        timeout: Duration,
    ) -> Result<(i32, Vec<u8>)> {
        let mut command = self.command(root, args, input.is_some());
        command.envs(environment.iter().copied());
        let _traced = canonic_hub_foundation::trace::spawn(command.get_program());
        let mut child = command
            .spawn()
            .map_err(|e| Error::new("git_unavailable", e.to_string()))?;
        let stdout = child.stdout.take().expect("Git stdout pipe");
        let stderr = child.stderr.take().expect("Git stderr pipe");
        let output = std::thread::spawn(move || read(stdout));
        let errors = std::thread::spawn(move || read(stderr));
        let writer = child
            .stdin
            .take()
            .map(|mut pipe| std::thread::spawn(move || pipe.write_all(&input.unwrap_or_default())));
        let deadline = Instant::now() + timeout;
        let mut wait_error = None;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status))
                    if output.is_finished()
                        && errors.is_finished()
                        && writer
                            .as_ref()
                            .is_none_or(std::thread::JoinHandle::is_finished) =>
                {
                    break Some(status);
                }
                Ok(_) => {}
                Err(error) => {
                    wait_error = Some(error);
                }
            }
            if wait_error.is_some() || Instant::now() >= deadline {
                #[cfg(unix)]
                if let Ok(pid) = i32::try_from(child.id()) {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(pid),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
                let _ = child.kill();
                if let Err(error) = child.wait() {
                    wait_error.get_or_insert(error);
                }
                break None;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let stdout = output
            .join()
            .map_err(|_| Error::new("git_io", "Git output reader failed"))??;
        let stderr = errors
            .join()
            .map_err(|_| Error::new("git_io", "Git error reader failed"))??;
        let written = writer
            .map(|writer| {
                writer
                    .join()
                    .map_err(|_| std::io::Error::other("Git input writer failed"))
                    .and_then(|result| result)
            })
            .transpose();
        if let Some(error) = wait_error {
            return Err(error.into());
        }
        if stdout.len() > 4 * 1024 * 1024 || stderr.len() > 4 * 1024 * 1024 {
            return Err(Error::new(
                "git_output_limit",
                "Git output exceeded 4 MiB; evidence retained",
            ));
        }
        match status {
            None => Err(Error::new(
                "git_timeout",
                "Git exceeded its process deadline; inspect before recovery",
            )),
            Some(status) => {
                check(status, &stderr)?;
                written?;
                Ok((status.code().unwrap_or(0), stdout))
            }
        }
    }
}

fn exit_error(
    root: &Path,
    args: &[&str],
    status: std::process::ExitStatus,
    stderr: &[u8],
) -> Error {
    Error::new(
        "git_failed",
        format!(
            "Git exited with {} running {} in {}: {}",
            status
                .code()
                .map_or_else(|| "signal".into(), |code| code.to_string()),
            canonic_hub_foundation::one_line(args.first().copied().unwrap_or("git"), 80),
            root.display(),
            canonic_hub_foundation::one_line(&String::from_utf8_lossy(stderr), 1024)
        ),
    )
}

fn read(mut stream: impl Read) -> std::io::Result<Vec<u8>> {
    let mut saved = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Ok(saved);
        }
        // Drain excess bytes to prevent a pipe deadlock while retaining bounded memory.
        let remaining = (4 * 1024 * 1024 + 1_usize).saturating_sub(saved.len());
        saved.extend_from_slice(&buffer[..count.min(remaining)]);
    }
}

#[cfg(test)]
mod transport;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn workspace_base_transport_fixture_keeps_global_config_isolated() {
        let temporary = tempfile::tempdir().unwrap();
        let executable = temporary.path().join("git-environment-fixture");
        std::fs::write(
            &executable,
            "#!/bin/sh\nprintf '%s' \"$GIT_CONFIG_GLOBAL\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let output = Git { executable }
            .network(temporary.path(), &["ls-remote"], Duration::from_secs(2))
            .unwrap();
        assert_eq!(output, "/dev/null");
    }

    #[test]
    fn workspace_base_transport_deadline_includes_helpers_after_git_exits() {
        let temporary = tempfile::tempdir().unwrap();
        let executable = temporary.path().join("git-helper-fixture");
        std::fs::write(&executable, "#!/bin/sh\n/bin/sleep 120 &\nexit 0\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();
        let error = Git { executable }
            .run(temporary.path(), &["fetch"])
            .unwrap_err();
        assert_eq!(error.code, "git_timeout");
        assert!(
            started.elapsed() < Duration::from_secs(45),
            "pipe-holding transport helper must be terminated and reaped within the process deadline"
        );
    }
}
