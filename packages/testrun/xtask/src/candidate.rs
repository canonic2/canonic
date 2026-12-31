//! `cargo xtask release-build VERSION TARGET --output DIR`: build, package
//! and check one Testrun release candidate on its native runner. GNU/Linux
//! candidates build in the shared builder container (see `linux`), where
//! this task runs again to build natively.
//!
//! DIR receives the archive, its `.sha256`, `candidate.json` and, on Linux,
//! the verifier's `.linux.json` record.
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use crate::archive::{self, digest, lower_hex};
use crate::process::{output, run_with_input, run_within};
use crate::{Result, linux, notices, package_root, publish, stage_package, workspace_root};

pub const TARGETS: &[&str] = &[
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
];

/// Android command-line tools from developer.android.com/studio, by host kind.
const ANDROID_TOOLS: &[(&str, &str)] = &[
    (
        "linux",
        "4e4c464f145a7512b57d088ac6c278c03c9eea610886b35a5e0804e74eedf583",
    ),
    (
        "mac_arm64",
        "835b62a26162b229b441d1f6d4680383815a270809eb33522c0d480fa5002c4e",
    ),
    (
        "mac_x86_64",
        "c5a6378ab5cf7e0d5701921405115befff13e9ff7417fb588389338f8bd050f3",
    ),
    (
        "win",
        "90ae805d20434428bffcb699c290860f19bb5f66a67e6b330067e3de801fb04a",
    ),
];

pub fn archive_name(version: &str, target: &str) -> String {
    let suffix = if target.ends_with("-msvc") {
        ".zip"
    } else {
        ".tar.gz"
    };
    format!("testrun-{version}-{target}{suffix}")
}

pub fn write_json(path: &Path, value: &Value) -> Result<()> {
    let text = serde_json::to_string_pretty(value).expect("JSON values serialize");
    fs::write(path, format!("{text}\n"))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

pub fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".into())
}

/// The commit being built: the release workflow's `RELEASE_COMMIT`, which
/// can be older than the main tip in Actions' `GITHUB_SHA`; then
/// `GITHUB_SHA`, which the builder container receives; or else the
/// checkout's `HEAD`.
fn commit() -> Result<String> {
    let configured = ["RELEASE_COMMIT", "GITHUB_SHA"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
    let commit = match configured {
        Some(commit) => commit,
        None => output(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(package_root()),
        )?,
    };
    if lower_hex(&commit, 40) {
        Ok(commit)
    } else {
        Err("Expected a full commit SHA in GITHUB_SHA or a Git checkout".into())
    }
}

/// `cargo xtask release-build VERSION TARGET --output DIR`.
pub fn release_build(version: &str, target: &str, out: &Path) -> Result<()> {
    if !TARGETS.contains(&target) {
        return Err(format!(
            "unsupported release target {target}; expected one of {}",
            TARGETS.join(", ")
        ));
    }
    let commit = commit()?;
    publish::prepared_release(&package_root(), version)?;
    if out.exists() {
        return Err(format!("Release output already exists: {}", out.display()));
    }
    let parent = out.parent().ok_or("the output needs a parent folder")?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    let work = tempfile::Builder::new()
        .prefix("testrun-release-")
        .tempdir_in(parent)
        .map_err(|error| format!("cannot create a work folder: {error}"))?;
    let sdk = android_sdk(target, work.path())?;
    let in_builder = std::env::var_os("CANONIC_LINUX_BUILDER_IMAGE").is_some();
    if target.ends_with("-linux-gnu") && !in_builder {
        return linux::release_build(version, target, &commit, &sdk, out);
    }
    native(version, target, &commit, &sdk, work.path(), out)
}

/// The Android SDK with Platform 36 and Build Tools 36.0.0: `ANDROID_HOME`
/// or `ANDROID_SDK_ROOT` when complete, or else one installed under `work`
/// from the checksum-pinned command-line tools.
fn android_sdk(target: &str, work: &Path) -> Result<PathBuf> {
    let windows = target.ends_with("-msvc");
    let mut required = vec![
        "platforms/android-36/android.jar",
        "build-tools/36.0.0/lib/d8.jar",
    ];
    if !windows {
        required.push("build-tools/36.0.0/d8");
    }
    let complete = |sdk: &Path| required.iter().all(|member| sdk.join(member).is_file());
    let configured = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()));
    if let Some(sdk) = configured.map(PathBuf::from).filter(|sdk| complete(sdk)) {
        return configured_sdk(&sdk);
    }
    let kind = tools_kind(target);
    let expected = ANDROID_TOOLS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, sha256)| *sha256)
        .expect("every target has Android tools");
    let tools = work.join("android-tools.zip");
    let url = format!(
        "https://dl.google.com/android/repository/commandlinetools-{kind}-15859902_latest.zip"
    );
    // A damaged download fails the digest, so it is retried with the transfer.
    retried("Downloading the Android command-line tools", || {
        download(&url, &tools)?;
        if digest(&tools)? == expected {
            Ok(())
        } else {
            Err("Android command-line tools failed SHA-256 verification".into())
        }
    })?;
    let extracted = work.join("android-tools");
    archive::unpack(&tools, &extracted, true)?;
    let manager = extracted.join("cmdline-tools/bin").join(if windows {
        "sdkmanager.bat"
    } else {
        "sdkmanager"
    });
    // The archive may not record Unix modes, so make the launcher executable.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&manager, fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("cannot make sdkmanager executable: {error}"))?;
    }
    let sdk = work.join("android-sdk");
    retried(
        "Installing Android SDK Platform 36 and Build Tools 36.0.0",
        || install_sdk_packages(&manager, &sdk),
    )?;
    if complete(&sdk) {
        Ok(sdk)
    } else {
        Err("Android SDK Platform 36 or Build Tools 36.0.0 is missing".into())
    }
}

/// Installs Platform 36 and Build Tools 36.0.0 into `sdk`. sdkmanager resumes
/// partial downloads, so a damaged one from an earlier attempt is dropped first.
fn install_sdk_packages(manager: &Path, sdk: &Path) -> Result<()> {
    for partial in [".temp", ".downloadIntermediates"] {
        if let Err(error) = fs::remove_dir_all(sdk.join(partial))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!(
                "cannot clear sdkmanager's {partial} folder: {error}"
            ));
        }
    }
    run_with_input(
        Command::new(manager)
            .arg(format!("--sdk_root={}", sdk.display()))
            .args(["platforms;android-36", "build-tools;36.0.0"]),
        &"y\n".repeat(32),
        Duration::from_mins(10),
    )
    .map(drop)
}

/// An absolute spelling of a configured SDK. On Windows `canonicalize`
/// returns a verbatim `\\?\` path, which `javac -bootclasspath` cannot read.
fn configured_sdk(sdk: &Path) -> Result<PathBuf> {
    std::path::absolute(sdk).map_err(|error| format!("cannot resolve the Android SDK: {error}"))
}

/// The command-line tools download for the host that builds `target`.
fn tools_kind(target: &str) -> &'static str {
    if target.ends_with("-msvc") {
        "win"
    } else if target == "aarch64-apple-darwin" {
        "mac_arm64"
    } else if target.ends_with("-darwin") {
        "mac_x86_64"
    } else {
        "linux"
    }
}

/// Delays between attempts of a network step: exponential backoff, about
/// eight minutes in all, so a dropped connection or a mirror caught
/// mid-publish has time to recover. Matches `retry` in the Linux builder.
const RETRY_DELAYS: [Duration; 5] = [
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
    Duration::from_secs(240),
];

/// Runs `step` until it succeeds, waiting [`RETRY_DELAYS`] between failures.
fn retried<T>(what: &str, mut step: impl FnMut() -> Result<T>) -> Result<T> {
    retried_after(what, &RETRY_DELAYS, std::thread::sleep, &mut step)
}

fn retried_after<T>(
    what: &str,
    delays: &[Duration],
    mut sleep: impl FnMut(Duration),
    step: &mut impl FnMut() -> Result<T>,
) -> Result<T> {
    for (attempt, delay) in delays.iter().enumerate() {
        match step() {
            Ok(value) => return Ok(value),
            Err(error) => {
                eprintln!(
                    "{what} failed (attempt {} of {}): {error}; retrying in {}s",
                    attempt + 1,
                    delays.len() + 1,
                    delay.as_secs()
                );
                sleep(*delay);
            }
        }
    }
    step().map_err(|error| format!("{what} failed {} times: {error}", delays.len() + 1))
}

fn download(url: &str, destination: &Path) -> Result<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_mins(10)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(std::sync::Arc::new(
                    rustls::crypto::aws_lc_rs::default_provider(),
                ))
                .build(),
        )
        .build()
        .into();
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| format!("cannot download {url}: {error}"))?;
    // A retry replaces the previous attempt's file.
    let mut file = fs::File::create(destination)
        .map_err(|error| format!("cannot create {}: {error}", destination.display()))?;
    std::io::copy(&mut response.body_mut().as_reader(), &mut file)
        .map(drop)
        .map_err(|error| format!("cannot download {url}: {error}"))
}

fn publisher_mappings(target_dir: &Path, sysroot: &Path) -> Result<Vec<(PathBuf, &'static str)>> {
    let home = home()?;
    let cargo = std::env::var_os("CARGO_HOME").map_or_else(|| home.join(".cargo"), PathBuf::from);
    let mut mappings = Vec::new();
    for (path, neutral) in [
        (home, "/publisher"),
        (workspace_root()?, "/src"),
        (cargo, "/cargo"),
        (target_dir.to_owned(), "/build"),
        (sysroot.to_owned(), "/toolchain"),
    ] {
        // Cargo and rustc may use either spelling, including verbatim paths on Windows.
        if let Ok(canonical) = path.canonicalize()
            && canonical != path
        {
            mappings.push((canonical, neutral));
        }
        mappings.push((path, neutral));
    }
    Ok(mappings)
}

fn release_rustflags(target: &str, mappings: &[(PathBuf, &str)]) -> String {
    let mut flags = vec![
        "-Zthreads=8".to_owned(),
        "--cfg=testrun_packaged".to_owned(),
    ];
    flags.extend(
        mappings
            .iter()
            .map(|(source, neutral)| format!("--remap-path-prefix={}={neutral}", source.display())),
    );
    if target.ends_with("-msvc") {
        flags.push("-Ctarget-feature=+crt-static".to_owned());
    }
    flags.join("\x1f")
}

fn release_cppflags(target: &str, mut flags: OsString) -> OsString {
    let libdir = if target.ends_with("-msvc") {
        "C:/Program Files/OpenSSL/lib"
    } else {
        "/usr/local/lib"
    };
    if !flags.is_empty() {
        flags.push(" ");
    }
    // Vendored OpenSSL 3.6 defines these from its temporary install prefix.
    // Its makefiles apply CPPFLAGS after those definitions. The outer quotes
    // keep paths with spaces together while the escaped quotes form C strings.
    // The cc crate passes CPPFLAGS to every C build script, such as
    // aws-lc-sys, so the build sets CC_SHELL_ESCAPED_FLAGS for it to parse
    // them the same way.
    flags.push(format!(
        r#"-UENGINESDIR -UMODULESDIR -DENGINESDIR="\"{libdir}/engines-3\"" -DMODULESDIR="\"{libdir}/ossl-modules\"""#
    ));
    // On Windows, openssl-src also places OPENSSLDIR under that prefix.
    if target.ends_with("-msvc") {
        flags.push(r#" -UOPENSSLDIR -DOPENSSLDIR="\"C:/Program Files/Common Files/SSL\"""#);
    }
    flags
}

/// MSVC's `cl` reads extra options from `CL` on every call, including the
/// vendored OpenSSL makefiles that ignore the cc crate's flags. Trimming each
/// publisher folder keeps it out of `__FILE__` strings in C dependencies.
fn release_cl(mappings: &[(PathBuf, &str)], inherited: OsString) -> Result<OsString> {
    let mut prefixes: Vec<String> = mappings
        .iter()
        .map(|(path, _)| path.to_string_lossy().trim_end_matches('\\').to_owned())
        .filter(|path| !path.starts_with(r"\\?\"))
        .collect();
    // Longest first, so a folder inside another is trimmed whole.
    prefixes.sort_by_key(|path| std::cmp::Reverse(path.len()));
    prefixes.dedup();
    let mut flags = inherited;
    for prefix in prefixes {
        // CL reserves `=` and `#`, and quoting would need escaping the final backslash.
        if prefix.contains(['=', '#', '"', ' ']) {
            return Err(format!(
                "Move the build out of {prefix}: MSVC cannot trim a folder whose path contains a space, '=', '#' or '\"'"
            ));
        }
        if !flags.is_empty() {
            flags.push(" ");
        }
        flags.push(format!(r"/d1trimfile:{prefix}\"));
    }
    Ok(flags)
}

fn verify_remapping(binary: &Path, mappings: &[(PathBuf, &str)]) -> Result<()> {
    let bytes = fs::read(binary)
        .map_err(|error| format!("cannot inspect {}: {error}", binary.display()))?;
    for (path, neutral) in mappings {
        let path = path.to_string_lossy();
        let native = format!("{path}{}", std::path::MAIN_SEPARATOR);
        let slash = format!("{}/", path.replace('\\', "/"));
        let prefixes = std::iter::once(&native).chain((slash != native).then_some(&slash));
        for prefix in prefixes {
            if bytes
                .windows(prefix.len())
                .any(|part| part == prefix.as_bytes())
            {
                return Err(format!(
                    "The executable contains an unremapped publisher path for {neutral}"
                ));
            }
        }
    }
    Ok(())
}

fn android_evidence(sdk: &Path) -> Result<Value> {
    let tool = |name: &str| {
        std::env::var_os("JAVA_HOME").map_or_else(
            || PathBuf::from(name),
            |home| {
                let executable = PathBuf::from(home).join("bin").join(name);
                if cfg!(windows) {
                    executable.with_extension("exe")
                } else {
                    executable
                }
            },
        )
    };
    let d8 = sdk.join("build-tools/36.0.0/lib/d8.jar");
    let javac = output(Command::new(tool("javac")).arg("-version"))?;
    let version = output(
        // Probe D8 before compiling the product.
        Command::new(tool("java"))
            .arg("-cp")
            .arg(&d8)
            .args(["com.android.tools.r8.D8", "--version"]),
    )?;
    Ok(json!({
        "javac": javac, "d8": version, "d8_sha256": digest(&d8)?,
        "platform_sha256": digest(&sdk.join("platforms/android-36/android.jar"))?,
    }))
}

/// Compiles Testrun for `target` on this host, stages it with its resources
/// and notices, archives it and checks the extracted executable.
fn native(
    version: &str,
    target: &str,
    commit: &str,
    sdk: &Path,
    work: &Path,
    out: &Path,
) -> Result<()> {
    let package = package_root();
    let host = output(Command::new("rustc").arg("-vV").current_dir(&package))?;
    if !host.lines().any(|line| line == format!("host: {target}")) {
        return Err(format!("Select the native Rust toolchain for {target}"));
    }
    let android = android_evidence(sdk)?;
    let windows = target.ends_with("-msvc");
    let on_linux = target.ends_with("-linux-gnu");
    let target_directory = work.join("target");
    fs::create_dir(&target_directory)
        .map_err(|error| format!("cannot create {}: {error}", target_directory.display()))?;
    let sysroot = PathBuf::from(output(
        Command::new("rustc")
            .args(["--print", "sysroot"])
            .current_dir(&package),
    )?);
    let mappings = publisher_mappings(&target_directory, &sysroot)?;
    let flags = release_rustflags(target, &mappings);
    let cppflags = release_cppflags(target, std::env::var_os("CPPFLAGS").unwrap_or_default());
    let cl = windows
        .then(|| release_cl(&mappings, std::env::var_os("CL").unwrap_or_default()))
        .transpose()?;
    run_within(
        Command::new("cargo")
            .args(["fetch", "--locked", "--target", target])
            .current_dir(&package),
        Duration::from_mins(10),
    )?;
    let build = || {
        let mut cargo = Command::new("cargo");
        cargo
            .args([
                "build",
                "--locked",
                "--release",
                "--bin",
                "testrun",
                "--target",
                target,
            ])
            .arg("--target-dir")
            .arg(&target_directory)
            .env("ANDROID_HOME", sdk)
            .env("CARGO_ENCODED_RUSTFLAGS", &flags)
            .env("CPPFLAGS", &cppflags)
            .env("CC_SHELL_ESCAPED_FLAGS", "1")
            .current_dir(&package);
        if let Some(cl) = &cl {
            cargo.env("CL", cl);
        }
        cargo
    };
    let crates = notices::metadata(&mut build(), target)?;
    let notices = notices::stage_notices(&package, work, &crates)?;
    run_within(
        build().args(on_linux.then_some("--timings")),
        Duration::from_mins(120),
    )?;
    if on_linux {
        let cache = std::env::var_os("CARGO_TARGET_DIR")
            .ok_or("The Linux builder must set CARGO_TARGET_DIR")?;
        let timings = PathBuf::from(cache).join("cargo-timings");
        fs::create_dir_all(&timings)
            .map_err(|error| format!("cannot create {}: {error}", timings.display()))?;
        copy(
            &target_directory.join("cargo-timings/cargo-timing.html"),
            &timings.join("cargo-timing.html"),
        )?;
    }
    let name = if windows { "testrun.exe" } else { "testrun" };
    let binary = target_directory.join(target).join("release").join(name);
    verify_remapping(&binary, &mappings)?;
    let root = format!("testrun-{version}-{target}");
    let staged = work.join(&root);
    let mut record = json!({
        "product": "testrun", "version": version, "target": target, "commit": commit,
        "android": android,
        "cargo_lock_sha256": digest(&package.join("Cargo.lock"))?,
    });
    if let Ok(builder) = std::env::var("CANONIC_LINUX_BUILDER_IMAGE") {
        record["builder_image"] = json!(builder);
        record["base_image"] = json!(linux::BASE_IMAGE);
    }
    stage(&package, &staged, &binary, name, record, &sysroot, &notices)?;
    let pending = work.join("artifacts");
    fs::create_dir(&pending)
        .map_err(|error| format!("cannot create {}: {error}", pending.display()))?;
    let archive = pending.join(archive_name(version, target));
    let executable = package_candidate(&staged, &root, name, &archive, &work.join("extracted"))?;
    smoke(&executable, version, work)?;
    write_json(
        &pending.join("candidate.json"),
        &json!({"version": version, "target": target, "commit": commit,
            "archive": archive.file_name().expect("archive name").to_string_lossy(),
            "sha256": digest(&archive)?}),
    )?;
    fs::rename(&pending, out).map_err(|error| format!("cannot publish {}: {error}", out.display()))
}

/// Stages the executable and its resources (`stage-release`), the `QuickJS`
/// and Rust standard library notices, and BUILD.json: `record` plus the
/// staged executable's SHA-256.
fn stage(
    package: &Path,
    staged: &Path,
    binary: &Path,
    name: &str,
    mut record: Value,
    sysroot: &Path,
    notice_index: &Value,
) -> Result<()> {
    stage_package(binary, staged, name)?;
    let work = staged.parent().ok_or("missing staging parent")?;
    fs::rename(work.join("licenses"), staged.join("licenses"))
        .map_err(|error| format!("cannot stage dependency licenses: {error}"))?;
    let share = staged.join("share/testrun");
    copy(
        &package.join(
            "../driver-kit/crates/driver-kit-browser-regexp/native/browser-regexp/vendor/LICENSE",
        ),
        &share.join("browser/QUICKJS-LICENSE"),
    )?;
    copy(
        &sysroot.join("share/doc/rust/COPYRIGHT-library.html"),
        &share.join("COPYRIGHT-rust-library.html"),
    )?;
    record["binary_sha256"] = json!(digest(&staged.join("bin").join(name))?);
    record["first_party"] = notice_index["first_party"].clone();
    record["dependencies"] = notice_index["dependencies"].clone();
    write_json(&staged.join("BUILD.json"), &record)
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::copy(from, to)
        .map(drop)
        .map_err(|error| format!("cannot copy {}: {error}", from.display()))
}

/// Archives `staged` under `root` into `archive` with its `.sha256`,
/// extracts it into `extracted` and returns the extracted executable after
/// checking it matches the staged one.
fn package_candidate(
    staged: &Path,
    root: &str,
    name: &str,
    archive: &Path,
    extracted: &Path,
) -> Result<PathBuf> {
    let zip = archive.to_string_lossy().ends_with(".zip");
    if zip {
        archive::write_zip(staged, root, archive)?;
    } else {
        archive::write_tar_gz(staged, root, archive)?;
    }
    archive::unpack(archive, extracted, zip)?;
    let executable = extracted.join(root).join("bin").join(name);
    if digest(&executable)? != digest(&staged.join("bin").join(name))? {
        return Err("Packaged executable differs from the build".into());
    }
    let sha256 = digest(archive)?;
    let file = archive.file_name().expect("archive name").to_string_lossy();
    fs::write(
        archive.with_file_name(format!("{file}.sha256")),
        format!("{sha256}  {file}\n"),
    )
    .map_err(|error| format!("cannot write the checksum: {error}"))?;
    Ok(executable)
}

fn has_swift_rpath(commands: &str) -> bool {
    commands.split("Load command ").any(|command| {
        command.lines().any(|line| line.trim() == "cmd LC_RPATH")
            && command
                .lines()
                .any(|line| line.trim().starts_with("path /usr/lib/swift (offset "))
    })
}

/// Requires the extracted executable to report `version` and pass its MCP
/// catalog check, with its data under `work`.
fn smoke(executable: &Path, version: &str, work: &Path) -> Result<()> {
    if cfg!(target_os = "macos") {
        let libraries = output(Command::new("otool").arg("-L").arg(executable))?;
        let commands = output(Command::new("otool").arg("-l").arg(executable))?;
        eprintln!("{libraries}\n{commands}");
        if !has_swift_rpath(&commands) {
            return Err("Missing system Swift LC_RPATH in the extracted executable".into());
        }
    }
    let data = work.join("data");
    let run = |arguments: &[&str]| {
        let mut command = Command::new(executable);
        if cfg!(target_os = "macos") {
            command
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", work);
        }
        run_with_input(
            command
                .args(arguments)
                .env("TESTRUN_DATA_ROOT", &data)
                .current_dir(work),
            "",
            Duration::from_secs(30),
        )
    };
    let reported = run(&["--version"])?;
    if reported.trim() != format!("testrun {version}") {
        return Err(format!(
            "Unexpected executable version: {}",
            reported.trim()
        ));
    }
    let report: Value = serde_json::from_str(&run(&["--json", "mcp", "serve", "--check"])?)
        .map_err(|_| "The packaged executable printed an invalid MCP catalog report")?;
    if report["ok"] != true || report["server"] != "canonic-testrun" {
        return Err("The packaged executable failed its MCP catalog check".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_the_system_swift_path_in_an_rpath_command() {
        let commands = "Load command 1\n cmd LC_RPATH\n path /usr/lib/swift (offset 12)";
        assert!(has_swift_rpath(commands));
        assert!(!has_swift_rpath(&commands.replace("swift", "swift-extra")));
        assert!(!has_swift_rpath(
            &commands.replace("LC_RPATH", "LC_LOAD_DYLIB")
        ));
    }

    #[test]
    fn a_network_step_recovers_after_backing_off() {
        let mut waits = Vec::new();
        let mut failures = 2;
        let result = retried_after(
            "Downloading",
            &RETRY_DELAYS,
            |delay| waits.push(delay.as_secs()),
            &mut || {
                if failures == 0 {
                    return Ok("sdk");
                }
                failures -= 1;
                Err("connection reset".into())
            },
        );
        assert_eq!(result, Ok("sdk"));
        assert_eq!(waits, [15, 30]);
    }

    #[test]
    fn a_network_step_that_keeps_failing_reports_its_last_error() {
        let mut waits = Vec::new();
        let mut attempts = 0;
        let result: Result<()> = retried_after(
            "Downloading",
            &RETRY_DELAYS,
            |delay| waits.push(delay.as_secs()),
            &mut || {
                attempts += 1;
                Err(format!("damaged zip {attempts}"))
            },
        );
        assert_eq!(
            result,
            Err("Downloading failed 6 times: damaged zip 6".to_owned())
        );
        assert_eq!(waits, [15, 30, 60, 120, 240]);
    }

    #[test]
    fn release_cppflags_use_stable_openssl_paths_on_unix() {
        for target in ["x86_64-apple-darwin", "aarch64-unknown-linux-gnu"] {
            assert_eq!(
                release_cppflags(target, OsString::new()),
                concat!(
                    "-UENGINESDIR -UMODULESDIR ",
                    r#"-DENGINESDIR="\"/usr/local/lib/engines-3\"" "#,
                    r#"-DMODULESDIR="\"/usr/local/lib/ossl-modules\"""#,
                )
            );
        }
    }

    #[test]
    fn release_cppflags_preserve_inherited_flags_and_quote_msvc_paths() {
        assert_eq!(
            release_cppflags(
                "x86_64-pc-windows-msvc",
                OsString::from(r#"-DVALUE="with spaces" -DOTHER=1"#),
            ),
            concat!(
                r#"-DVALUE="with spaces" -DOTHER=1 -UENGINESDIR -UMODULESDIR "#,
                r#"-DENGINESDIR="\"C:/Program Files/OpenSSL/lib/engines-3\"" "#,
                r#"-DMODULESDIR="\"C:/Program Files/OpenSSL/lib/ossl-modules\"" "#,
                r#"-UOPENSSLDIR -DOPENSSLDIR="\"C:/Program Files/Common Files/SSL\"""#,
            )
        );
    }

    #[test]
    fn configured_sdk_is_absolute_and_never_verbatim() {
        let root = tempfile::tempdir().unwrap();
        let sdk = configured_sdk(root.path()).unwrap();
        assert!(sdk.is_absolute());
        assert!(!sdk.to_string_lossy().starts_with(r"\\?\"));
        assert_eq!(
            configured_sdk(Path::new("android-sdk")).unwrap(),
            std::env::current_dir().unwrap().join("android-sdk")
        );
    }

    #[test]
    fn cc_reads_each_msvc_cppflag_as_one_argument() {
        // cc parses CPPFLAGS with shlex under CC_SHELL_ESCAPED_FLAGS.
        let flags = release_cppflags("aarch64-pc-windows-msvc", OsString::new());
        assert_eq!(
            shlex::Shlex::new(&flags.to_string_lossy()).collect::<Vec<_>>(),
            [
                "-UENGINESDIR",
                "-UMODULESDIR",
                r#"-DENGINESDIR="C:/Program Files/OpenSSL/lib/engines-3""#,
                r#"-DMODULESDIR="C:/Program Files/OpenSSL/lib/ossl-modules""#,
                "-UOPENSSLDIR",
                r#"-DOPENSSLDIR="C:/Program Files/Common Files/SSL""#,
            ]
        );
    }

    #[test]
    fn msvc_trims_every_publisher_folder_longest_first() {
        let mappings = [
            (PathBuf::from(r"C:\Users\acme"), "/publisher"),
            (PathBuf::from(r"\\?\C:\Users\acme"), "/publisher"),
            (PathBuf::from(r"C:\Users\acme\.cargo\"), "/cargo"),
            (PathBuf::from(r"D:\a\work\target"), "/build"),
        ];
        assert_eq!(
            release_cl(&mappings, OsString::from("/nologo")).unwrap(),
            r"/nologo /d1trimfile:C:\Users\acme\.cargo\ /d1trimfile:D:\a\work\target\ /d1trimfile:C:\Users\acme\"
        );
        let spaced = [(PathBuf::from(r"C:\Users\Acme User"), "/publisher")];
        assert!(
            release_cl(&spaced, OsString::new())
                .unwrap_err()
                .contains("space")
        );
    }

    #[test]
    fn refuses_publisher_paths_in_the_built_executable() {
        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("testrun");
        let publisher = root.path().join("publisher sources");
        let mappings = [(publisher.clone(), "/src")];
        fs::write(
            &binary,
            b"\0/src/packages/testrun/crates/testrun/src/lib.rs\0",
        )
        .unwrap();
        verify_remapping(&binary, &mappings).unwrap();
        fs::write(&binary, format!("\0{}/src/lib.rs\0", publisher.display())).unwrap();
        assert!(
            verify_remapping(&binary, &mappings)
                .unwrap_err()
                .contains("/src")
        );
        let windows_mappings = [(PathBuf::from(r"C:\publisher\sources"), "/src")];
        fs::write(&binary, b"\0C:/publisher/sources/src/lib.rs\0").unwrap();
        assert!(
            verify_remapping(&binary, &windows_mappings)
                .unwrap_err()
                .contains("/src")
        );
        for target in TARGETS {
            let flags = release_rustflags(target, &mappings);
            let flags: Vec<_> = flags.split('\x1f').collect();
            assert!(flags.contains(&"--cfg=testrun_packaged"), "{target}");
            assert_eq!(
                flags.contains(&"-Ctarget-feature=+crt-static"),
                target.ends_with("-msvc"),
                "{target}"
            );
        }
    }

    #[test]
    fn archives_are_unique_and_use_zip_only_for_windows() {
        let names: std::collections::BTreeSet<String> = TARGETS
            .iter()
            .map(|target| archive_name("1.2.3", target))
            .collect();
        assert_eq!(names.len(), 6);
        let zips: Vec<&String> = names
            .iter()
            .filter(|name| name.contains("-msvc."))
            .collect();
        assert_eq!(zips.len(), 2);
        assert!(zips.iter().all(|name| {
            Path::new(name.as_str())
                .extension()
                .is_some_and(|extension| extension == "zip")
        }));
        assert!(names.contains("testrun-1.2.3-aarch64-unknown-linux-gnu.tar.gz"));
        assert_eq!(tools_kind("aarch64-apple-darwin"), "mac_arm64");
        assert_eq!(tools_kind("x86_64-apple-darwin"), "mac_x86_64");
        assert_eq!(tools_kind("aarch64-pc-windows-msvc"), "win");
        assert_eq!(tools_kind("aarch64-unknown-linux-gnu"), "linux");
    }

    #[test]
    fn a_candidate_keeps_testrun_its_resources_and_notices() {
        let root = tempfile::tempdir().unwrap();
        let package = package_root();
        let binary = root.path().join("built");
        fs::write(&binary, b"fixture executable").unwrap();
        let sysroot = root.path().join("sysroot");
        fs::create_dir_all(sysroot.join("share/doc/rust")).unwrap();
        fs::write(
            sysroot.join("share/doc/rust/COPYRIGHT-library.html"),
            "Rust notices",
        )
        .unwrap();
        for (target, name) in [
            ("aarch64-apple-darwin", "testrun"),
            ("aarch64-pc-windows-msvc", "testrun.exe"),
        ] {
            let folder = format!("testrun-1.2.3-{target}");
            fs::create_dir(root.path().join(target)).unwrap();
            let staged = root.path().join(target).join(&folder);
            let record = json!({"product": "testrun", "version": "1.2.3", "target": target,
                "commit": "b".repeat(40)});
            let crate_root = root.path().join("fixture-dependency");
            fs::create_dir_all(&crate_root).unwrap();
            fs::write(crate_root.join("LICENSE"), "Dependency notice").unwrap();
            let crates = [json!({"name": "acme-runtime", "version": "1.0.0",
                "source": "registry+https://example.com/index", "license": "MIT",
                "manifest_path": crate_root.join("Cargo.toml")})];
            let notices =
                notices::stage_notices(&package, &root.path().join(target), &crates).unwrap();
            stage(&package, &staged, &binary, name, record, &sysroot, &notices).unwrap();
            let archive = root.path().join(target).join(archive_name("1.2.3", target));
            let executable = package_candidate(
                &staged,
                &folder,
                name,
                &archive,
                &root.path().join(target).join("extracted"),
            )
            .unwrap();

            assert_eq!(fs::read(&executable).unwrap(), b"fixture executable");
            let installed = executable.parent().unwrap().parent().unwrap();
            for resource in [
                "share/testrun/runner/ios/TestrunRunner.xcodeproj/project.pbxproj",
                "share/testrun/LICENSE",
                "share/testrun/browser/QUICKJS-LICENSE",
                "share/testrun/browser/PLAYWRIGHT-LICENSE",
                "share/testrun/COPYRIGHT-rust-library.html",
                "licenses/acme-runtime-1.0.0/LICENSE",
            ] {
                assert!(installed.join(resource).is_file(), "{target}: {resource}");
            }
            let build: Value =
                serde_json::from_str(&fs::read_to_string(installed.join("BUILD.json")).unwrap())
                    .unwrap();
            assert_eq!(build["binary_sha256"], json!(digest(&binary).unwrap()));
            assert_eq!(build["commit"], json!("b".repeat(40)));
            assert_eq!(
                build["dependencies"][0]["notices"][0],
                "licenses/acme-runtime-1.0.0/LICENSE"
            );
            let file = archive.file_name().unwrap().to_string_lossy().into_owned();
            assert_eq!(
                fs::read_to_string(archive.with_file_name(format!("{file}.sha256"))).unwrap(),
                format!("{}  {file}\n", digest(&archive).unwrap())
            );
        }
    }

    #[test]
    fn unknown_targets_are_refused_before_building() {
        let out = tempfile::tempdir().unwrap();
        let error = release_build(
            "1.2.3",
            "riscv64gc-unknown-linux-gnu",
            &out.path().join("out"),
        )
        .unwrap_err();
        assert!(error.contains("unsupported release target"), "{error}");
    }
}
