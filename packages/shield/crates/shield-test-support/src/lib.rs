//! Native contexts and owned host fixtures shared by Shield tests.
#![allow(clippy::unwrap_used, reason = "fixture setup fails the calling test")]

mod trace;
use std::{borrow::Cow, path::Path};
pub use trace::trace;

#[must_use]
pub fn absolute(path: &str) -> Cow<'_, str> {
    if cfg!(windows) && path.starts_with('/') && !Path::new(path).is_absolute() {
        Cow::Owned(format!("C:{path}"))
    } else {
        Cow::Borrowed(path)
    }
}

/// Copy an owned fixture without sharing file identities or relaxing private modes.
///
/// # Panics
/// Panics when a fixture entry cannot be copied with its required type and permissions.
pub fn copy_fixture_directory(from: &Path, to: &Path) {
    // Windows keeps privacy in an access list, which new files inherit.
    #[cfg(windows)]
    if shield_native::windows_security::check_private(from).is_ok() {
        shield_native::windows_security::make_private(to)
            .expect("preserve fixture directory privacy");
    }
    for entry in std::fs::read_dir(from).expect("read owned fixture directory") {
        let entry = entry.expect("owned fixture entry");
        let target = to.join(entry.file_name());
        let kind = entry.file_type().expect("owned fixture entry type");
        if kind.is_dir() {
            std::fs::create_dir(&target).expect("create copied fixture directory");
            copy_fixture_directory(&entry.path(), &target);
        } else {
            assert!(kind.is_file(), "fixture copies contain only regular files");
            std::fs::copy(entry.path(), target).expect("copy owned fixture file");
        }
    }
    std::fs::set_permissions(
        to,
        std::fs::metadata(from)
            .expect("source fixture metadata")
            .permissions(),
    )
    .expect("preserve fixture directory permissions");
}

/// Run a home-sensitive test in an owned child without changing process-global
/// environment while other test/runtime threads may be active. The caller
/// returns when false; only the exact child test runs its assertions.
///
/// # Panics
/// Panics if the isolated child could not run the requested test successfully.
#[must_use]
pub fn isolated_home(test: &str) -> bool {
    isolated_home_with(test, false, |_| {
        std::process::Command::new(std::env::current_exe().unwrap())
    })
}

///
/// # Panics
/// Panics when fixture setup fails or the isolated child does not run the requested test successfully.
pub fn isolated_home_with(
    test: &str,
    report_output: bool,
    command: impl FnOnce(&Path) -> std::process::Command,
) -> bool {
    if std::env::var("SHIELD_ISOLATED_HOME_TEST").as_deref() == Ok(test) {
        let home = std::env::var_os("SHIELD_ISOLATED_HOME").expect("owned test home");
        assert_eq!(
            std::env::home_dir().unwrap(),
            std::path::PathBuf::from(home)
        );
        return true;
    }
    let home = assert_fs::TempDir::new().unwrap();
    let name = test.split_once("::").expect("crate-qualified test name").1;
    let mut command = command(home.path());
    command
        .args(["--exact", name, "--nocapture"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("LOCALAPPDATA", home.path())
        .env("APPDATA", home.path())
        .env("SHIELD_ISOLATED_HOME_TEST", test)
        .env("SHIELD_ISOLATED_HOME", home.path());
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
        "isolated fixture did not execute: {name}"
    );
    if report_output {
        print!("{}", String::from_utf8_lossy(&output.stdout));
    }
    false
}

/// A real Git with test-owned configuration and no detached maintenance.
///
/// # Panics
/// Panics on Windows if no Git executable can be found on PATH.
#[must_use]
pub fn git() -> std::process::Command {
    #[cfg(windows)]
    let executable = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .filter(|path| path.is_absolute())
        .filter_map(|path| path.join("git.exe").canonicalize().ok())
        .find(|path| path.is_file())
        .expect("Git for Windows is installed");
    #[cfg(not(windows))]
    let executable = Path::new("/usr/bin/git");
    let mut command = std::process::Command::new(executable);
    command
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"]);
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    command
}

/// Create a real Windows junction without requiring symbolic-link privileges.
///
/// # Errors
/// Returns an error for invalid paths, unavailable system tools, or a failed
/// or timed-out junction creation.
#[cfg(windows)]
pub fn junction(path: &Path, target: &Path) -> std::io::Result<()> {
    use base64::Engine;
    use std::{
        io,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    // PowerShell records a verbatim target as a link to nowhere.
    let quote = |path: &Path| {
        path.to_str()
            .map(|text| text.trim_start_matches(r"\\?\").replace('\'', "''"))
            .ok_or_else(|| io::Error::other("fixture path is not Unicode"))
    };
    let source = format!(
        "$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'; New-Item -ItemType Junction -Path '{}' -Target '{}' | Out-Null",
        quote(path)?,
        quote(target)?
    );
    let encoded = base64::engine::general_purpose::STANDARD.encode(
        source
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    let shell = std::path::PathBuf::from(
        winsafe::GetSystemDirectory().map_err(|error| io::Error::other(error.to_string()))?,
    )
    .join("WindowsPowerShell/v1.0/powershell.exe");
    let mut child = Command::new(shell)
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()?;
    // Starting PowerShell can take longer than 10 seconds under a full test run.
    let deadline = Instant::now() + Duration::from_secs(60);
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(status)) => {
                break Err(io::Error::other(format!(
                    "junction fixture failed: {status}"
                )));
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                break Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "junction fixture deadline",
                ));
            }
            Err(error) => break Err(error),
        }
    };
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
