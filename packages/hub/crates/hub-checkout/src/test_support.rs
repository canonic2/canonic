//! Disposable installed-Git fixtures shared with manager-coordination tests.
#![allow(clippy::unwrap_used, reason = "fixture failures abort the owning test")]
use crate::git::{Intent, Receipt, discover, prepare};
use assert_fs::TempDir;
use canonic_hub_foundation::filesystem as storage;
use std::process::Command;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Runs Git in the disposable repository, returning its trimmed output.
///
/// # Panics
/// Panics if Git cannot start, exits unsuccessfully or emits non-UTF-8 output.
#[allow(
    clippy::must_use_candidate,
    reason = "fixture commands commonly run only for their Git effects"
)]
pub fn git(root: &Path, args: &[&str]) -> String {
    run_git(root, args, &[])
}

/// Pause a disposable worktree with tracked edits held in an autostash.
///
/// # Panics
/// Panics if Git fails or the paused worktree still has visible changes.
pub fn pause_rebase(root: &Path) {
    fs::write(root.join("tracked"), "uncommitted work\n").unwrap();
    run_git(
        root,
        &["rebase", "-i", "--autostash", "HEAD"],
        &[("GIT_SEQUENCE_EDITOR", "echo break >")],
    );
    assert_eq!(git(root, &["status", "--porcelain"]), "");
}

fn run_git(root: &Path, args: &[&str], environment: &[(&str, &str)]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .envs(environment.iter().copied())
        .args([
            "-c",
            "user.name=Acme",
            "-c",
            "user.email=dev@example.com",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end_matches('\n')
        .into()
}

pub struct Fixture {
    pub temp: TempDir,
    pub source: PathBuf,
    pub commit: String,
}

impl Fixture {
    /// Creates a committed disposable repository.
    ///
    /// # Panics
    /// Panics if temporary filesystem operations or native Git commands fail.
    #[must_use]
    pub fn new() -> Self {
        Self::with_object_format("sha1")
    }
    /// Creates a committed disposable repository that stores `format` objects.
    ///
    /// # Panics
    /// Panics if temporary filesystem operations or native Git commands fail.
    #[must_use]
    pub fn with_object_format(format: &str) -> Self {
        let temp = TempDir::new().unwrap();
        let source = temp.path().join("acme source");
        fs::create_dir(&source).unwrap();
        let format = format!("--object-format={format}");
        git(&source, &["init", "-b", "main", &format]);
        fs::write(source.join("tracked"), "committed\n").unwrap();
        fs::write(source.join(".gitignore"), ".env\ndeps/\n").unwrap();
        git(&source, &["add", "."]);
        git(&source, &["commit", "-m", "fixture"]);
        let commit = git(&source, &["rev-parse", "HEAD"]);
        Self {
            temp,
            source,
            commit,
        }
    }
    #[must_use]
    pub fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }
    /// Discovers a pinned creation intent for the named fixture checkout.
    ///
    /// # Panics
    /// Panics if discovery rejects the fixture branch or destination.
    #[must_use]
    pub fn intent(&self, name: &str) -> Intent {
        discover(
            &self.source,
            &self.path(name),
            name.replace(' ', "-"),
            true,
            None,
        )
        .unwrap()
    }
    /// Prepares a checkout and returns its native receipt.
    ///
    /// # Panics
    /// Panics if directory creation, identity observation or preparation fails.
    #[must_use]
    pub fn create(&self, name: &str) -> (Intent, Receipt) {
        let intent = self.intent(name);
        fs::create_dir(&intent.destination).unwrap();
        let directory = storage::binding(&intent.destination).unwrap();
        let receipt = prepare(&intent, &directory, false).unwrap();
        (intent, receipt)
    }
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}
