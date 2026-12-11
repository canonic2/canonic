//! `cargo xtask release VERSION`: build Hub's release candidates in the
//! Hub Release workflow, check them and sign the Linux archives here, and
//! publish the GitHub release. The signing key never leaves this machine.
//!
//! Progress is kept in `dist/release/VERSION/run.json`, so rerunning the
//! same command resumes the saved Actions run and an existing draft.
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
const WORKFLOWS: &[&str] = &["cd-hub.yml"];
const MCP_CHECK: &str = "hub MCP catalog";
/// The `canonic-hub` crate manifest, which declares the product version.
const HUB_MANIFEST: &str = "crates/hub/Cargo.toml";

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

/// Whether a Cargo.toml or Cargo.lock declares `canonic-hub` at `version`.
fn declares(manifest: &str, version: &str) -> Result<bool> {
    let document: toml_edit::DocumentMut = manifest
        .parse()
        .map_err(|error| format!("invalid TOML: {error}"))?;
    let matches = |table: &toml_edit::Table| {
        table.get("name").and_then(toml_edit::Item::as_str) == Some("canonic-hub")
            && table.get("version").and_then(toml_edit::Item::as_str) == Some(version)
    };
    Ok(match document.get("package") {
        Some(toml_edit::Item::Table(table)) => matches(table),
        Some(toml_edit::Item::ArrayOfTables(tables)) => tables.iter().any(matches),
        _ => false,
    })
}

/// Checks that crates/hub/Cargo.toml, Cargo.lock and CHANGELOG.md in
/// `package` are prepared for `version`, and returns its release notes.
fn prepared_release(package: &Path, version: &str) -> Result<String> {
    check_version(version)?;
    for manifest in [HUB_MANIFEST, "Cargo.lock"] {
        let text = fs::read_to_string(package.join(manifest))
            .map_err(|error| format!("cannot read {manifest}: {error}"))?;
        if !declares(&text, version).map_err(|error| format!("{manifest}: {error}"))? {
            return Err(format!("{manifest} does not declare hub {version}"));
        }
    }
    let changelog = fs::read_to_string(package.join("CHANGELOG.md"))
        .map_err(|error| format!("cannot read CHANGELOG.md: {error}"))?;
    release_notes(&changelog, version)
}
const API_TIMEOUT: Duration = Duration::from_secs(120);

pub const USAGE: &str = "\
  release VERSION [--only check|build] [--run-id ID]
  release VERSION --artifacts DIR --commit SHA
      Check the prepared VERSION, build its candidates in the Hub Release
      workflow on public main, sign the Linux archives with Cosign and
      publish the GitHub release. Rerun to resume. --only check checks the
      manifests and changelog; --only build stops after checking the
      candidates; --run-id resumes an Actions run that was not saved.";

fn gh() -> Command {
    let mut command = Command::new("gh");
    // Discard Cargo's fixture settings so gh can find the operator's login.
    crate::without_test_environment(&mut command);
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

fn api_post(path: &str, body: &Value, headers: &[&str]) -> Result<Value> {
    let mut command = gh();
    command.args(["api", &format!("repos/{REPO}/{path}"), "--method", "POST"]);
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

/// The release notes for `version` as committed at `commit` on GitHub.
fn committed_notes(commit: &str, version: &str) -> Result<String> {
    if !lower_hex(commit, 40) {
        return Err("Expected a full public commit SHA".into());
    }
    let folder = tempfile::Builder::new()
        .prefix("hub-notes-")
        .tempdir()
        .map_err(|error| format!("cannot create a work folder: {error}"))?;
    fs::create_dir_all(folder.path().join("crates/hub"))
        .map_err(|error| format!("cannot create a work folder: {error}"))?;
    for name in [HUB_MANIFEST, "Cargo.lock", "CHANGELOG.md"] {
        let text = output(gh().args([
            "api",
            "-H",
            "Accept: application/vnd.github.raw",
            &format!("repos/{REPO}/contents/packages/hub/{name}?ref={commit}"),
        ]))?;
        fs::write(folder.path().join(name), format!("{text}\n"))
            .map_err(|error| format!("cannot save the committed {name}: {error}"))?;
    }
    prepared_release(folder.path(), version)
}

fn dispatch(version: &str, commit: &str, publish: bool) -> Result<u64> {
    let body = json!({"ref": "main", "inputs": {"version": version, "commit": commit, "publish": publish}});
    let reply = api_post(
        &format!("actions/workflows/{}/dispatches", WORKFLOWS[0]),
        &body,
        &["X-GitHub-Api-Version: 2026-03-10"],
    )?;
    reply["workflow_run_id"]
        .as_u64()
        .ok_or_else(|| "GitHub did not return the dispatched run".into())
}

fn matches_run(run: &Value, commit: &str) -> bool {
    let path = run["path"].as_str().unwrap_or_default();
    let path = path.split('@').next().unwrap_or_default();
    run["head_sha"] == commit
        && run["head_branch"] == "main"
        && run["event"] == "workflow_dispatch"
        && run["head_repository"]["full_name"] == REPO
        && WORKFLOWS
            .iter()
            .any(|name| path == format!(".github/workflows/{name}"))
}

fn wait_for_run(id: u64, run_value: Value) -> Result<()> {
    println!(
        "Actions build {}",
        run_value["html_url"].as_str().unwrap_or_default()
    );
    let mut current = run_value;
    if current["status"] != "completed" {
        run(gh().args([
            "run",
            "watch",
            &id.to_string(),
            "--exit-status",
            "--repo",
            REPO,
        ]))?;
        current = api(&format!("actions/runs/{id}"))?;
    }
    if current["conclusion"] == "success" {
        Ok(())
    } else {
        Err(format!(
            "Actions build {id} failed. Inspect and rerun failed jobs before resuming"
        ))
    }
}

/// Dispatches or resumes the build for `commit` and returns its downloaded
/// artifacts folder.
fn build(
    version: &str,
    commit: &str,
    work: &Path,
    run_id: Option<u64>,
    publish: bool,
) -> Result<PathBuf> {
    let state = work.join("run.json");
    let saved = read_state(&state)?;
    let id = match (&saved, run_id) {
        (Some((saved_commit, saved_run)), requested)
            if saved_commit == commit && requested.is_none_or(|id| id == *saved_run) =>
        {
            *saved_run
        }
        (Some(_), _) => {
            return Err(format!(
                "{} records another build; inspect it before starting over",
                state.display()
            ));
        }
        (None, Some(id)) => id,
        (None, None) => dispatch(version, commit, publish)?,
    };
    let run_value = api(&format!("actions/runs/{id}"))?;
    if !matches_run(&run_value, commit) {
        return Err("The Actions run does not match the prepared public commit".into());
    }
    if saved.is_none() {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&state)
            .and_then(|mut file| {
                std::io::Write::write_all(
                    &mut file,
                    json!({"commit": commit, "run": id}).to_string().as_bytes(),
                )
            })
            .map_err(|error| format!("cannot save {}: {error}", state.display()))?;
    }
    wait_for_run(id, run_value)?;
    let artifacts = work.join("artifacts");
    if !artifacts.exists() {
        let download = tempfile::Builder::new()
            .prefix("download-")
            .tempdir_in(work)
            .map_err(|error| format!("cannot create a download folder: {error}"))?;
        let downloaded = download.path().join("artifacts");
        run(gh()
            .args([
                "run",
                "download",
                &id.to_string(),
                "--pattern",
                "hub-*",
                "--dir",
            ])
            .arg(&downloaded)
            .args(["--repo", REPO]))?;
        fs::rename(&downloaded, &artifacts)
            .map_err(|error| format!("cannot keep the downloaded artifacts: {error}"))?;
    }
    Ok(artifacts)
}

fn read_state(state: &Path) -> Result<Option<(String, u64)>> {
    if !state.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(state)
        .map_err(|error| format!("cannot read {}: {error}", state.display()))?;
    let value = parse(&text, "run.json")?;
    match (value["commit"].as_str(), value["run"].as_u64()) {
        (Some(commit), Some(id)) => Ok(Some((commit.to_owned(), id))),
        _ => Err(format!("{} is not a saved release run", state.display())),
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
        .map(|target| format!("hub-{target}"))
        .collect();
    if found != wanted {
        return Err(format!(
            "Expected exactly {} platform artifacts from the Actions run",
            TARGETS.len()
        ));
    }
    let (mut assets, mut sign) = (Vec::new(), Vec::new());
    for target in TARGETS {
        let folder = root.join(format!("hub-{target}"));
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
        assets.extend([archive.clone(), checksum]);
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
                || verification["product"] != "hub"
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
        let folder = root.join(format!("hub-{target}"));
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
            "GitHub assets differ from the expected Hub {version} release"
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
            "Hub {version} is not published as a stable release"
        ));
    }
    Ok(())
}

/// Waits until GitHub's release list shows the `created` draft, which
/// `gh release upload` and `edit` need to find it.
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
    let created = api_post(
        "releases",
        &json!({"tag_name": tag, "target_commitish": commit, "name": format!("Hub {version}"),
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
    let mut expected = BTreeMap::new();
    for path in assets {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        expected.insert(name.into_owned(), digest(path)?);
    }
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
    verify_assets(&api(&format!("releases/{id}"))?, version, Some(&expected))?;
    run(gh().args([
        "release",
        "edit",
        tag,
        "--draft=false",
        "--latest=false",
        "--repo",
        REPO,
    ]))?;
    let release = api(&format!("releases/{id}"))?;
    verify_tag(tag, commit)?;
    verify_published(&release, version, Some(&expected))?;
    Ok(release)
}

/// Checks that `draft` matches the prepared release and that its uploaded
/// assets are the verified local files; returns the names still to upload.
fn check_draft(
    draft: &Value,
    commit: &str,
    notes: &str,
    expected: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>> {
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
    let mut missing: BTreeSet<String> = expected.keys().cloned().collect();
    for asset in draft["assets"].as_array().into_iter().flatten() {
        let name = asset["name"].as_str().unwrap_or_default();
        let matches = expected.get(name).is_some_and(|sha256| {
            asset["state"] == "uploaded" && asset["digest"] == format!("sha256:{sha256}")
        });
        if !matches {
            return Err(format!(
                "Draft asset {name} differs from the verified local file"
            ));
        }
        missing.remove(name);
    }
    Ok(missing)
}

fn publish_candidates(tag: &str, version: &str, commit: &str, directory: &Path) -> Result<()> {
    let notes = committed_notes(commit, version)?;
    let existing = release_by_tag(tag)?;
    let (assets, sign) = candidate_files(directory, version, commit)?;
    let fingerprint = std::env::var("CANONIC_MACOS_SIGNING_FINGERPRINT").unwrap_or_default();
    verify_macos_candidates(directory, version, &fingerprint)?;
    if let Some(current) = existing
        .as_ref()
        .filter(|release| release["draft"] == false)
    {
        verify_published(current, version, None)?;
        verify_tag(tag, commit)?;
        return Ok(());
    }
    if sign
        .iter()
        .all(|(archive, _)| signing::bundle_path(archive).exists())
    {
        signing::check_verify()?;
    } else {
        signing::check()?;
    }
    for (archive, sha256) in &sign {
        let bundle = signing::bundle_path(archive);
        if !bundle.exists()
            && let Some(asset) = existing.as_ref().and_then(|draft| {
                draft["assets"].as_array()?.iter().find(|asset| {
                    asset["name"].as_str() == bundle.file_name().and_then(|name| name.to_str())
                })
            })
        {
            let id = asset["id"].as_u64().ok_or("Invalid draft asset ID")?;
            run(gh()
                .args([
                    "api",
                    "-H",
                    "Accept: application/octet-stream",
                    &format!("repos/{REPO}/releases/assets/{id}"),
                ])
                .stdout(fs::File::create(&bundle).map_err(|error| error.to_string())?))?;
        }
        signing::sign_artifact(archive, sha256)?;
    }
    let release = publish(tag, version, commit, &notes, &assets, existing)?;
    println!(
        "Published {}",
        release["html_url"].as_str().unwrap_or_default()
    );
    Ok(())
}

/// `cargo xtask release VERSION [--only check|build] [--run-id ID]`.
pub fn main(options: &Options) -> Result<()> {
    let [version] = &options.positional[..] else {
        return Err(format!("release needs VERSION\n\n{USAGE}"));
    };
    let only = options.get("only");
    if !matches!(only, None | Some("check" | "build")) {
        return Err(format!("--only must be check or build\n\n{USAGE}"));
    }
    let run_id = options
        .get("run-id")
        .map(|id| {
            id.parse::<u64>()
                .map_err(|_| format!("--run-id needs a run number, not {id}"))
        })
        .transpose()?;
    check_version(version)?;
    let package = package_root();
    if only == Some("check") {
        prepared_release(&package, version)?;
        println!("Hub {version} manifests and changelog agree");
        return Ok(());
    }
    let tag = format!("hub/v{version}");
    if let Some(directory) = options.get("artifacts") {
        if only.is_some() || run_id.is_some() {
            return Err("--artifacts cannot be combined with --only or --run-id".into());
        }
        let commit = options
            .get("commit")
            .ok_or("--artifacts requires --commit")?;
        return publish_candidates(&tag, version, commit, Path::new(directory));
    }
    if options.get("commit").is_some() {
        return Err("--commit requires --artifacts".into());
    }
    if let Some(current) = release_by_tag(&tag)?.filter(|release| release["draft"] == false) {
        verify_published(&current, version, None)?;
        verify_tag(
            &tag,
            current["target_commitish"].as_str().unwrap_or_default(),
        )?;
        println!(
            "Verified existing release {}",
            current["html_url"].as_str().unwrap_or_default()
        );
        return Ok(());
    }
    let work = package.join("dist/release").join(version);
    let work = if only == Some("build") {
        work.join("build-only")
    } else {
        work
    };
    fs::create_dir_all(&work)
        .map_err(|error| format!("cannot create {}: {error}", work.display()))?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(work.join("lock"))
        .map_err(|error| format!("cannot open the release lock: {error}"))?;
    lock.try_lock()
        .map_err(|_| format!("Another Hub {version} release is running"))?;
    let commit = match (read_state(&work.join("run.json"))?, run_id) {
        (Some((commit, _)), _) => commit,
        (None, Some(id)) => api(&format!("actions/runs/{id}"))?["head_sha"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        (None, None) => api("git/ref/heads/main")?["object"]["sha"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    };
    check_available_tag(&tag, &commit)?;
    committed_notes(&commit, version)?;
    let artifacts = build(version, &commit, &work, run_id, only.is_none())?;
    candidate_files(&artifacts, version, &commit)?;
    println!(
        "Verified all {} build candidates in {}",
        TARGETS.len(),
        artifacts.display()
    );
    if only == Some("build") {
        return Ok(());
    }
    let release = release_by_tag(&tag)?.ok_or("The Actions run did not publish the release")?;
    verify_published(&release, version, None)?;
    verify_tag(&tag, &commit)?;
    println!(
        "Published {}",
        release["html_url"].as_str().unwrap_or_default()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const VERSION: &str = "1.2.3";

    #[test]
    fn github_cli_uses_operator_login_configuration() {
        let command = gh();
        for key in ["XDG_CONFIG_HOME", "GIT_CONFIG_GLOBAL"] {
            assert_eq!(
                command.get_envs().find(|(name, _)| *name == key),
                Some((std::ffi::OsStr::new(key), None))
            );
        }
        assert!(!command.get_envs().any(|(name, _)| name == "GH_CONFIG_DIR"));
    }

    fn commit() -> String {
        "b".repeat(40)
    }

    #[test]
    fn a_prepared_release_needs_the_version_in_both_manifests_and_one_changelog_entry() {
        let root = tempfile::tempdir().unwrap();
        let manifest = "name = \"canonic-hub\"\nversion = \"1.2.3\"\n";
        fs::create_dir_all(root.path().join("crates/hub")).unwrap();
        fs::write(
            root.path().join(HUB_MANIFEST),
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
            error.contains("crates/hub/Cargo.toml does not declare hub 1.2.4"),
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
            let folder = root.join(format!("hub-{target}"));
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
            if target.ends_with("-linux-gnu") {
                let architecture = if target.starts_with("aarch64") {
                    "arm64"
                } else {
                    "x64"
                };
                fs::write(
                    folder.join(format!("{name}.linux.json")),
                    json!({"product": "hub", "artifact_sha256": sha256, "glibc_ceiling": "2.35",
                        "architecture": architecture,
                        "startup_checks": ["hub --version", MCP_CHECK]})
                    .to_string(),
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn publishing_requires_notarized_macos_candidates_for_the_trusted_identity() {
        let root = tempfile::tempdir().unwrap();
        fake_candidates(root.path());
        let fingerprint = "A".repeat(40);
        let verify = |pin: &str| verify_macos_candidates(root.path(), VERSION, pin);
        assert!(
            verify(&fingerprint)
                .unwrap_err()
                .contains("Build a signed macOS candidate")
        );
        for target in ["aarch64-apple-darwin", "x86_64-apple-darwin"] {
            let folder = root.path().join(format!("hub-{target}"));
            let sha256 = digest(&folder.join(archive_name(VERSION, target))).unwrap();
            fs::write(
                folder.join("macos-signing.json"),
                json!({"fingerprint": fingerprint, "sha256": sha256,
                    "notarizationId": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"})
                .to_string(),
            )
            .unwrap();
        }
        verify(&fingerprint.to_ascii_lowercase()).unwrap();
        assert!(verify(&"B".repeat(40)).is_err());
        fs::write(
            root.path()
                .join("hub-x86_64-apple-darwin")
                .join(archive_name(VERSION, "x86_64-apple-darwin")),
            "another build",
        )
        .unwrap();
        assert!(
            verify(&fingerprint)
                .unwrap_err()
                .contains("Invalid macOS signing evidence")
        );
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
        for windows in [
            "hub-1.2.3-aarch64-pc-windows-msvc.zip",
            "hub-1.2.3-x86_64-pc-windows-msvc.zip",
        ] {
            assert!(names.contains(windows), "{names:?}");
        }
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
            .join("hub-aarch64-unknown-linux-gnu")
            .join(format!("{name}.linux.json"));
        let mut evidence = read_json(&sidecar).unwrap();
        evidence["startup_checks"] = json!(["hub --version"]);
        fs::write(&sidecar, evidence.to_string()).unwrap();
        let error = candidate_files(root.path(), VERSION, &commit()).unwrap_err();
        assert!(
            error.contains("Missing Linux compatibility evidence"),
            "{error}"
        );

        fs::remove_dir_all(root.path().join("hub-x86_64-apple-darwin")).unwrap();
        let error = candidate_files(root.path(), VERSION, &commit()).unwrap_err();
        let expected = format!("Expected exactly {} platform artifacts", TARGETS.len());
        assert!(error.contains(&expected), "{error}");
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
        let kept = wait_until_listed(created.clone(), "hub/v1.2.3", &lookup, &sleep).unwrap();
        assert_eq!(kept, created);
        assert_eq!(*slept.borrow(), [1, 2]);

        let other = || Ok(Some(json!({"id": 8})));
        let error = wait_until_listed(created.clone(), "hub/v1.2.3", &other, &|_| {}).unwrap_err();
        assert!(error.contains("lists another release"), "{error}");

        let never = || Ok(None);
        let error = wait_until_listed(created, "hub/v1.2.3", &never, &|_| {}).unwrap_err();
        assert!(error.contains("rerun to resume"), "{error}");
    }

    #[test]
    fn a_draft_asset_that_differs_from_the_verified_file_stops_publication() {
        let expected = BTreeMap::from([
            ("a.tar.gz".to_owned(), "a".repeat(64)),
            ("a.tar.gz.sha256".to_owned(), "c".repeat(64)),
        ]);
        let mut draft = json!({"tag_name": "hub/v1.2.3", "draft": true, "prerelease": false,
            "target_commitish": commit(), "body": "Notes\n",
            "assets": [{"name": "a.tar.gz", "state": "uploaded", "digest": format!("sha256:{}", "a".repeat(64))}]});
        let missing = check_draft(&draft, &commit(), "Notes", &expected).unwrap();
        assert_eq!(missing, BTreeSet::from(["a.tar.gz.sha256".to_owned()]));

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

    #[test]
    fn resumes_only_runs_of_the_release_workflow_for_the_commit() {
        let run = |workflow: &str| {
            json!({"head_sha": commit(), "head_branch": "main", "event": "workflow_dispatch",
                "head_repository": {"full_name": REPO},
                "path": format!(".github/workflows/{workflow}@refs/heads/main")})
        };
        assert!(matches_run(&run("cd-hub.yml"), &commit()));
        assert!(!matches_run(&run("cd-shield.yml"), &commit()));
        assert!(!matches_run(&run("cd-testrun.yml"), &commit()));
        assert!(!matches_run(&run("cd-hub.yml"), &"c".repeat(40)));
    }
}
