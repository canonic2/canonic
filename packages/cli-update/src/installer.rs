//! Embed the very same installer and verification code served by the website.
//! Only a stable version crosses the decision pipe. Remote data is never code.
use crate::{Stage, Update, Version};
#[cfg(all(test, unix))]
mod tests;
use anyhow::{Context, Result, bail, ensure};
use canonic_tui_kit::output::sanitize;
use std::{
    io::{BufRead, BufReader, Read, Seek, Write},
    process::{Command, Stdio},
};

const KEY: &str = include_str!("installer/software-release-ml-dsa-65.pub.pem");
const NODE: &str = include_str!("installer/verify.cjs");

fn command(product: &str) -> Command {
    let (template, verifier) = if cfg!(windows) {
        (
            include_str!("installer/install.ps1"),
            include_str!("installer/verify.ps1"),
        )
    } else {
        (
            include_str!("installer/install.sh"),
            include_str!("installer/verify.sh"),
        )
    };
    let verifier = verifier
        .trim_end()
        .replace("@RELEASE_KEY@", KEY.trim_end())
        .replace("@NODE_VERIFIER@", NODE.trim_end());
    let script = template
        .replace("@VERIFY_RELEASE@", &verifier)
        .replace("@UPDATE_MODE@", "1");
    if cfg!(windows) {
        let mut shell = Command::new("powershell.exe");
        shell.env_remove("PSModulePath");
        shell.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("$ProgressPreference = 'SilentlyContinue'\n$product = '{product}'\n{script}"),
        ]);
        shell
    } else {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", &format!("product='{product}'\n{script}")]);
        shell
    }
}

pub(super) fn run(update: &Update) -> Result<Version> {
    let mut installer = command(update.product);
    installer
        .env("CANONIC_UPDATE_EXE", std::env::current_exe()?)
        .env("CANONIC_UPDATE_VERSION", update.current.to_string());
    execute(&mut installer, update)
}

fn execute(command: &mut Command, update: &Update) -> Result<Version> {
    // Keep diagnostics separate from the protocol, including when --json is set.
    let mut errors = tempfile::tempfile()?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.try_clone()?)
        .spawn()
        .context("starting the release installer")?;
    let input = child.stdin.take().context("installer input")?;
    let output = child.stdout.take().context("installer output")?;
    let decision = exchange(update, input, BufReader::new(output));
    let status = child.wait()?;
    if !status.success() {
        errors.rewind()?;
        let mut bytes = Vec::new();
        errors.take(4096).read_to_end(&mut bytes)?;
        let reason = sanitize(&String::from_utf8_lossy(&bytes));
        bail!("release installer failed ({status}) {}", reason.trim());
    }
    decision
}

fn exchange(update: &Update, mut input: impl Write, mut output: impl BufRead) -> Result<Version> {
    let mut line = String::new();
    output.read_line(&mut line)?;
    let version = Version::parse(
        line.trim_end()
            .strip_prefix("release ")
            .context("missing release version")?,
    )?;
    ensure!(
        version.pre.is_empty() && version.build.is_empty(),
        "expected a stable release"
    );
    let install = update.should_install(&version);
    if install {
        update.stage(Stage::Downloading);
        writeln!(input, "install")?;
    } else {
        writeln!(input, "stop")?;
    }
    drop(input);
    let mut installed = false;
    for line in output.split(b'\n') {
        match line?.trim_ascii() {
            b"verifying" => update.stage(Stage::Verifying),
            b"installing" => update.stage(Stage::Installing),
            b"installed" => installed = true,
            _ => {}
        }
    }
    ensure!(
        installed == install,
        "installer did not confirm the requested action"
    );
    Ok(version)
}
