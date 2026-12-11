//! `cargo xtask release VERSION`: build Shield's release candidates in the
//! Shield Release workflow, which signs the Linux archives and publishes the
//! verified GitHub release. The signing key remains in Azure Key Vault.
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
use crate::process::{describe, output, run, run_with_input};
use crate::release::{self, TARGETS, archive_name, check_version, prepared_release};
use crate::{Options, Result, package_root, signing};

const REPO: &str = "canonic2/canonic";
/// The release workflow, then its earlier name, so older runs still resume.
const WORKFLOWS: &[&str] = &["cd-shield.yml", "shield-release.yml"];
const MCP_CHECK: &str = "shield skills-only MCP initialize";
const API_TIMEOUT: Duration = Duration::from_secs(120);

pub const USAGE: &str = "\
  release VERSION [--only check|build] [--run-id ID]
      Check the prepared VERSION, build its candidates in the Shield Release
      workflow on public main, and verify the published GitHub release.
      Rerun to resume. --only check checks the
      manifests and changelog; --only build stops after checking the
      candidates; --run-id resumes an Actions run that was not saved.
  release VERSION --artifacts DIR --commit SHA
      Sign verified Linux archives and publish the release from Actions.";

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
        .prefix("shield-notes-")
        .tempdir()
        .map_err(|error| format!("cannot create a work folder: {error}"))?;
    for name in ["Cargo.toml", "Cargo.lock", "CHANGELOG.md"] {
        let text = output(gh().args([
            "api",
            "-H",
            "Accept: application/vnd.github.raw",
            &format!("repos/{REPO}/contents/packages/shield/{name}?ref={commit}"),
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
    keep_artifacts(work, |folder| download_run(id, folder))
}

/// Downloads run `id`'s `shield-*` artifacts into `folder`.
fn download_run(id: u64, folder: &Path) -> Result<()> {
    run(gh()
        .args([
            "run",
            "download",
            &id.to_string(),
            "--pattern",
            "shield-*",
            "--dir",
        ])
        .arg(folder)
        .args(["--repo", REPO]))
}

/// Downloads saved run `id` for a published release, after checking that it
/// built `commit` and succeeded.
fn download_saved_run(id: u64, commit: &str, folder: &Path) -> Result<()> {
    let run_value = api(&format!("actions/runs/{id}"))?;
    if !matches_run(&run_value, commit) {
        return Err("The saved Actions run does not match its public commit".into());
    }
    wait_for_run(id, run_value)?;
    download_run(id, folder).map_err(|error| {
        format!(
            "{error}\nIf the run's artifacts expired, remove run.json from the release \
             folder to check only the published asset names and states"
        )
    })
}

/// `work/artifacts`, filled by `download` through a temporary folder when it
/// is missing, so an interrupted download leaves no partial artifacts.
fn keep_artifacts(work: &Path, download: impl FnOnce(&Path) -> Result<()>) -> Result<PathBuf> {
    let artifacts = work.join("artifacts");
    if !artifacts.exists() {
        let folder = tempfile::Builder::new()
            .prefix("download-")
            .tempdir_in(work)
            .map_err(|error| format!("cannot create a download folder: {error}"))?;
        let downloaded = folder.path().join("artifacts");
        download(&downloaded)?;
        fs::rename(&downloaded, &artifacts)
            .map_err(|error| format!("cannot keep the downloaded artifacts: {error}"))?;
    }
    Ok(artifacts)
}

/// Holds `work/lock` so only one command writes `work` at a time.
fn lock_release(work: &Path, version: &str) -> Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(work.join("lock"))
        .map_err(|error| format!("cannot open the release lock: {error}"))?;
    lock.try_lock()
        .map_err(|_| format!("Another Shield {version} release is running"))?;
    Ok(lock)
}

fn read_state(state: &Path) -> Result<Option<(String, u64)>> {
    if !state.exists() {
        return Ok(None);
    }
    let value = read_json(state)?;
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
        .map(|target| format!("shield-{target}"))
        .collect();
    if found != wanted {
        return Err(format!(
            "Expected exactly {} platform artifacts from the Actions run",
            TARGETS.len()
        ));
    }
    let (mut assets, mut sign) = (Vec::new(), Vec::new());
    for target in TARGETS {
        let folder = root.join(format!("shield-{target}"));
        let name = archive_name(version, target);
        let archive = folder.join(&name);
        let sha256 = digest(&archive)?;
        let candidate = read_json(&folder.join("candidate.json"))?;
        if candidate != release::candidate(version, target, commit, &archive, &sha256) {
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
                || verification["product"] != "shield"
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

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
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
        let folder = root.join(format!("shield-{target}"));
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
            names.insert(file_name(&signing::bundle_path(Path::new(&archive))));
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
    if names != expected_assets(version)
        || expected.is_some_and(|expected| {
            expected
                .iter()
                .any(|(name, digest)| actual.get(name) != Some(digest))
        })
    {
        return Err(format!(
            "GitHub assets differ from the expected Shield {version} release"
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
            "Shield {version} is not published as a stable release"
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
        &json!({"tag_name": tag, "target_commitish": commit, "name": format!("Shield {version}"),
            "body": notes, "draft": true, "prerelease": false, "make_latest": "false"}),
        &[],
    )?;
    wait_until_listed(created, tag, &|| release_by_tag(tag), &std::thread::sleep)
}

/// Each asset's name and SHA-256; a missing file, such as an unsigned
/// archive's Sigstore bundle, is an error.
fn asset_digests(assets: &[PathBuf]) -> Result<BTreeMap<String, String>> {
    assets
        .iter()
        .map(|path| Ok((file_name(path), digest(path)?)))
        .collect()
}

fn candidate_digests(mut assets: Vec<PathBuf>) -> Result<BTreeMap<String, String>> {
    assets.retain(|path| !file_name(path).ends_with(".sigstore.json") || path.exists());
    asset_digests(&assets)
}

/// The saved run's commit and its verified candidates' digests, or `None`
/// when `work` records no run. `download` fetches the run's candidates when
/// `work` does not hold them yet.
fn saved_candidates(
    work: &Path,
    version: &str,
    download: &dyn Fn(u64, &str, &Path) -> Result<()>,
) -> Result<Option<(String, BTreeMap<String, String>)>> {
    let Some((commit, id)) = read_state(&work.join("run.json"))? else {
        return Ok(None);
    };
    let artifacts = keep_artifacts(work, |folder| download(id, &commit, folder))?;
    let (assets, _) = candidate_files(&artifacts, version, &commit)?;
    Ok(Some((commit, candidate_digests(assets)?)))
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
        let files = assets
            .iter()
            .filter(|path| missing.contains(&file_name(path)));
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
        let Some(sha256) = expected.get(name) else {
            return Err(format!(
                "Draft asset {name} differs from the verified local file"
            ));
        };
        if asset["state"] != "uploaded" {
            return Err(format!(
                "Draft asset {name} did not finish uploading; delete it with \
                 `gh release delete-asset {tag} {name} --repo {REPO}` and rerun"
            ));
        }
        if asset["digest"] != format!("sha256:{sha256}") {
            return Err(format!(
                "Draft asset {name} differs from the verified local file"
            ));
        }
        missing.remove(name);
    }
    Ok(missing)
}

fn website_step(tag: &str) {
    println!("The website workflow detects {tag} after publication.");
}

fn publish_candidates(root: &Path, version: &str, commit: &str) -> Result<()> {
    let tag = format!("shield/v{version}");
    let notes = committed_notes(commit, version)?;
    let (assets, sign) = candidate_files(root, version, commit)?;
    let fingerprint = std::env::var("CANONIC_MACOS_SIGNING_FINGERPRINT").unwrap_or_default();
    verify_macos_candidates(root, version, &fingerprint)?;
    let existing = release_by_tag(&tag)?;
    if let Some(release) = existing
        .as_ref()
        .filter(|release| release["draft"] == false)
    {
        verify_tag(&tag, commit)?;
        verify_published(release, version, None)?;
        println!("Verified existing release {}", release["html_url"]);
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
        let name = file_name(&bundle);
        if !bundle.exists()
            && existing.as_ref().is_some_and(|draft| {
                draft["assets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|asset| asset["name"] == name && asset["state"] == "uploaded")
            })
        {
            run(gh()
                .args(["release", "download", &tag, "--pattern", &name, "--dir"])
                .arg(
                    bundle
                        .parent()
                        .ok_or("Signature bundle has no parent folder")?,
                )
                .args(["--repo", REPO]))?;
        }
        signing::sign_artifact(archive, sha256)?;
    }
    let release = publish(&tag, version, commit, &notes, &assets, existing)?;
    println!("Published {}", release["html_url"]);
    website_step(&tag);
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
    if let Some(artifacts) = options.get("artifacts") {
        if only.is_some() || run_id.is_some() {
            return Err("--artifacts cannot be combined with --only or --run-id".into());
        }
        return publish_candidates(Path::new(artifacts), version, options.require("commit")?);
    }
    if options.get("commit").is_some() {
        return Err("--commit requires --artifacts".into());
    }
    let package = package_root();
    if only == Some("check") {
        prepared_release(&package, version)?;
        println!("Shield {version} manifests and changelog agree");
        return Ok(());
    }
    let tag = format!("shield/v{version}");
    let work = package.join("dist/release").join(version);
    if let Some(current) = release_by_tag(&tag)?.filter(|release| release["draft"] == false) {
        let url = current["html_url"].as_str().unwrap_or_default();
        let saved = if work.join("run.json").exists() {
            let _lock = lock_release(&work, version)?;
            saved_candidates(&work, version, &download_saved_run)?
        } else {
            None
        };
        if let Some((commit, expected)) = saved {
            verify_published(&current, version, Some(&expected))?;
            verify_tag(&tag, &commit)?;
            println!("Verified existing release {url} against the local candidates");
        } else {
            verify_published(&current, version, None)?;
            verify_tag(
                &tag,
                current["target_commitish"].as_str().unwrap_or_default(),
            )?;
            println!(
                "Checked the asset names and states of existing release {url}; \
                 without a saved run their bytes were not compared"
            );
        }
        website_step(&tag);
        return Ok(());
    }
    fs::create_dir_all(&work)
        .map_err(|error| format!("cannot create {}: {error}", work.display()))?;
    let _lock = lock_release(&work, version)?;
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
    let (assets, _) = candidate_files(&artifacts, version, &commit)?;
    println!(
        "Verified all {} build candidates in {}",
        TARGETS.len(),
        artifacts.display()
    );
    if only == Some("build") {
        return Ok(());
    }
    let release = release_by_tag(&tag)?
        .ok_or("The Actions run did not publish the release; dispatch with publish enabled")?;
    verify_tag(&tag, &commit)?;
    verify_published(&release, version, Some(&candidate_digests(assets)?))?;
    println!(
        "Published {}",
        release["html_url"].as_str().unwrap_or_default()
    );
    website_step(&tag);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const VERSION: &str = "1.2.3";

    fn commit() -> String {
        "b".repeat(40)
    }

    /// One downloaded artifact folder per target, as the workflow uploads them.
    fn fake_candidates(root: &Path) {
        for target in TARGETS {
            let folder = root.join(format!("shield-{target}"));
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
                    json!({"product": "shield", "artifact_sha256": sha256, "glibc_ceiling": "2.35",
                        "architecture": architecture,
                        "startup_checks": ["shield --version", MCP_CHECK]})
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
        let names: BTreeSet<String> = assets.iter().map(|path| file_name(path)).collect();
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
            .join("shield-aarch64-unknown-linux-gnu")
            .join(format!("{name}.linux.json"));
        let mut evidence = read_json(&sidecar).unwrap();
        evidence["startup_checks"] = json!(["shield --version"]);
        fs::write(&sidecar, evidence.to_string()).unwrap();
        let error = candidate_files(root.path(), VERSION, &commit()).unwrap_err();
        assert!(
            error.contains("Missing Linux compatibility evidence"),
            "{error}"
        );

        fs::remove_dir_all(root.path().join("shield-x86_64-apple-darwin")).unwrap();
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
        let kept = wait_until_listed(created.clone(), "shield/v1.2.3", &lookup, &sleep).unwrap();
        assert_eq!(kept, created);
        assert_eq!(*slept.borrow(), [1, 2]);

        let other = || Ok(Some(json!({"id": 8})));
        let error =
            wait_until_listed(created.clone(), "shield/v1.2.3", &other, &|_| {}).unwrap_err();
        assert!(error.contains("lists another release"), "{error}");

        let never = || Ok(None);
        let error = wait_until_listed(created, "shield/v1.2.3", &never, &|_| {}).unwrap_err();
        assert!(error.contains("rerun to resume"), "{error}");
    }

    #[test]
    fn a_draft_asset_that_differs_from_the_verified_file_stops_publication() {
        let expected = BTreeMap::from([
            ("a.tar.gz".to_owned(), "a".repeat(64)),
            ("a.tar.gz.sha256".to_owned(), "c".repeat(64)),
        ]);
        let mut draft = json!({"tag_name": "shield/v1.2.3", "draft": true, "prerelease": false,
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
    fn an_unfinished_upload_names_the_asset_and_its_recovery() {
        let expected = BTreeMap::from([
            ("a.tar.gz".to_owned(), "a".repeat(64)),
            ("a.tar.gz.sha256".to_owned(), "c".repeat(64)),
        ]);
        let draft = json!({"tag_name": "shield/v1.2.3", "draft": true, "prerelease": false,
            "target_commitish": commit(), "body": "Notes",
            "assets": [
                {"name": "a.tar.gz", "state": "uploaded", "digest": format!("sha256:{}", "a".repeat(64))},
                {"name": "a.tar.gz.sha256", "state": "starter", "digest": null}]});
        let error = check_draft(&draft, &commit(), "Notes", &expected).unwrap_err();
        assert!(
            error.contains("a.tar.gz.sha256 did not finish uploading"),
            "{error}"
        );
        assert!(
            error.contains(
                "gh release delete-asset shield/v1.2.3 a.tar.gz.sha256 --repo canonic2/canonic"
            ),
            "{error}"
        );

        let mut unexpected = draft;
        unexpected["assets"][1]["name"] = json!("other.tar.gz");
        let error = check_draft(&unexpected, &commit(), "Notes", &expected).unwrap_err();
        assert!(
            error.contains("other.tar.gz differs from the verified local file"),
            "{error}"
        );
    }

    fn no_download(_: u64, _: &str, _: &Path) -> Result<()> {
        panic!("the saved candidates are already downloaded")
    }

    fn save_run(work: &Path) {
        fs::write(
            work.join("run.json"),
            json!({"commit": commit(), "run": 9}).to_string(),
        )
        .unwrap();
    }

    fn release_assets(digests: &BTreeMap<String, String>) -> Value {
        let assets: Vec<Value> = digests
            .iter()
            .map(|(name, sha256)| json!({"name": name, "state": "uploaded", "digest": format!("sha256:{sha256}")}))
            .collect();
        json!({"draft": false, "prerelease": false, "assets": assets})
    }

    #[test]
    fn a_resumed_release_downloads_the_saved_run_to_compare_its_bytes() {
        let work = tempfile::tempdir().unwrap();
        save_run(work.path());
        let calls = RefCell::new(Vec::new());
        let download = |id: u64, commit: &str, folder: &Path| {
            calls.borrow_mut().push((id, commit.to_owned()));
            fs::create_dir(folder).unwrap();
            fake_candidates(folder);
            Ok(())
        };
        let (saved_commit, expected) = saved_candidates(work.path(), VERSION, &download)
            .unwrap()
            .unwrap();
        assert_eq!(*calls.borrow(), [(9, commit())]);
        assert_eq!(saved_commit, commit());
        assert!(work.path().join("artifacts").is_dir());
        assert_eq!(expected.len(), expected_assets(VERSION).len() - 2);

        let (_, again) = saved_candidates(work.path(), VERSION, &no_download)
            .unwrap()
            .unwrap();
        assert_eq!(again, expected);

        let failed = tempfile::tempdir().unwrap();
        save_run(failed.path());
        let refuse = |_: u64, _: &str, _: &Path| Err("Actions build 9 failed".to_owned());
        let error = saved_candidates(failed.path(), VERSION, &refuse).unwrap_err();
        assert!(error.contains("failed"), "{error}");
        assert!(!failed.path().join("artifacts").exists());
    }

    #[test]
    fn an_existing_release_is_checked_against_saved_candidates() {
        let work = tempfile::tempdir().unwrap();
        assert!(
            saved_candidates(work.path(), VERSION, &no_download)
                .unwrap()
                .is_none()
        );

        let artifacts = work.path().join("artifacts");
        fs::create_dir(&artifacts).unwrap();
        fake_candidates(&artifacts);
        save_run(work.path());
        let (_, unsigned) = saved_candidates(work.path(), VERSION, &no_download)
            .unwrap()
            .unwrap();
        assert_eq!(unsigned.len(), expected_assets(VERSION).len() - 2);

        for target in TARGETS
            .iter()
            .filter(|target| target.ends_with("-linux-gnu"))
        {
            let archive = artifacts
                .join(format!("shield-{target}"))
                .join(archive_name(VERSION, target));
            fs::write(signing::bundle_path(&archive), b"bundle").unwrap();
        }
        let (saved_commit, expected) = saved_candidates(work.path(), VERSION, &no_download)
            .unwrap()
            .unwrap();
        assert_eq!(saved_commit, commit());
        assert_eq!(expected.len(), unsigned.len() + 2);
        let published = release_assets(&expected);
        verify_published(&published, VERSION, Some(&unsigned)).unwrap();
        verify_published(&published, VERSION, Some(&expected)).unwrap();

        let mut tampered = expected.clone();
        let archive = archive_name(VERSION, "x86_64-unknown-linux-gnu");
        tampered.insert(archive, "f".repeat(64));
        let release = release_assets(&tampered);
        verify_published(&release, VERSION, None).unwrap();
        let error = verify_published(&release, VERSION, Some(&expected)).unwrap_err();
        assert!(error.contains("differ"), "{error}");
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
        assert!(matches_run(&run("cd-shield.yml"), &commit()));
        assert!(matches_run(&run("shield-release.yml"), &commit()));
        assert!(!matches_run(&run("cd-testrun.yml"), &commit()));
        assert!(!matches_run(&run("cd-shield.yml"), &"c".repeat(40)));
    }
}
