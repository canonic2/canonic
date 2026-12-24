//! Shield's development tasks beyond single Cargo commands: installing the
//! binary, building, signing and publishing releases, and the Node adapter,
//! native-host and history-volume runs that need a fresh build or test
//! settings in their environment. Run them as `cargo xtask <task>` from
//! packages/shield.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

mod archive;
mod linux;
mod local_install;
mod notices;
mod process;
mod publish;
mod release;
mod signing;

use process::run;

type Result<T> = std::result::Result<T, String>;

const BINARY_CRATE: &str = "crates/shield";

const USAGE: &str = "\
Usage: cargo xtask <task>

Tasks:
  {release}
  release-build VERSION TARGET --output DIR
      Build, package and check one release candidate for TARGET on its
      native runner: the archive, its .sha256 and candidate.json in DIR.
  check-notices
      Check that every dependency of every release target has the license
      notices its archive needs, without building Shield.
  {linux}
  {sign}
  install [--company-signed | --unsigned] [--prefix DIR] [-- CARGO_ARGS...]
      Install shield into DIR/bin, default ~/.local/bin. Configured company
      signing is the default; the binary is verified before it is installed.
      Without it, or with --unsigned, macOS builds are signed ad hoc.
      CARGO_ARGS reach cargo install: --profile diagnostic installs a build
      with debug symbols and automatic diagnostic logging.
  adapter-test --file FILE --filter PATTERN
      Build target/debug/shield and run one named Node adapter or SDK test
      against it.
  native-preflight --host copilot-cli|opencode
      Inspect one isolated installed native agent host.
  native-acceptance --host copilot-cli|opencode [--binary PATH] [--filter PATTERN]
      Run the no-cost generated native callbacks on this Mac against a fresh
      debug build, or against the retained executable PATH without compiling.
      Needs loopback, PTY and process-group access.
  history-volume [--count N] [--report DIR] [-- NEXTEST_ARGS...]
      Run the ignored history-volume campaign: 500 calibrates, the default
      500000 measures volume. Reports go to DIR, default labs/history-volume.";

fn usage() -> String {
    // Each section's `\` continuation drops its first line's indent, so the
    // template's placeholder indent stays in place.
    USAGE
        .replace("{release}", publish::USAGE)
        .replace("{linux}", linux::USAGE)
        .replace("{sign}", signing::USAGE)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let result = match args.first().map(String::as_str) {
        Some("release") => Options::parse_with(rest, &["only", "artifacts", "commit"], &[])
            .and_then(|options| publish::main(&options)),
        Some("release-build") => release_build(rest),
        Some("check-notices") => Options::parse(rest, &[])
            .and_then(|_| notices::check(&package_root(), release::TARGETS)),
        Some("linux-release") => Options::parse_with(rest, &["output", "cache"], &["sign"])
            .and_then(|options| linux::main(&options.positional, &options, options.flag("sign"))),
        Some("linux-sign") => Options::parse_with(rest, &["sha256"], &[])
            .and_then(|options| signing::main(&options.positional, &options)),
        Some("install") => install(rest),
        Some("adapter-test") => adapter_test(rest),
        Some("native-preflight") => native_preflight(rest),
        Some("native-acceptance") => native_acceptance(rest),
        Some("history-volume") => history_volume(rest),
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

/// packages/shield, whichever directory the task was started from.
fn package_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives inside its package")
        .to_path_buf()
}

/// The repository checkout that holds packages/shield.
fn workspace_root() -> Result<PathBuf> {
    package_root()
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "Shield lives in packages/shield".into())
}

fn cargo() -> Command {
    let mut command = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command.current_dir(package_root());
    command
}

fn node() -> Command {
    let mut command = Command::new("node");
    command
        .current_dir(package_root())
        .args(["--test", "--test-concurrency=1"]);
    command
}

/// Options of the form `--name value` and `--flag`, positional arguments,
/// plus everything after `--`.
struct Options {
    values: Vec<(String, String)>,
    flags: Vec<String>,
    positional: Vec<String>,
    rest: Vec<OsString>,
}

impl Options {
    /// Only `--name value` options and arguments after `--`.
    fn parse(args: &[String], names: &[&str]) -> Result<Self> {
        let options = Self::parse_with(args, names, &[])?;
        match options.positional.first() {
            Some(argument) => Err(format!("unexpected argument {argument}\n\n{}", usage())),
            None => Ok(options),
        }
    }

    fn parse_with(args: &[String], names: &[&str], flags: &[&str]) -> Result<Self> {
        let mut options = Self {
            values: Vec::new(),
            flags: Vec::new(),
            positional: Vec::new(),
            rest: Vec::new(),
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                options.rest.extend(args.by_ref().map(OsString::from));
            } else if let Some(name) = arg.strip_prefix("--").filter(|name| names.contains(name)) {
                let value = args
                    .next()
                    .ok_or_else(|| format!("--{name} needs a value"))?;
                if value.starts_with('-') {
                    return Err(format!("--{name} needs a value, not the flag {value}"));
                }
                options.values.push((name.to_owned(), value.clone()));
            } else if let Some(flag) = arg.strip_prefix("--").filter(|flag| flags.contains(flag)) {
                options.flags.push(flag.to_owned());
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

    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|flag| flag == name)
    }

    fn require(&self, name: &str) -> Result<&str> {
        self.get(name)
            .ok_or_else(|| format!("--{name} is required\n\n{}", usage()))
    }
}

fn release_build(args: &[String]) -> Result<()> {
    let options = Options::parse_with(args, &["output"], &[])?;
    let [version, target] = &options.positional[..] else {
        return Err(format!(
            "release-build needs VERSION and TARGET\n\n{}",
            usage()
        ));
    };
    let output = std::path::absolute(options.require("output")?)
        .map_err(|error| format!("cannot resolve --output: {error}"))?;
    release::release_build(version, target, &output)
}

fn install(args: &[String]) -> Result<()> {
    let options = Options::parse_with(args, &["prefix"], &["company-signed", "unsigned"])?;
    if let Some(argument) = options.positional.first() {
        return Err(format!("unexpected argument {argument}\n\n{}", usage()));
    }
    let company_signed =
        local_install::company_signed(options.flag("company-signed"), options.flag("unsigned"))?;
    let prefix = match options.get("prefix") {
        Some(prefix) => PathBuf::from(prefix),
        None => std::env::home_dir()
            .ok_or("the account has no home folder")?
            .join(".local"),
    };
    let installed = local_install::install(
        cargo()
            .args(["install", "--path", BINARY_CRATE, "--bin", "shield"])
            .args(["--target-dir", "target", "--locked", "--force"]),
        &prefix,
        &format!("shield{}", std::env::consts::EXE_SUFFIX),
        &options.rest,
        company_signed,
    )?;
    if !company_signed && cfg!(target_os = "macos") {
        run(Command::new("/usr/bin/codesign")
            .args(["--sign", "-", "--force"])
            .arg(&installed))?;
    }
    let installed = installed.canonicalize().map_err(|error| {
        format!(
            "cannot locate installed Shield at {}: {error}",
            installed.display()
        )
    })?;
    run(Command::new(&installed)
        .args(["mcp", "serve", "--publish-installation"])
        .arg(&installed))?;
    Ok(())
}

/// Builds target/debug/shield and returns its absolute path.
fn debug_binary() -> Result<PathBuf> {
    run(cargo().args(["build", "--locked"]))?;
    Ok(package_root().join("target/debug/shield"))
}

fn adapter_test(args: &[String]) -> Result<()> {
    let options = Options::parse(args, &["file", "filter"])?;
    let file = options.require("file")?;
    let filter = options.require("filter")?;
    let binary = debug_binary()?;
    run(node()
        .env("SHIELD_TEST_BINARY", binary)
        .arg(format!("--test-name-pattern={filter}"))
        .arg(file))
}

fn native_host(options: &Options) -> Result<&str> {
    match options.require("host")? {
        host @ ("copilot-cli" | "opencode") => Ok(host),
        other => Err(format!(
            "--host must be copilot-cli or opencode, not {other}"
        )),
    }
}

const NATIVE_TESTS: &str = "adapters/sdk-tests/generated-native.test.mjs";

fn native_preflight(args: &[String]) -> Result<()> {
    let options = Options::parse(args, &["host"])?;
    run(node()
        .env("SHIELD_NATIVE_ACCEPTANCE_HOST", native_host(&options)?)
        .arg("--test-name-pattern=native acceptance preflight")
        .arg(NATIVE_TESTS))
}

fn native_acceptance(args: &[String]) -> Result<()> {
    let options = Options::parse(args, &["host", "binary", "filter"])?;
    let host = native_host(&options)?;
    let binary = match options.get("binary") {
        Some(binary) if Path::new(binary).is_absolute() => PathBuf::from(binary),
        Some(binary) => return Err(format!("--binary must be an absolute path, not {binary}")),
        None => debug_binary()?,
    };
    let filter = options
        .get("filter")
        .unwrap_or("generated native callback acceptance");
    run(node()
        .env("SHIELD_TEST_BINARY", binary)
        .env("SHIELD_NATIVE_ACCEPTANCE_HOST", host)
        .arg(format!("--test-name-pattern={filter}"))
        .arg(NATIVE_TESTS))
}

fn history_volume(args: &[String]) -> Result<()> {
    let options = Options::parse(args, &["count", "report"])?;
    let count = options.get("count").unwrap_or("500000");
    count
        .parse::<u64>()
        .map_err(|_| format!("--count needs a whole number, not {count}"))?;
    let report = options
        .get("report")
        .map_or_else(|| package_root().join("labs/history-volume"), PathBuf::from);
    run(cargo()
        .env("SHIELD_HISTORY_VOLUME_COUNT", count)
        .env("SHIELD_HISTORY_VOLUME_REPORT_DIR", report)
        .args([
            "nextest",
            "run",
            "--locked",
            "--lib",
            "--profile",
            "history-volume",
        ])
        .args(["--run-ignored", "only"])
        .args(&options.rest)
        .arg("history_volume_campaign"))
}
