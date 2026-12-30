//! `cargo xtask release VERSION`: check the prepared version, and, in the
//! Testrun Release workflow's publish job, verify the admitted candidate's
//! artifacts and publish the GitHub release from qualified CI archives.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use crate::archive::{digest, lower_hex};
use crate::candidate::{TARGETS, archive_name};
use crate::process::{describe, output, run, run_with_input};
use crate::{Options, Result, package_root, signing};

const REPO: &str = "canonic2/canonic";
const MCP_CHECK: &str = "testrun MCP initialize";

/// Refuses anything but a stable MAJOR.MINOR.PATCH version.
fn check_version(version: &str) -> Result<()> {
    let stable = regex::Regex::new(r"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$")
        .expect("valid version pattern");
    if stable.is_match(version) {
        Ok(())
    } else {
        Err("Expected a stable version (MAJOR.MINOR.PATCH)".into())
    }
}

/// The CHANGELOG.md section for `version`, which must exist once and be nonempty.
fn release_notes(changelog: &str, version: &str) -> Result<String> {
    let changelog = &changelog.replace("\r\n", "\n");
    let heading = regex::Regex::new(r"(?m)^## .+$").expect("valid heading pattern");
    let mut headings = heading.find_iter(changelog).peekable();
    let matches_version = |entry: &regex::Match<'_>| &entry.as_str()[3..] == version;
    let expected_one = || format!("Expected one '## {version}' entry in CHANGELOG.md");
    let entry = headings.find(matches_version).ok_or_else(expected_one)?;
    let end = headings.peek().map_or(changelog.len(), regex::Match::start);
    if headings.any(|entry| matches_version(&entry)) {
        return Err(expected_one());
    }
    let notes = changelog[entry.end()..end].trim();
    if notes.is_empty() {
        return Err(format!("CHANGELOG.md entry {version} is empty"));
    }
    Ok(format!("{notes}\n"))
}

/// Whether a Cargo.toml or Cargo.lock declares `canonic-testrun` at `version`.
fn declares(manifest: &str, version: &str, workspace_version: Option<&str>) -> Result<bool> {
    let document: toml_edit::DocumentMut = manifest
        .parse()
        .map_err(|error| format!("invalid TOML: {error}"))?;
    let matches = |table: &toml_edit::Table| {
        let declared = table.get("version");
        let inherited = declared
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|table| table.get("workspace"))
            .and_then(toml_edit::Item::as_bool)
            == Some(true);
        let actual = if inherited {
            workspace_version
        } else {
            declared.and_then(toml_edit::Item::as_str)
        };
        table.get("name").and_then(toml_edit::Item::as_str) == Some("canonic-testrun")
            && actual == Some(version)
    };
    Ok(match document.get("package") {
        Some(toml_edit::Item::Table(table)) => matches(table),
        Some(toml_edit::Item::ArrayOfTables(tables)) => tables.iter().any(matches),
        _ => false,
    })
}

/// Checks the product manifest, Cargo.lock and CHANGELOG.md in `package` are
/// prepared for `version`, and returns its release notes.
pub fn prepared_release(package: &Path, version: &str) -> Result<String> {
    check_version(version)?;
    // The workspace manifest is a required release input, even when the
    // product declares its version explicitly rather than inheriting it.
    let text = fs::read_to_string(package.join("Cargo.toml"))
        .map_err(|error| format!("cannot read Cargo.toml: {error}"))?;
    let document: toml_edit::DocumentMut = text
        .parse()
        .map_err(|error| format!("Cargo.toml: invalid TOML: {error}"))?;
    let workspace_version = document
        .get("workspace")
        .and_then(toml_edit::Item::as_table)
        .and_then(|workspace| workspace.get("package"))
        .and_then(toml_edit::Item::as_table)
        .and_then(|package| package.get("version"))
        .and_then(toml_edit::Item::as_str);
    for manifest in ["crates/testrun/Cargo.toml", "Cargo.lock"] {
        let text = fs::read_to_string(package.join(manifest))
            .map_err(|error| format!("cannot read {manifest}: {error}"))?;
        if !declares(&text, version, workspace_version)
            .map_err(|error| format!("{manifest}: {error}"))?
        {
            return Err(format!("{manifest} does not declare testrun {version}"));
        }
    }
    let changelog = fs::read_to_string(package.join("CHANGELOG.md"))
        .map_err(|error| format!("cannot read CHANGELOG.md: {error}"))?;
    release_notes(&changelog, version)
}
const API_TIMEOUT: Duration = Duration::from_secs(120);

pub const USAGE: &str = "\
  release VERSION --only check
  release VERSION --artifacts DIR --commit SHA
      Check the prepared VERSION's manifests and changelog, or, in the
      release workflow, verify the candidate artifacts in DIR against SHA
      and publish the GitHub release. Build, install and publish
      candidates with node tools/release/cli.mjs.";

fn gh() -> Command {
    let mut command = Command::new("gh");
    command.current_dir(package_root());
    command
}

fn parse(text: &str, what: &str) -> Result<Value> {
    serde_json::from_str(text)
        .map_err(|error| format!("GitHub returned invalid JSON for {what}: {error}"))
}

fn api(path: &str) -> Result<Value> {
    parse(
        &output(gh().args(["api", &format!("repos/{REPO}/{path}")]))?,
        path,
    )
}

/// `path` from the API, or `None` when GitHub answers 404.
fn api_optional(path: &str) -> Result<Option<Value>> {
    let mut command = gh();
    command.args(["api", &format!("repos/{REPO}/{path}")]);
    let result = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot start {}: {error}", describe(&command)))?;
    if result.status.success() {
        return parse(&String::from_utf8_lossy(&result.stdout), path).map(Some);
    }
    let error = String::from_utf8_lossy(&result.stderr);
    if error.contains("HTTP 404") {
        Ok(None)
    } else {
        Err(format!("Could not read {path}: {}", error.trim()))
    }
}

fn api_write(method: &str, path: &str, body: &Value, headers: &[&str]) -> Result<Value> {
    let mut command = gh();
    command.args(["api", &format!("repos/{REPO}/{path}"), "--method", method]);
    for header in headers {
        command.args(["-H", header]);
    }
    command.args(["--input", "-"]);
    parse(
        &run_with_input(&mut command, &body.to_string(), API_TIMEOUT)?,
        path,
    )
}

fn release_by_tag(tag: &str) -> Result<Option<Value>> {
    let pages = parse(
        &output(gh().args([
            "api",
            &format!("repos/{REPO}/releases?per_page=100"),
            "--paginate",
            "--slurp",
        ]))?,
        "releases",
    )?;
    Ok(pages
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flatten()
        .find(|release| release["tag_name"] == tag)
        .cloned())
}

/// The tag's commit, resolved through the commits API so annotated and
/// lightweight tags agree.
fn verify_tag(tag: &str, commit: &str) -> Result<()> {
    let found = api(&format!("commits/{}", tag.replace('/', "%2F")))?;
    if found["sha"] == commit {
        Ok(())
    } else {
        Err(format!("GitHub tag {tag} does not point to {commit}"))
    }
}

fn check_available_tag(tag: &str, commit: &str) -> Result<()> {
    match api_optional(&format!("git/ref/tags/{tag}"))? {
        Some(_) => verify_tag(tag, commit),
        None => Ok(()),
    }
}

/// A Linux archive to sign and its verified SHA-256.
type Signing = (PathBuf, String);

/// The files to publish and the Linux archives to sign, after checking
/// every candidate against `version` and `commit`.
fn candidate_files(
    root: &Path,
    version: &str,
    commit: &str,
) -> Result<(Vec<PathBuf>, Vec<Signing>)> {
    let found: BTreeSet<String> = fs::read_dir(root)
        .map_err(|error| format!("cannot list {}: {error}", root.display()))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    let wanted: BTreeSet<String> = TARGETS
        .iter()
        .map(|target| format!("testrun-{target}"))
        .collect();
    if found != wanted {
        return Err(format!(
            "Expected exactly {} platform artifacts from the Actions run",
            TARGETS.len()
        ));
    }
    let (mut assets, mut sign) = (Vec::new(), Vec::new());
    for target in TARGETS {
        let folder = root.join(format!("testrun-{target}"));
        let name = archive_name(version, target);
        let archive = folder.join(&name);
        let sha256 = digest(&archive)?;
        let candidate = read_json(&folder.join("candidate.json"))?;
        if candidate
            != json!({"version": version, "target": target, "commit": commit,
                "archive": name, "sha256": sha256})
        {
            return Err(format!("Unexpected build metadata for {name}"));
        }
        let checksum = folder.join(format!("{name}.sha256"));
        let recorded = fs::read_to_string(&checksum)
            .map_err(|error| format!("cannot read {}: {error}", checksum.display()))?;
        if recorded.trim() != format!("{sha256}  {name}") {
            return Err(format!("Checksum does not match {name}"));
        }
        let signature = folder.join(format!("{name}.ml-dsa-65.sig"));
        if fs::metadata(&signature)
            .map_err(|error| format!("cannot read {}: {error}", signature.display()))?
            .len()
            != 3309
        {
            return Err(format!("Missing ML-DSA-65 release signature for {name}"));
        }
        assets.extend([archive.clone(), checksum, signature]);
        if target.ends_with("-linux-gnu") {
            let sidecar = folder.join(format!("{name}.linux.json"));
            let verification = read_json(&sidecar)?;
            let architecture = if target.starts_with("aarch64") {
                "arm64"
            } else {
                "x64"
            };
            let checks = verification["startup_checks"].as_array();
            if verification["artifact_sha256"] != sha256
                || verification["product"] != "testrun"
                || verification["architecture"] != architecture
                || verification["glibc_ceiling"] != "2.35"
                || !checks.is_some_and(|checks| checks.iter().any(|check| check == MCP_CHECK))
            {
                return Err(format!("Missing Linux compatibility evidence for {name}"));
            }
            assets.extend([sidecar, signing::bundle_path(&archive)]);
            sign.push((archive, sha256));
        }
    }
    Ok((assets, sign))
}

// Hosted macOS jobs verify the Developer ID signature and Apple acceptance
// before upload. Bind that evidence to the candidate selected for publication.
fn verify_macos_candidates(root: &Path, version: &str, fingerprint: &str) -> Result<()> {
    let fingerprint = fingerprint.to_ascii_uppercase();
    if fingerprint.len() != 40 || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(
            "Set CANONIC_MACOS_SIGNING_FINGERPRINT to the trusted certificate fingerprint".into(),
        );
    }
    for target in TARGETS
        .iter()
        .filter(|target| target.ends_with("-apple-darwin"))
    {
        let folder = root.join(format!("testrun-{target}"));
        let evidence = read_json(&folder.join("macos-signing.json"))
            .map_err(|error| format!("Build a signed macOS candidate for {target}: {error}"))?;
        let archive = folder.join(archive_name(version, target));
        let notarization = evidence["notarizationId"].as_str().unwrap_or_default();
        if evidence.get("status").is_some()
            || evidence["fingerprint"] != fingerprint
            || evidence["sha256"] != digest(&archive)?
            || !notarization.split('-').map(str::len).eq([8, 4, 4, 4, 12])
            || !notarization
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        {
            return Err(format!("Invalid macOS signing evidence for {target}"));
        }
    }
    Ok(())
}

// The hosted Windows job verifies the Authenticode signature of every
// executable before upload. Bind that evidence to the selected candidate.
fn verify_windows_candidates(root: &Path, version: &str, publisher: &str) -> Result<()> {
    // 1.0 marks every Artifact Signing customer, so it identifies no publisher.
    let profile = publisher
        .strip_prefix("1.3.6.1.4.1.311.97.")
        .filter(|profile| *profile != "1.0" && profile.contains('.'))
        .is_some_and(|profile| {
            profile
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        });
    if !profile {
        return Err(
            "Set CANONIC_WINDOWS_SIGNING_PUBLISHER_ID to the trusted certificate profile identifier"
                .into(),
        );
    }
    for target in TARGETS
        .iter()
        .filter(|target| target.ends_with("-pc-windows-msvc"))
    {
        let folder = root.join(format!("testrun-{target}"));
        let evidence = read_json(&folder.join("windows-signing.json"))
            .map_err(|error| format!("Build a signed Windows candidate for {target}: {error}"))?;
        if evidence["publisherId"] != publisher
            || evidence["sha256"] != digest(&folder.join(archive_name(version, target)))?
        {
            return Err(format!("Invalid Windows signing evidence for {target}"));
        }
    }
    Ok(())
}

fn read_json(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("invalid {}: {error}", path.display()))
}

fn expected_assets(version: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for target in TARGETS {
        let archive = archive_name(version, target);
        names.insert(format!("{archive}.sha256"));
        names.insert(format!("{archive}.ml-dsa-65.sig"));
        if target.ends_with("-linux-gnu") {
            names.insert(format!("{archive}.linux.json"));
            names.insert(format!("{archive}.sigstore.json"));
        }
        names.insert(archive);
    }
    names
}

/// Checks a GitHub release's assets: every expected name once, uploaded,
/// with a digest, and the same digests as `expected` when given.
fn verify_assets(
    release: &Value,
    version: &str,
    expected: Option<&BTreeMap<String, String>>,
) -> Result<()> {
    let mut actual = BTreeMap::new();
    for asset in release["assets"].as_array().into_iter().flatten() {
        let name = asset["name"].as_str().unwrap_or_default().to_owned();
        let sha256 = asset["digest"]
            .as_str()
            .and_then(|value| value.strip_prefix("sha256:"))
            .filter(|value| lower_hex(value, 64));
        let Some(sha256) = sha256.filter(|_| asset["state"] == "uploaded") else {
            return Err(format!("Invalid GitHub release asset {name}"));
        };
        if actual.insert(name.clone(), sha256.to_owned()).is_some() {
            return Err(format!("Invalid GitHub release asset {name}"));
        }
    }
    let names: BTreeSet<String> = actual.keys().cloned().collect();
    if names != expected_assets(version) || expected.is_some_and(|expected| *expected != actual) {
        return Err(format!(
            "GitHub assets differ from the expected Testrun {version} release"
        ));
    }
    Ok(())
}

fn verify_published(
    release: &Value,
    version: &str,
    expected: Option<&BTreeMap<String, String>>,
) -> Result<()> {
    verify_assets(release, version, expected)?;
    if release["draft"] != false || release["prerelease"] != false {
        return Err(format!(
            "Testrun {version} is not published as a stable release"
        ));
    }
    Ok(())
}

/// Waits until GitHub's release list shows the `created` draft, which
/// `gh release upload` needs to find it.
fn wait_until_listed(
    created: Value,
    tag: &str,
    lookup: &dyn Fn() -> Result<Option<Value>>,
    sleep: &dyn Fn(Duration),
) -> Result<Value> {
    let mut delay = Duration::from_secs(1);
    for _ in 0..7 {
        if let Some(listed) = lookup()? {
            if listed["id"] != created["id"] {
                return Err(format!(
                    "GitHub lists another release for {tag}; inspect it before retrying"
                ));
            }
            return Ok(created);
        }
        sleep(delay);
        delay *= 2;
    }
    Err(format!(
        "GitHub has not listed the new draft for {tag}; rerun to resume with it"
    ))
}

fn create_draft(tag: &str, version: &str, commit: &str, notes: &str) -> Result<Value> {
    // The release list lags behind a new draft, so keep the created release
    // instead of searching for it.
    let created = api_write(
        "POST",
        "releases",
        &json!({"tag_name": tag, "target_commitish": commit, "name": format!("Testrun {version}"),
            "body": notes, "draft": true, "prerelease": false, "make_latest": "false"}),
        &[],
    )?;
    wait_until_listed(created, tag, &|| release_by_tag(tag), &std::thread::sleep)
}

fn publish(
    tag: &str,
    version: &str,
    commit: &str,
    notes: &str,
    assets: &[PathBuf],
    existing: Option<Value>,
) -> Result<Value> {
    let expected = asset_digests(assets)?;
    check_available_tag(tag, commit)?;
    let draft = match existing {
        Some(draft) => draft,
        None => create_draft(tag, version, commit, notes)?,
    };
    let missing = check_draft(&draft, commit, notes, &expected)?;
    let id = draft["id"]
        .as_u64()
        .ok_or("GitHub returned a release without an ID")?;
    if !missing.is_empty() {
        let files = assets.iter().filter(|path| {
            missing.contains(
                &path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            )
        });
        run(gh()
            .args(["release", "upload", tag])
            .args(files)
            .args(["--repo", REPO]))?;
    }
    let path = format!("releases/{id}");
    let fresh = api(&path)?;
    verify_draft_for_publish(&fresh, tag, version, commit, notes, &expected)?;
    check_available_tag(tag, commit)?;
    // Publish this draft by ID with the reviewed source and notes.
    let release = api_write(
        "PATCH",
        &path,
        &json!({"draft": false, "make_latest": "false", "target_commitish": commit, "body": notes}),
        &[],
    )?;
    if release["tag_name"] != tag {
        return Err(format!("GitHub did not publish the expected tag {tag}"));
    }
    verify_tag(tag, commit)?;
    verify_published(&release, version, Some(&expected))?;
    Ok(release)
}

fn verify_draft_for_publish(
    draft: &Value,
    tag: &str,
    version: &str,
    commit: &str,
    notes: &str,
    expected: &BTreeMap<String, String>,
) -> Result<()> {
    if draft["tag_name"] != tag {
        return Err(format!("The draft no longer has the expected tag {tag}"));
    }
    check_draft_source(draft, commit, notes)?;
    verify_assets(draft, version, Some(expected))
}

fn asset_digests(assets: &[PathBuf]) -> Result<BTreeMap<String, String>> {
    assets
        .iter()
        .map(|path| {
            let name = path
                .file_name()
                .ok_or("Expected a release asset filename")?;
            Ok((name.to_string_lossy().into_owned(), digest(path)?))
        })
        .collect()
}

/// Checks that `draft` matches the prepared release and that its uploaded
/// assets are the verified local files; returns the names still to upload.
fn check_draft(
    draft: &Value,
    commit: &str,
    notes: &str,
    expected: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>> {
    check_draft_source(draft, commit, notes)?;
    let mut missing: BTreeSet<String> = expected.keys().cloned().collect();
    for asset in draft["assets"].as_array().into_iter().flatten() {
        let name = asset["name"].as_str().unwrap_or_default();
        let matches = expected.get(name).is_some_and(|sha256| {
            asset["state"] == "uploaded" && asset["digest"] == format!("sha256:{sha256}")
        });
        if !matches || !missing.remove(name) {
            return Err(format!(
                "Draft asset {name} differs from the verified local file"
            ));
        }
    }
    Ok(missing)
}

fn check_draft_source(draft: &Value, commit: &str, notes: &str) -> Result<()> {
    let tag = draft["tag_name"].as_str().unwrap_or_default();
    if draft["draft"] != true
        || draft["prerelease"] != false
        || draft["target_commitish"] != commit
        || draft["body"].as_str().unwrap_or_default().trim() != notes.trim()
    {
        return Err(format!(
            "The draft for {tag} does not match the prepared commit and release notes"
        ));
    }
    Ok(())
}

/// Reuse a bundle uploaded before an interrupted publish. Its downloaded
/// bytes must match GitHub's digest, and `sign_artifact` verifies the signature.
fn restore_bundle(release: &Value, bundle: &Path) -> Result<()> {
    let name = bundle.file_name().ok_or("Expected a signature filename")?;
    let Some(asset) = release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|asset| asset["name"].as_str().is_some_and(|value| name == value))
    else {
        return Ok(());
    };
    let id = asset["id"]
        .as_u64()
        .ok_or("GitHub asset is missing an ID")?;
    let expected = asset["digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| lower_hex(digest, 64) && asset["state"] == "uploaded")
        .ok_or("GitHub signature bundle has no uploaded digest")?;
    if !bundle.exists() {
        let parent = bundle.parent().ok_or("The bundle needs a parent folder")?;
        let pending = tempfile::NamedTempFile::new_in(parent)
            .map_err(|error| format!("cannot stage the signature bundle: {error}"))?;
        let file = pending
            .reopen()
            .map_err(|error| format!("cannot open the signature bundle: {error}"))?;
        run(gh()
            .args([
                "api",
                "-H",
                "Accept: application/octet-stream",
                &format!("repos/{REPO}/releases/assets/{id}"),
            ])
            .stdout(file))?;
        if digest(pending.path())? != expected {
            return Err("Downloaded signature bundle differs from its GitHub digest".into());
        }
        pending
            .persist_noclobber(bundle)
            .map_err(|error| format!("cannot save the signature bundle: {error}"))?;
    } else if digest(bundle)? != expected {
        return Err("Local signature bundle differs from its GitHub digest".into());
    }
    Ok(())
}

fn hosted_publish(version: &str, commit: &str, artifacts: &Path) -> Result<()> {
    let package = package_root();
    if !lower_hex(commit, 40)
        || ![
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_REPOSITORY", REPO),
            ("GITHUB_EVENT_NAME", "workflow_dispatch"),
            ("GITHUB_REF", "refs/heads/main"),
        ]
        .iter()
        .all(|(name, expected)| std::env::var(name).as_deref() == Ok(*expected))
    {
        // The workflow's admission job has confirmed `commit` is on main;
        // the publish job checks it out, so its notes and manifests apply.
        return Err("Publish in the Testrun Release workflow dispatched from public main".into());
    }
    let checked_out = output(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&package),
    )?;
    if commit != checked_out {
        return Err("The checkout does not match the release dispatch SHA".into());
    }
    let notes = prepared_release(&package, version)?;
    let tag = format!("testrun/v{version}");
    check_available_tag(&tag, commit)?;
    let (assets, sign) = candidate_files(artifacts, version, commit)?;
    let fingerprint = std::env::var("CANONIC_MACOS_SIGNING_FINGERPRINT").unwrap_or_default();
    verify_macos_candidates(artifacts, version, &fingerprint)?;
    let publisher = std::env::var("CANONIC_WINDOWS_SIGNING_PUBLISHER_ID").unwrap_or_default();
    verify_windows_candidates(artifacts, version, &publisher)?;
    let existing = release_by_tag(&tag)?;
    if let Some(release) = &existing {
        if release["draft"] == true {
            check_draft_source(release, commit, &notes)?;
        } else {
            verify_tag(&tag, commit)?;
            verify_published(release, version, None)?;
        }
    }
    for (archive, sha256) in &sign {
        if let Some(release) = &existing {
            restore_bundle(release, &signing::bundle_path(archive))?;
        }
        signing::sign_artifact(archive, sha256)?;
    }
    if let Some(release) = existing
        .as_ref()
        .filter(|release| release["draft"] == false)
    {
        verify_published(release, version, Some(&asset_digests(&assets)?))?;
        println!(
            "Verified {}",
            release["html_url"].as_str().unwrap_or_default()
        );
        return Ok(());
    }
    let release = publish(&tag, version, commit, &notes, &assets, existing)?;
    println!(
        "Published {}",
        release["html_url"].as_str().unwrap_or_default()
    );
    Ok(())
}

/// `cargo xtask release VERSION --only check`, or
/// `cargo xtask release VERSION --artifacts DIR --commit SHA` in the
/// release workflow's publish job.
pub fn main(options: &Options) -> Result<()> {
    let [version] = &options.positional[..] else {
        return Err(format!("release needs VERSION\n\n{USAGE}"));
    };
    check_version(version)?;
    match (
        options.get("only"),
        options.get("artifacts"),
        options.get("commit"),
    ) {
        (Some("check"), None, None) => {
            prepared_release(&package_root(), version)?;
            println!("Testrun {version} manifests and changelog agree");
            Ok(())
        }
        (None, Some(artifacts), Some(commit)) => {
            hosted_publish(version, commit, Path::new(artifacts))
        }
        _ => Err(format!(
            "Use node tools/release/cli.mjs candidate|install|publish testrun\n\n{USAGE}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const VERSION: &str = "1.2.3";

    #[test]
    fn inherited_product_versions_resolve_only_the_workspace_version() {
        let inherited = "[package]\nname = \"canonic-testrun\"\nversion.workspace = true\n";
        assert!(declares(inherited, VERSION, Some(VERSION)).unwrap());
        assert!(!declares(inherited, VERSION, Some("1.2.4")).unwrap());
        assert!(!declares(inherited, VERSION, None).unwrap());
        assert!(
            !declares(
                &inherited.replace("canonic-testrun", "acme"),
                VERSION,
                Some(VERSION)
            )
            .unwrap()
        );
    }

    fn commit() -> String {
        "b".repeat(40)
    }

    #[test]
    fn prepared_release_requires_the_workspace_manifest() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("crates/testrun")).unwrap();
        fs::write(
            root.path().join("crates/testrun/Cargo.toml"),
            "[package]\nname=\"canonic-testrun\"\nversion=\"1.2.3\"\n",
        )
        .unwrap();
        fs::write(
            root.path().join("Cargo.lock"),
            "[[package]]\nname=\"canonic-testrun\"\nversion=\"1.2.3\"\n",
        )
        .unwrap();
        fs::write(root.path().join("CHANGELOG.md"), "## 1.2.3\n- Notes\n").unwrap();
        let error = prepared_release(root.path(), VERSION).unwrap_err();
        assert!(error.contains("cannot read Cargo.toml"), "{error}");
    }

    #[test]
    fn a_prepared_release_needs_the_version_in_both_manifests_and_one_changelog_entry() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("Cargo.toml"), "[workspace]\n").unwrap();
        let manifest = "name = \"canonic-testrun\"\nversion = \"1.2.3\"\n";
        fs::create_dir_all(root.path().join("crates/testrun")).unwrap();
        fs::write(
            root.path().join("crates/testrun/Cargo.toml"),
            format!("[package]\n{manifest}"),
        )
        .unwrap();
        fs::write(
            root.path().join("Cargo.lock"),
            format!("[[package]]\nname = \"acme\"\nversion = \"9.9.9\"\n\n[[package]]\n{manifest}"),
        )
        .unwrap();
        fs::write(
            root.path().join("CHANGELOG.md"),
            "# Changelog\n\n## 1.2.3\n- Notes\n\n## 1.2.2\n- Older\n",
        )
        .unwrap();
        assert_eq!(prepared_release(root.path(), VERSION).unwrap(), "- Notes\n");
        let error = prepared_release(root.path(), "1.2.4").unwrap_err();
        assert!(
            error.contains("crates/testrun/Cargo.toml does not declare testrun 1.2.4"),
            "{error}"
        );
        let error = prepared_release(root.path(), "01.2.3").unwrap_err();
        assert!(error.contains("stable version"), "{error}");
        fs::write(
            root.path().join("CHANGELOG.md"),
            "## 1.2.3\n\n## 1.2.2\n- x\n",
        )
        .unwrap();
        let error = prepared_release(root.path(), VERSION).unwrap_err();
        assert!(error.contains("empty"), "{error}");
    }

    /// One downloaded artifact folder per target, as the workflow uploads them.
    fn fake_candidates(root: &Path) {
        for target in TARGETS {
            let folder = root.join(format!("testrun-{target}"));
            fs::create_dir(&folder).unwrap();
            let name = archive_name(VERSION, target);
            let archive = folder.join(&name);
            fs::write(&archive, target.as_bytes()).unwrap();
            let sha256 = digest(&archive).unwrap();
            fs::write(
                folder.join("candidate.json"),
                json!({"commit": commit(), "version": VERSION, "target": target,
                    "archive": name, "sha256": sha256})
                .to_string(),
            )
            .unwrap();
            fs::write(
                folder.join(format!("{name}.sha256")),
                format!("{sha256}  {name}\n"),
            )
            .unwrap();
            fs::write(folder.join(format!("{name}.ml-dsa-65.sig")), vec![0; 3309]).unwrap();
            if target.ends_with("-linux-gnu") {
                let architecture = if target.starts_with("aarch64") {
                    "arm64"
                } else {
                    "x64"
                };
                fs::write(
                    folder.join(format!("{name}.linux.json")),
                    json!({"product": "testrun", "artifact_sha256": sha256, "glibc_ceiling": "2.35",
                        "architecture": architecture,
                        "startup_checks": ["testrun --version", MCP_CHECK]})
                    .to_string(),
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn requires_every_archive_and_signs_only_linux_with_its_evidence() {
        let root = tempfile::tempdir().unwrap();
        fake_candidates(root.path());
        let (assets, sign) = candidate_files(root.path(), VERSION, &commit()).unwrap();
        let names: BTreeSet<String> = assets
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, expected_assets(VERSION));
        assert_eq!(sign.len(), 2);
        assert!(
            sign.iter()
                .all(|(archive, _)| archive.to_string_lossy().ends_with("-linux-gnu.tar.gz"))
        );

        let error = candidate_files(root.path(), VERSION, &"c".repeat(40)).unwrap_err();
        assert!(error.contains("Unexpected build metadata"), "{error}");

        let name = archive_name(VERSION, "aarch64-unknown-linux-gnu");
        let sidecar = root
            .path()
            .join("testrun-aarch64-unknown-linux-gnu")
            .join(format!("{name}.linux.json"));
        let mut evidence = read_json(&sidecar).unwrap();
        evidence["startup_checks"] = json!(["testrun --version"]);
        fs::write(&sidecar, evidence.to_string()).unwrap();
        let error = candidate_files(root.path(), VERSION, &commit()).unwrap_err();
        assert!(
            error.contains("Missing Linux compatibility evidence"),
            "{error}"
        );

        fs::remove_dir_all(root.path().join("testrun-x86_64-apple-darwin")).unwrap();
        let error = candidate_files(root.path(), VERSION, &commit()).unwrap_err();
        assert!(error.contains("Expected exactly 6"), "{error}");
    }

    #[test]
    fn a_new_draft_is_kept_once_github_lists_it() {
        let created = json!({"id": 7, "draft": true});
        let calls = RefCell::new(0);
        let slept = RefCell::new(Vec::new());
        let lookup = || {
            *calls.borrow_mut() += 1;
            Ok((*calls.borrow() == 3).then(|| json!({"id": 7})))
        };
        let sleep = |delay: Duration| slept.borrow_mut().push(delay.as_secs());
        let kept = wait_until_listed(created.clone(), "testrun/v1.2.3", &lookup, &sleep).unwrap();
        assert_eq!(kept, created);
        assert_eq!(*slept.borrow(), [1, 2]);

        let other = || Ok(Some(json!({"id": 8})));
        let error =
            wait_until_listed(created.clone(), "testrun/v1.2.3", &other, &|_| {}).unwrap_err();
        assert!(error.contains("lists another release"), "{error}");

        let never = || Ok(None);
        let error = wait_until_listed(created, "testrun/v1.2.3", &never, &|_| {}).unwrap_err();
        assert!(error.contains("rerun to resume"), "{error}");
    }

    #[test]
    fn a_draft_asset_that_differs_from_the_verified_file_stops_publication() {
        let expected = BTreeMap::from([
            ("a.tar.gz".to_owned(), "a".repeat(64)),
            ("a.tar.gz.sha256".to_owned(), "c".repeat(64)),
        ]);
        let mut draft = json!({"tag_name": "testrun/v1.2.3", "draft": true, "prerelease": false,
            "target_commitish": commit(), "body": "Notes\n",
            "assets": [{"name": "a.tar.gz", "state": "uploaded", "digest": format!("sha256:{}", "a".repeat(64))}]});
        let missing = check_draft(&draft, &commit(), "Notes", &expected).unwrap();
        assert_eq!(missing, BTreeSet::from(["a.tar.gz.sha256".to_owned()]));

        let duplicate = draft["assets"][0].clone();
        draft["assets"].as_array_mut().unwrap().push(duplicate);
        assert!(check_draft(&draft, &commit(), "Notes", &expected).is_err());
        draft["assets"].as_array_mut().unwrap().pop();

        draft["assets"][0]["digest"] = json!(format!("sha256:{}", "b".repeat(64)));
        let error = check_draft(&draft, &commit(), "Notes", &expected).unwrap_err();
        assert!(
            error.contains("differs from the verified local file"),
            "{error}"
        );

        draft["body"] = json!("Other notes");
        let error = check_draft(&draft, &commit(), "Notes", &expected).unwrap_err();
        assert!(
            error.contains("does not match the prepared commit"),
            "{error}"
        );
    }

    #[test]
    fn a_fresh_draft_must_still_match_before_promotion() {
        let digest = "a".repeat(64);
        let expected: BTreeMap<_, _> = expected_assets(VERSION)
            .into_iter()
            .map(|name| (name, digest.clone()))
            .collect();
        let assets: Vec<_> = expected.iter()
            .map(|(name, sha256)| json!({"name": name, "state": "uploaded", "digest": format!("sha256:{sha256}")}))
            .collect();
        let tag = "testrun/v1.2.3";
        let draft = json!({"tag_name": tag, "draft": true, "prerelease": false,
            "target_commitish": commit(), "body": "Notes", "assets": assets});
        let verify = |draft: &Value| {
            verify_draft_for_publish(draft, tag, VERSION, &commit(), "Notes", &expected)
        };
        verify(&draft).unwrap();
        for (field, value) in [
            ("body", json!("Edited notes")),
            ("target_commitish", json!("c".repeat(40))),
            ("tag_name", json!("testrun/v1.2.4")),
            ("draft", json!(false)),
        ] {
            let mut changed = draft.clone();
            changed[field] = value;
            assert!(verify(&changed).is_err(), "changed {field}");
        }
    }

    #[test]
    fn local_release_modes_point_to_the_workflow_before_remote_access() {
        let guide = "node tools/release/cli.mjs";
        for (args, error) in [
            (&["1.2.3"][..], guide),
            (&["1.2.3", "--only", "build"][..], guide),
            (&["1.2.3", "--artifacts", "acme"][..], guide),
            (
                &[
                    "1.2.3",
                    "--artifacts",
                    "acme",
                    "--commit",
                    "abc",
                    "--only",
                    "check",
                ][..],
                guide,
            ),
            (
                &["1.2.3\n", "--only", "check"][..],
                "Expected a stable version",
            ),
        ] {
            let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
            let options = Options::parse(&args, &["only", "artifacts", "commit"]).unwrap();
            assert!(main(&options).unwrap_err().contains(error));
        }
    }

    #[test]
    fn a_published_release_needs_every_asset_and_no_draft_flag() {
        let assets: Vec<Value> = expected_assets(VERSION)
            .into_iter()
            .map(|name| json!({"name": name, "state": "uploaded", "digest": format!("sha256:{}", "a".repeat(64))}))
            .collect();
        let mut release = json!({"draft": false, "prerelease": false, "assets": assets});
        verify_published(&release, VERSION, None).unwrap();
        release["draft"] = json!(true);
        assert!(
            verify_published(&release, VERSION, None)
                .unwrap_err()
                .contains("not published")
        );
        release["draft"] = json!(false);
        release["assets"].as_array_mut().unwrap().pop();
        assert!(
            verify_published(&release, VERSION, None)
                .unwrap_err()
                .contains("differ")
        );
    }
}
