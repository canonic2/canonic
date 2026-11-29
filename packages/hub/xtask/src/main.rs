//! Hub's development tasks beyond single Cargo commands: installing and
//! signing the binary, then publishing its MCP installation receipt, and
//! regenerating the editor schemas. Run them as `cargo xtask <task>` from
//! packages/hub.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "\
Usage: cargo xtask <task>

Tasks:
  install [--prefix DIR] [--sign-identity ID] [-- CARGO_ARGS...]
      Install hub into DIR/bin, default ~/.local/bin, and publish its MCP
      installation receipt. On macOS it signs with ID, or with an Apple
      Development identity from the login keychain so Keychain grants last
      across rebuilds, or ad hoc (`-`) without one. CARGO_ARGS reach
      cargo install, such as --offline.
  schema
      Regenerate config/hub.schema.json and config/hub.local.schema.json
      from the configuration model.";

/// Test settings Hub's Cargo configuration gives every process Cargo starts;
/// an installed Hub runs with the developer's own environment.
const TEST_ENVIRONMENT: [&str; 4] = [
    "HUB_TEST_USER_DIR",
    "XDG_CONFIG_HOME",
    "GIT_CONFIG_GLOBAL",
    "HUB_GIT",
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("install") => install(&args[1..]),
        Some("schema") if args.len() == 1 => schema(),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => Err(format!("unknown or missing task\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// packages/hub, whichever directory the task was started from.
fn package_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives inside its package")
        .to_path_buf()
}

fn cargo() -> Command {
    let mut command = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command.current_dir(package_root());
    command
}

fn without_test_environment(command: &mut Command) -> &mut Command {
    for name in TEST_ENVIRONMENT {
        command.env_remove(name);
    }
    command
}

fn run(command: &mut Command) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|error| format!("cannot start {command:?}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{command:?} failed with {status}"))
    }
}

/// The first Apple Development identity in the login keychain, if any.
fn development_identity() -> Option<String> {
    let output = Command::new("/usr/bin/security")
        .args(["find-identity", "-v", "-p", "codesigning"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find(|line| line.contains("Apple Development"))
        .and_then(|line| line.split_whitespace().nth(1))
        .map(str::to_owned)
}

fn install(args: &[String]) -> Result<(), String> {
    let mut prefix = None;
    let mut identity = None;
    let mut extra: Vec<OsString> = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--prefix" => {
                prefix = Some(PathBuf::from(
                    args.next().ok_or("--prefix needs a directory")?,
                ));
            }
            "--sign-identity" => {
                identity = Some(
                    args.next()
                        .ok_or("--sign-identity needs an identity")?
                        .clone(),
                );
            }
            "--" => extra.extend(args.by_ref().map(OsString::from)),
            other => return Err(format!("unknown install option {other}\n\n{USAGE}")),
        }
    }
    let prefix = match prefix {
        Some(prefix) => prefix,
        None => PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?).join(".local"),
    };
    run(without_test_environment(&mut cargo())
        .args(["install", "--path", ".", "--bin", "hub"])
        .args(["--target-dir", "target", "--locked", "--force", "--root"])
        .arg(&prefix)
        .args(&extra))?;
    let binary = prefix
        .join("bin")
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    if cfg!(target_os = "macos") {
        let identity = identity
            .or_else(development_identity)
            .unwrap_or_else(|| "-".to_owned());
        run(Command::new("/usr/bin/codesign")
            .args(["--sign", &identity, "--force"])
            .arg(&binary))?;
    }
    run(without_test_environment(&mut Command::new(&binary))
        .arg("__mcp-installation")
        .arg(&binary))
}

fn schema() -> Result<(), String> {
    for (output, local) in [
        ("config/hub.schema.json", false),
        ("config/hub.local.schema.json", true),
    ] {
        let mut command = cargo();
        command.args([
            "run", "--quiet", "--locked", "--bin", "hub", "--", "config", "schema",
        ]);
        if local {
            command.arg("--local");
        }
        let result = command
            .output()
            .map_err(|error| format!("cannot start {command:?}: {error}"))?;
        if !result.status.success() {
            return Err(format!(
                "{command:?} failed with {}: {}",
                result.status,
                String::from_utf8_lossy(&result.stderr)
            ));
        }
        std::fs::write(package_root().join(output), result.stdout)
            .map_err(|error| format!("cannot write {output}: {error}"))?;
    }
    Ok(())
}
