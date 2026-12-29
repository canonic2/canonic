use super::*;
use crate::program::config::{CliProject, decode};

#[test]
fn fixture_preparation_leaves_a_fresh_data_root_private_for_goals() {
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path().join("data");
    let cache = cache_root_at(&data).unwrap();
    fs::create_dir_all(&cache).unwrap();
    crate::artifacts::check_private_directory(&data).unwrap();
    canonic_supervisor_kit::endpoint::prepare_directory(&data).unwrap();
    assert_eq!(cache_root_at(&data).unwrap(), cache);
}

#[cfg(unix)]
#[test]
fn fixture_preparation_refuses_an_existing_public_data_root() {
    use std::os::unix::fs::PermissionsExt;
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path().join("data");
    fs::create_dir(&data).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(cache_root_at(&data).unwrap_err().code, "UNAUTHORIZED");
    assert_eq!(
        fs::metadata(&data).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(!data.join("cli").exists());
}

fn project(root: &Path, cli: Value) -> CliProject {
    CliProject {
        name: Some("acme".into()),
        root: root.to_owned(),
        config: decode(&cli).unwrap(),
        goals: Default::default(),
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepares_once_and_reuses_until_inputs_change() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("fixtures/base")).unwrap();
    std::fs::write(dir.path().join("fixtures/base/README.md"), "base\n").unwrap();
    // A unique parameter keeps this test's cache entry its own.
    let marker = uuid::Uuid::new_v4().to_string();
    let cli = json!({
        "fixtures":{
            "base":{"tree":"fixtures/base"},
            "repo":{
                "extends":"base",
                "params":{"branch":"main","marker":marker},
                "files":{"config/acme.toml":"branch = \"{{branch}}\"\n"},
                "setup":[{"command":["/bin/sh","-c","echo {{marker}} > setup.txt"]}],
                "env":{"ACME_BRANCH":"{{branch}}"}
            }
        }
    });
    let acme = project(dir.path(), cli);
    let binaries = Binaries::default();
    let first = prepare(&acme, "repo", &[], &binaries).await.unwrap();
    assert!(!first.reused);
    assert_eq!(
        std::fs::read_to_string(first.tree.join("README.md")).unwrap(),
        "base\n"
    );
    assert_eq!(
        std::fs::read_to_string(first.tree.join("config/acme.toml")).unwrap(),
        "branch = \"main\"\n"
    );
    assert_eq!(
        std::fs::read_to_string(first.tree.join("setup.txt"))
            .unwrap()
            .trim(),
        marker
    );
    assert_eq!(first.env["ACME_BRANCH"], "main");
    let again = prepare(&acme, "repo", &[], &binaries).await.unwrap();
    assert!(again.reused);
    assert_eq!(again.digest, first.digest);
    let other = prepare(&acme, "repo", &[("branch".into(), "dev".into())], &binaries)
        .await
        .unwrap();
    assert_ne!(other.digest, first.digest);
    std::fs::write(dir.path().join("fixtures/base/README.md"), "changed\n").unwrap();
    let changed = prepare(&acme, "repo", &[], &binaries).await.unwrap();
    assert!(!changed.reused);
    assert_ne!(changed.digest, first.digest);
    let unknown = prepare(&acme, "repo", &[("nope".into(), "x".into())], &binaries)
        .await
        .unwrap_err();
    assert!(unknown.message.contains("no parameter"));
    assert_eq!(
        prepare(&acme, "missing", &[], &binaries)
            .await
            .unwrap_err()
            .code,
        "FIXTURE_NOT_FOUND"
    );
}

/// The cache record and key hold the fixture's declared inputs, not ambient
/// host values: no host `PATH`, and declared host variables only by digest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_record_keeps_no_host_values() {
    let dir = tempfile::tempdir().unwrap();
    let marker = uuid::Uuid::new_v4().to_string();
    let home = std::env::var("HOME").unwrap_or_default();
    let cli = json!({
        "environment":{"inherit_env":["HOME"]},
        "fixtures":{"plain":{"files":{"marker.txt":marker}}}
    });
    let acme = project(dir.path(), cli);
    let prepared = prepare(&acme, "plain", &[], &Binaries::default())
        .await
        .unwrap();
    let record =
        std::fs::read_to_string(prepared.tree.parent().unwrap().join("fixture.json")).unwrap();
    let record: Value = serde_json::from_str(&record).unwrap();
    let environment = &record["environment"];
    assert!(environment.get("path").is_none(), "{record:#}");
    if let Some(path) = std::env::var("PATH").ok().filter(|path| !path.is_empty()) {
        assert!(!record.to_string().contains(&path), "{record:#}");
    }
    if !home.is_empty() {
        assert_eq!(
            environment["inherited"]["HOME"],
            hex(&Sha256::digest(home.as_bytes())),
            "{record:#}"
        );
    }
}

#[cfg(unix)]
fn age(path: &Path, by: Duration) {
    std::fs::File::open(path)
        .unwrap()
        .set_modified(SystemTime::now() - by)
        .unwrap();
}

/// Another process's in-progress build and a just-reused entry must survive
/// this process's sweep; only abandoned staging and unused, unlocked entries
/// go.
#[cfg(unix)]
#[test]
fn sweep_spares_live_builds_and_locked_entries() {
    let cache = tempfile::tempdir().unwrap();
    let cache = cache.path();
    let building = "a".repeat(64);
    let abandoned = "b".repeat(64);
    let in_use = "c".repeat(64);
    let stale = "d".repeat(64);
    // A build in progress holds its digest lock while its staging root exists.
    let live = cache.join(".staging").join(&building).join("fixture-1");
    std::fs::create_dir_all(live.join("work")).unwrap();
    let held = |digest: &str| {
        let lock = std::fs::File::create(cache.join(format!("{digest}.lock"))).unwrap();
        lock.lock().unwrap();
        lock
    };
    let _building = held(&building);
    let dead = cache.join(".staging").join(&abandoned).join("fixture-2");
    std::fs::create_dir_all(dead.join("work")).unwrap();
    for digest in [&in_use, &stale] {
        std::fs::create_dir_all(cache.join(digest).join("tree")).unwrap();
        std::fs::write(cache.join(digest).join("used"), b"").unwrap();
        age(&cache.join(digest).join("used"), RETENTION * 2);
    }
    let _in_use = held(&in_use);
    sweep(cache);
    assert!(
        live.join("work").is_dir(),
        "a build another process holds the lock for survives"
    );
    assert!(!dead.exists(), "abandoned staging is removed");
    assert!(
        cache.join(&in_use).join("tree").is_dir(),
        "a locked entry survives"
    );
    assert!(
        !cache.join(&stale).exists(),
        "an unused, unlocked entry is removed"
    );
}

/// Setup that reaches a declared binary indirectly (through a shell) finds
/// the declared copy on PATH, and rebuilding it prepares the fixture again.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_reaches_declared_binaries_and_keys_on_them() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let acme = dir.path().join("bin/acme");
    std::fs::create_dir_all(acme.parent().unwrap()).unwrap();
    let write = |text: &str| {
        std::fs::write(&acme, format!("#!/bin/sh\necho {text} > acme.out\n")).unwrap();
        std::fs::set_permissions(&acme, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    write("acme-1");
    let marker = uuid::Uuid::new_v4().to_string();
    let cli = json!({
        "binaries":{"acme":{"path":"bin/acme"}},
        "fixtures":{"repo":{
            "params":{"marker":marker},
            "setup":[{"command":["/bin/sh","-c","acme; : {{marker}}"]}]
        }}
    });
    let project = project(dir.path(), cli);
    let first = prepare(&project, "repo", &[], &Binaries::default())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(first.tree.join("acme.out"))
            .unwrap()
            .trim(),
        "acme-1"
    );
    write("acme-rebuilt");
    let second = prepare(&project, "repo", &[], &Binaries::default())
        .await
        .unwrap();
    assert!(
        !second.reused,
        "a rebuilt declared binary prepares the fixture again"
    );
    assert_eq!(
        std::fs::read_to_string(second.tree.join("acme.out"))
            .unwrap()
            .trim(),
        "acme-rebuilt"
    );
}

#[test]
fn substitutes_parameters() {
    let mut params = BTreeMap::new();
    params.insert("name".to_owned(), "demo".to_owned());
    assert_eq!(substitute("{{name}}/{{other}}", &params), "demo/{{other}}");
}
