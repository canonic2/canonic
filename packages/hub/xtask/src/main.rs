//! Hub's development tasks beyond single Cargo commands: installing and
//! signing the binary, then publishing its MCP installation receipt,
//! regenerating the editor schemas, and building, signing and publishing
//! releases. Run them as `cargo xtask <task>` from packages/hub.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

mod archive;
mod candidate;
mod linux;
mod local_install;
mod notices;
mod process;
mod publish;
mod signing;

type Result<T> = std::result::Result<T, String>;

const USAGE: &str = "\
Usage: cargo xtask <task>

Tasks:
  {release}
  release-build VERSION TARGET --output DIR
      Build, package and check one release candidate for TARGET: the
      archive, its .sha256 and candidate.json in DIR. A GNU/Linux candidate
      builds in the shared container of tools/docker/linux-release on a
      runner of its architecture and adds the verifier's .linux.json.
  {sign}
  install [--company-signed | --unsigned] [--sign-identity ID] [--prefix DIR] [-- CARGO_ARGS...]
      Install hub into DIR/bin, default ~/.local/bin, and publish its MCP
      installation receipt. Configured company signing is the default; the
      binary is verified before it is installed. Without it, or with
      --unsigned, macOS builds are signed with ID, or with an Apple
      Development identity from the login keychain so Keychain grants last
      across rebuilds, or ad hoc (`-`) without one. CARGO_ARGS reach
      cargo install, such as --offline.
  schema
      Regenerate config/hub.schema.json and config/hub.local.schema.json
      from the configuration model.";

/// Test settings Hub's Cargo configuration gives every process Cargo starts. An
/// installed Hub runs without them: Cargo has already replaced the developer's
/// own values, so each falls back to its default.
const TEST_ENVIRONMENT: [&str; 9] = [
    "HUB_TEST_USER_DIR",
    "TMPDIR",
    "_HUB_SESSION_OWNER",
    "HUB_WORKSPACE_ID",
    "HUB_EXECUTION_ID",
    "HUB_COMMAND_ID",
    "XDG_CONFIG_HOME",
    "GIT_CONFIG_GLOBAL",
    "HUB_GIT",
];

fn usage() -> String {
    USAGE
        .replace("  {release}", publish::USAGE)
        .replace("  {sign}", signing::USAGE)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let result = match args.first().map(String::as_str) {
        Some("release") => Options::parse(rest, &["only", "artifacts", "commit"])
            .and_then(|options| publish::main(&options)),
        Some("release-build") => release_build(rest),
        Some("linux-sign") => Options::parse(rest, &["sha256"])
            .and_then(|options| signing::main(&options.positional, &options)),
        Some("install") => install(rest),
        Some("schema") if args.len() == 1 => schema(),
        Some("-h" | "--help") => {
            println!("{}", usage());
            return ExitCode::SUCCESS;
        }
        _ => Err(format!("unknown or missing task\n\n{}", usage())),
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

/// The repository checkout that holds packages/hub.
fn workspace_root() -> Result<PathBuf> {
    package_root()
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "Hub lives in packages/hub".into())
}

/// Options of the form `--name value`, and positional arguments.
struct Options {
    values: Vec<(String, String)>,
    positional: Vec<String>,
}

impl Options {
    fn parse(args: &[String], names: &[&str]) -> Result<Self> {
        let mut options = Self {
            values: Vec::new(),
            positional: Vec::new(),
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if let Some(name) = arg.strip_prefix("--").filter(|name| names.contains(name)) {
                let value = args
                    .next()
                    .filter(|value| !value.starts_with('-'))
                    .ok_or_else(|| format!("--{name} needs a value"))?;
                options.values.push((name.to_owned(), value.clone()));
            } else if arg.starts_with('-') {
                return Err(format!("unknown option {arg}\n\n{}", usage()));
            } else {
                options.positional.push(arg.clone());
            }
        }
        Ok(options)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn release_build(args: &[String]) -> Result<()> {
    let options = Options::parse(args, &["output"])?;
    let [version, target] = &options.positional[..] else {
        return Err(format!(
            "release-build needs VERSION and TARGET\n\n{}",
            usage()
        ));
    };
    let output = options
        .get("output")
        .ok_or_else(|| format!("--output is required\n\n{}", usage()))?;
    let output =
        std::path::absolute(output).map_err(|error| format!("cannot resolve --output: {error}"))?;
    candidate::release_build(version, target, &output)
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

fn run(command: &mut Command) -> Result<()> {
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

fn install(args: &[String]) -> Result<()> {
    let mut prefix = None;
    let mut identity = None;
    let mut company_signed = false;
    let mut unsigned = false;
    let mut extra: Vec<OsString> = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--company-signed" => company_signed = true,
            "--unsigned" => unsigned = true,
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
        None => std::env::home_dir()
            .ok_or("the account has no home folder")?
            .join(".local"),
    };
    if company_signed && identity.is_some() {
        return Err("Use CANONIC_MACOS_SIGNING_IDENTITY with --company-signed".into());
    }
    // --sign-identity is an explicit choice of another signer.
    let company_signed =
        local_install::company_signed(company_signed, unsigned || identity.is_some())?;
    let binary = local_install::install(
        without_test_environment(&mut cargo())
            .args(["install", "--path", "crates/hub", "--bin", "hub"])
            .args(["--target-dir", "target", "--locked", "--force"]),
        &prefix,
        &format!("hub{}", std::env::consts::EXE_SUFFIX),
        &extra,
        company_signed,
    )?;
    if !company_signed && cfg!(target_os = "macos") {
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

fn schema() -> Result<()> {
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
