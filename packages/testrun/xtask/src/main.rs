//! Testrun's development tasks for local installation, installed acceptance,
//! and building, signing and publishing releases.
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
      Build, package and check one release candidate for TARGET on its
      native runner: the archive, its .sha256 and candidate.json in DIR. It
      uses ANDROID_HOME when it has Platform 36 and Build Tools 36.0.0, or
      installs them. A GNU/Linux candidate builds in the shared container of
      tools/docker/linux-release and adds the verifier's .linux.json.
  {sign}
  install [--company-signed | --unsigned] [--prefix DIR] [-- CARGO_ARGS...]
      Install testrun into DIR/bin, default ~/.local/bin, and the iOS runner
      sources, license and notices into DIR/share/testrun. Configured company
      signing is the default; the binary is verified before it is installed.
      Without it, or with --unsigned, macOS builds are signed ad hoc.
      CARGO_ARGS reach cargo install, such as --offline.
  stage-release BINARY PREFIX
      Copy a built executable and its resources into a new package directory.
  browser-session-checkpoint --installed PATH --cache DIR
      Run the installed 5.5 session checkpoint with synthetic local fixtures.
  browser-feature-checkpoint --installed PATH --cache DIR
      Run the installed 5.6 feature checkpoint with synthetic local fixtures.";

/// Notices installed under share/testrun/browser, by source in the package.
const NOTICES: [(&str, &str); 7] = [
    (
        "third-party/browser/upstream-notices/LICENSE",
        "PLAYWRIGHT-LICENSE",
    ),
    (
        "third-party/browser/upstream-notices/NOTICE",
        "PLAYWRIGHT-NOTICE",
    ),
    ("third-party/browser/cdp-notices/LICENSE", "CDP-LICENSE"),
    (
        "third-party/browser/developer-tool-notices/LICENSE",
        "DEVELOPER-TOOL-LICENSE",
    ),
    ("third-party/browser/react-notices/LICENSE", "REACT-LICENSE"),
    ("third-party/browser/mime-notices/LICENSE", "MIME-LICENSE"),
    (
        "third-party/browser/ecmascript-notices/LICENSE",
        "ECMASCRIPT-LICENSE",
    ),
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
        Some("stage-release") => stage_release(rest),
        Some("browser-session-checkpoint") => {
            browser_checkpoint(rest, "installed_browser_session_checkpoint")
        }
        Some("browser-feature-checkpoint") => {
            browser_checkpoint(rest, "installed_browser_feature_checkpoint")
        }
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

/// packages/testrun, whichever directory the task was started from.
fn package_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives inside its package")
        .to_path_buf()
}

/// The repository checkout that holds packages/testrun.
fn workspace_root() -> Result<PathBuf> {
    package_root()
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "Testrun lives in packages/testrun".into())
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

fn browser_checkpoint(args: &[String], filter: &str) -> Result<()> {
    if !cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        return Err("Installed browser checkpoints require an Intel macOS host".into());
    }
    let [installed_flag, installed, cache_flag, cache] = args else {
        return Err(usage());
    };
    if installed_flag != "--installed" || cache_flag != "--cache" {
        return Err(usage());
    }
    let installed = Path::new(installed);
    let cache = Path::new(cache);
    if !installed.is_absolute() || !installed.is_file() {
        return Err("Select an absolute installed Testrun binary".into());
    }
    if !cache.is_absolute() || !cache.is_dir() {
        return Err("Select an absolute private managed browser cache".into());
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    run(Command::new(cargo)
        .current_dir(package_root())
        .env("TESTRUN_TEST_INSTALLED_BINARY", installed)
        .env("TESTRUN_BROWSER_ROOT", cache)
        .args([
            "test",
            "--locked",
            "--offline",
            "--features",
            "acceptance-browser-public",
            "--test",
            "integration",
            filter,
            "--",
            "--test-threads=1",
            "--nocapture",
        ]))
}

fn copy_file(from: &Path, to: &Path) -> Result<()> {
    std::fs::copy(from, to).map(drop).map_err(|error| {
        format!(
            "cannot copy {} to {}: {error}",
            from.display(),
            to.display()
        )
    })
}

/// Copies a directory tree, preserving file permissions.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)
        .map_err(|error| format!("cannot create {}: {error}", to.display()))?;
    let entries = std::fs::read_dir(from)
        .map_err(|error| format!("cannot read {}: {error}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read {}: {error}", from.display()))?;
        let kind = entry
            .file_type()
            .map_err(|error| format!("cannot inspect {}: {error}", entry.path().display()))?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            copy_file(&entry.path(), &target)?;
        } else {
            return Err(format!(
                "{} is neither a file nor a folder",
                entry.path().display()
            ));
        }
    }
    Ok(())
}

fn install(args: &[String]) -> Result<()> {
    let mut prefix = None;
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
            "--" => extra.extend(args.by_ref().map(OsString::from)),
            other => return Err(format!("unknown install option {other}\n\n{}", usage())),
        }
    }
    let company_signed = local_install::company_signed(company_signed, unsigned)?;
    let prefix = match prefix {
        Some(prefix) => prefix,
        None => std::env::home_dir()
            .ok_or("the account has no home folder")?
            .join(".local"),
    };
    let root = package_root();
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let target = std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into());
    let installed = local_install::install(
        Command::new(cargo)
            .current_dir(&root)
            .args(["install", "--path", "crates/testrun", "--bin", "testrun"])
            .arg("--target-dir")
            .arg(target)
            .args(["--locked", "--force"]),
        &prefix,
        &format!("testrun{}", std::env::consts::EXE_SUFFIX),
        &extra,
        company_signed,
    )?;
    if !company_signed && cfg!(target_os = "macos") {
        run(Command::new("/usr/bin/codesign")
            .args(["--sign", "-", "--force"])
            .arg(&installed))?;
    }
    let runner = prefix.join("share/testrun/runner/ios");
    if runner.exists() {
        std::fs::remove_dir_all(&runner)
            .map_err(|error| format!("cannot replace {}: {error}", runner.display()))?;
    }
    install_resources(&root, &prefix)?;
    if cfg!(target_os = "macos") {
        run(Command::new(installed).arg("managed-publish"))?;
    }
    Ok(())
}

fn stage_release(args: &[String]) -> Result<()> {
    let [binary, prefix] = args else {
        return Err(usage());
    };
    let name = format!("testrun{}", std::env::consts::EXE_SUFFIX);
    stage_package(Path::new(binary), Path::new(prefix), &name)
}

/// Copies a built executable into the new PREFIX/bin as `name`, and its
/// runner sources, license and notices into PREFIX/share/testrun.
fn stage_package(binary: &Path, prefix: &Path, name: &str) -> Result<()> {
    let bin = prefix.join("bin");
    std::fs::create_dir(prefix)
        .and_then(|()| std::fs::create_dir(&bin))
        .map_err(|error| {
            format!(
                "cannot create release directory {}: {error}",
                prefix.display()
            )
        })?;
    copy_file(binary, &bin.join(name))?;
    install_resources(&package_root(), prefix)
}

fn install_resources(root: &Path, prefix: &Path) -> Result<()> {
    let share = prefix.join("share/testrun");
    copy_tree(
        &root.join("../driver-kit/crates/driver-kit-ios/runner/ios"),
        &share.join("runner/ios"),
    )?;
    copy_file(&root.join("LICENSE"), &share.join("LICENSE"))?;
    let notices = share.join("browser");
    std::fs::create_dir_all(&notices)
        .map_err(|error| format!("cannot create {}: {error}", notices.display()))?;
    for (source, name) in NOTICES {
        copy_file(&root.join(source), &notices.join(name))?;
    }
    Ok(())
}
