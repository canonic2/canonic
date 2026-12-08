//! GNU/Linux release candidates in the shared pinned containers of
//! `tools/docker/linux-release`: the builder runs this xtask's
//! `release-build` for the target, and the verifier checks the archive with
//! the shared Node verifier.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::archive::{digest, hex, lower_hex};
use crate::candidate::{archive_name, write_json};
use crate::process::{output, run, run_within};
use crate::{Result, workspace_root};

pub const BASE_IMAGE: &str = "docker.io/library/ubuntu@sha256:b000e69a50ff940390233025e7a337fb8469b509e2334fa4d018ac30f3e18cdb";
/// The shared container recipe, relative to the repository root, and the
/// files whose contents key its image tags.
const RECIPE: &str = "tools/docker/linux-release";
const RECIPE_FILES: &[&str] = &[
    "Dockerfile",
    "package.json",
    "verify.ts",
    "elf.ts",
    "archive.ts",
    "smoke.ts",
];
/// The builder stops and is removed if a build runs longer than this.
const BUILD_TIMEOUT: Duration = Duration::from_mins(70);
const CHECKOUT: &str = "/testrun-build-source";

/// One supported architecture: its name, Docker platform and Rust target.
#[derive(Clone, Copy)]
pub struct Target {
    name: &'static str,
    docker: &'static str,
    triple: &'static str,
}

const TARGETS: [Target; 2] = [
    Target {
        name: "x64",
        docker: "amd64",
        triple: "x86_64-unknown-linux-gnu",
    },
    Target {
        name: "arm64",
        docker: "arm64",
        triple: "aarch64-unknown-linux-gnu",
    },
];

fn target(triple: &str) -> Result<Target> {
    TARGETS
        .into_iter()
        .find(|target| target.triple == triple)
        .ok_or_else(|| format!("unsupported Linux release target {triple}"))
}

fn image_id(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .is_some_and(|digest| lower_hex(digest, 64))
}

fn recipe() -> Result<PathBuf> {
    Ok(workspace_root()?.join(RECIPE))
}

fn image_tag(stage: &str, target: Target) -> Result<String> {
    let folder = recipe()?;
    let mut key = vec![BASE_IMAGE.to_owned()];
    for name in RECIPE_FILES {
        key.push(format!("{name}={}", digest(&folder.join(name))?));
    }
    let key = hex(&Sha256::digest(key.join(":").as_bytes()));
    Ok(format!(
        "canonic-linux-{stage}:{}-{}",
        target.name,
        &key[..20]
    ))
}

/// Builds the pinned `stage` image for `target` and returns its immutable ID.
fn setup(stage: &str, target: Target) -> Result<String> {
    let folder = recipe()?;
    let tag = image_tag(stage, target)?;
    run(Command::new("docker")
        .args([
            "build",
            "--platform",
            &format!("linux/{}", target.docker),
            "--target",
            stage,
        ])
        .args(["--build-arg", &format!("BASE_IMAGE={BASE_IMAGE}")])
        .args(["--build-arg", &format!("TARGETARCH={}", target.docker)])
        .args(["--tag", &tag, "--file"])
        .arg(folder.join("Dockerfile"))
        .arg(&folder)
        // Build progress is not a result; keep standard output clean.
        .stdout(Stdio::from(std::io::stderr())))?;
    let identifier = output(
        Command::new("docker")
            .args(["image", "inspect", "--format", "{{.Id}}"])
            .arg(&tag),
    )?;
    if image_id(&identifier) {
        Ok(identifier)
    } else {
        Err(format!("Docker did not resolve a pinned {stage} image"))
    }
}

fn mount(source: &Path, destination: &str, read_only: bool) -> Result<[String; 2]> {
    let source = source
        .canonicalize()
        .map_err(|error| format!("cannot resolve {}: {error}", source.display()))?;
    let source = source.to_string_lossy();
    if source.contains(',') {
        return Err("Docker mount paths cannot contain commas".into());
    }
    let suffix = if read_only { ",readonly" } else { "" };
    Ok([
        "--mount".into(),
        format!("type=bind,src={source},dst={destination}{suffix}"),
    ])
}

#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "other hosts have no numeric Docker user"
)]
fn user() -> Result<String> {
    Ok(format!(
        "{}:{}",
        rustix::process::getuid().as_raw(),
        rustix::process::getgid().as_raw()
    ))
}

#[cfg(not(unix))]
fn user() -> Result<String> {
    Err("Linux release containers need a Unix host".into())
}

fn compiler_environment(target: Target) -> Vec<(String, String)> {
    let compiler = target.triple.replace("-unknown", "");
    let key = target.triple.replace('-', "_");
    vec![
        (
            format!("CARGO_TARGET_{}_LINKER", key.to_uppercase()),
            format!("{compiler}-gcc"),
        ),
        (format!("CC_{key}"), format!("{compiler}-gcc")),
        (format!("CXX_{key}"), format!("{compiler}-g++")),
    ]
}

/// `docker create` arguments for a builder run of `command` as `user`, with
/// the checkout at CHECKOUT, outputs at /out, Cargo state in /cache and the
/// Android SDK at /android-sdk.
fn create_arguments(
    identifier: &str,
    user: &str,
    target: Target,
    commit: &str,
    mounts: Vec<[String; 2]>,
    command: &[String],
) -> Vec<String> {
    let mut arguments: Vec<String> = [
        "create",
        "--user",
        user,
        "--workdir",
        CHECKOUT,
        "-e",
        "HOME=/cache/home",
    ]
    .map(str::to_owned)
    .into();
    arguments.extend([
        "-e".to_owned(),
        format!("CANONIC_LINUX_BUILDER_IMAGE={identifier}"),
        "-e".to_owned(),
        format!("GITHUB_SHA={commit}"),
        "-e".to_owned(),
        "ANDROID_HOME=/android-sdk".to_owned(),
    ]);
    for (name, value) in compiler_environment(target) {
        arguments.extend(["-e".to_owned(), format!("{name}={value}")]);
    }
    arguments.extend(mounts.into_iter().flatten());
    arguments.extend([
        identifier.to_owned(),
        "bash".into(),
        "-euc".into(),
        r#"if ! command -v rustup >/dev/null; then rustup-init -y --profile minimal --default-toolchain none --no-modify-path; fi; exec "$@""#.into(),
        "canonic-linux-build".into(),
    ]);
    arguments.extend(command.iter().cloned());
    arguments
}

/// `docker run` arguments that check `artifact` with the shared verifier,
/// read-only, without network and as `user`.
fn verify_arguments(
    target: Target,
    artifact: &Path,
    verifier: &str,
    builder: &str,
    user: &str,
) -> Result<Vec<String>> {
    let mut arguments: Vec<String> = [
        "run",
        "--rm",
        "--platform",
        &format!("linux/{}", target.docker),
        "--network",
        "none",
        "--read-only",
        "--tmpfs",
        "/tmp:exec",
        "--user",
        user,
    ]
    .map(str::to_owned)
    .into();
    arguments.extend(mount(artifact, "/artifact", true)?);
    arguments.extend(
        [
            verifier,
            "node",
            "/opt/canonic/linux-release/verify.ts",
            "testrun",
            target.name,
            "/artifact",
            builder,
        ]
        .map(str::to_owned),
    );
    Ok(arguments)
}

fn verify(target: Target, artifact: &Path, verifier: &str, builder: &str) -> Result<Value> {
    let arguments = verify_arguments(target, artifact, verifier, builder, &user()?)?;
    let mut result: Value = serde_json::from_str(&output(Command::new("docker").args(arguments))?)
        .map_err(|error| format!("the verifier printed invalid JSON: {error}"))?;
    result["verifier_image"] = json!(verifier);
    Ok(result)
}

/// Builds Testrun's candidate for the Linux `triple` in the builder with the
/// Android SDK at `sdk`, checks it in the verifier and publishes it with its
/// `.linux.json` record at `out`.
pub fn release_build(
    version: &str,
    triple: &str,
    commit: &str,
    sdk: &Path,
    out: &Path,
) -> Result<()> {
    let target = target(triple)?;
    let host = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    if host != target.name {
        return Err(format!(
            "Build {triple} on a {} Linux runner; this host is {host}",
            target.name
        ));
    }
    let builder = setup("builder", target)?;
    let verifier = setup("verifier", target)?;
    let parent = out.parent().ok_or("the output needs a parent folder")?;
    let job = tempfile::Builder::new()
        .prefix(".testrun-linux-")
        .tempdir_in(parent)
        .map_err(|error| format!("cannot create a work folder: {error}"))?;
    let results = job.path().join("out");
    let cache = crate::candidate::home()?
        .join(".cache/testrun-release")
        .join(&builder["sha256:".len()..]);
    for folder in ["home", "cargo", "rustup", "target"] {
        fs::create_dir_all(cache.join(folder))
            .map_err(|error| format!("cannot create the build cache: {error}"))?;
    }
    fs::create_dir(&results)
        .map_err(|error| format!("cannot create {}: {error}", results.display()))?;
    let command: Vec<String> = [
        "bash",
        "-euc",
        "cd packages/testrun; cargo xtask release-build \"$1\" \"$2\" --output /out/candidate",
        "testrun-linux-release",
        version,
        triple,
    ]
    .map(str::to_owned)
    .into();
    let mounts = vec![
        mount(&workspace_root()?, CHECKOUT, false)?,
        mount(&results, "/out", false)?,
        mount(&cache, "/cache", false)?,
        mount(sdk, "/android-sdk", true)?,
    ];
    let container = output(Command::new("docker").args(create_arguments(
        &builder,
        &user()?,
        target,
        commit,
        mounts,
        &command,
    )))?;
    let started = run_within(
        Command::new("docker")
            .args(["start", "--attach", &container])
            .stdout(Stdio::from(std::io::stderr())),
        BUILD_TIMEOUT,
    );
    // A failed or interrupted Docker client can leave the build running in the daemon.
    let removed = run(Command::new("docker")
        .args(["rm", "--force", "--volumes", &container])
        .stdout(Stdio::null()));
    started.and(removed)?;
    let candidate = results.join("candidate");
    let archive = candidate.join(archive_name(version, triple));
    let record = verify(target, &archive, &verifier, &builder)?;
    let name = archive.file_name().expect("archive name").to_string_lossy();
    write_json(&candidate.join(format!("{name}.linux.json")), &record)?;
    fs::rename(&candidate, out)
        .map_err(|error| format!("cannot publish {}: {error}", out.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verifier_checks_testrun_without_network() {
        let root = tempfile::tempdir().unwrap();
        let artifact = root.path().join("testrun.tar.gz");
        fs::write(&artifact, b"").unwrap();
        let (builder, verifier) = (
            format!("sha256:{}", "1".repeat(64)),
            format!("sha256:{}", "2".repeat(64)),
        );
        let arm64 = target("aarch64-unknown-linux-gnu").unwrap();
        let arguments =
            verify_arguments(arm64, &artifact, &verifier, &builder, "41234:41235").unwrap();
        assert_eq!(
            arguments[..7],
            [
                "run",
                "--rm",
                "--platform",
                "linux/arm64",
                "--network",
                "none",
                "--read-only"
            ]
        );
        assert_eq!(
            arguments[arguments.len() - 7..],
            [
                verifier.as_str(),
                "node",
                "/opt/canonic/linux-release/verify.ts",
                "testrun",
                "arm64",
                "/artifact",
                builder.as_str()
            ]
        );
    }

    #[test]
    fn the_builder_gets_the_commit_a_home_and_the_target_linker() {
        let identifier = format!("sha256:{}", "1".repeat(64));
        let mounts = vec![[
            "--mount".to_owned(),
            "type=bind,src=/acme/cache,dst=/cache".to_owned(),
        ]];
        let commit = "b".repeat(40);
        let x64 = target("x86_64-unknown-linux-gnu").unwrap();
        let arguments = create_arguments(
            &identifier,
            "41234:41235",
            x64,
            &commit,
            mounts,
            &["true".to_owned()],
        );
        assert_eq!(arguments[..3], ["create", "--user", "41234:41235"]);
        for expected in [
            "HOME=/cache/home".to_owned(),
            format!("GITHUB_SHA={commit}"),
            format!("CANONIC_LINUX_BUILDER_IMAGE={identifier}"),
            "ANDROID_HOME=/android-sdk".to_owned(),
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc".to_owned(),
        ] {
            assert!(arguments.contains(&expected), "{expected}");
        }
        assert_eq!(arguments.last().map(String::as_str), Some("true"));
    }

    #[test]
    fn image_tags_follow_the_shared_recipe() {
        let tag = image_tag("verifier", target("aarch64-unknown-linux-gnu").unwrap()).unwrap();
        assert!(tag.starts_with("canonic-linux-verifier:arm64-"), "{tag}");
    }
}
