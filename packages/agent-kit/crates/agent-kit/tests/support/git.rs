//! Settings inherited by every Git subprocess in these local fixtures.
use std::{path::Path, process::Command};

pub(super) fn command(path: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(path)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", path.join("empty-config"))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "user.name=Acme",
            "-c",
            "user.email=dev@example.com",
            "-c",
            "core.autocrlf=false",
            "-c",
            "http.proxy=",
        ]);
    cmd
}
