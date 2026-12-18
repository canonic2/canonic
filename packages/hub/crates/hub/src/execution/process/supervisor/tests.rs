//! Guard plan/ownership refusals and failed log/executable boundaries.
#![cfg(test)]

use super::*;
use crate::execution::process::model::{GenerationReceipt, Plan};
use crate::execution::process::plan;
use crate::features::configuration::Configuration;
use crate::workspaces::model::id;
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt};

struct Fixture {
    _temp: assert_fs::TempDir,
    plan: Plan,
    path: PathBuf,
    receipt: GenerationReceipt,
}
impl Fixture {
    fn new() -> Self {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path().join("state");
        let store = storage::Store::open(&root).unwrap();
        let root = store.root.clone();
        let checkout = temp.path().join("checkout");
        fs::create_dir(&checkout).unwrap();
        let workspace = id().unwrap();
        let generation = id().unwrap();
        let data = root.join("workspaces").join(&workspace);
        storage::directory(&data).unwrap();
        storage::directory(&data.join("generations")).unwrap();
        let directory = data.join("generations").join(&generation);
        storage::directory(&directory).unwrap();
        storage::directory(&directory.join("acme")).unwrap();
        for name in ["config", "data", "cache"] {
            storage::directory(&data.join(name)).unwrap();
        }
        storage::directory(&directory.join(".tmp")).unwrap();
        let recipe=Configuration::parse("version: 2\nservices:\n  acme:\n    kind: process\n    command: [/bin/sh, -c, touch forbidden]\n",None,&BTreeMap::new()).unwrap().recipe;
        let plan = plan::build(
            plan::Context {
                git_entries: Vec::new(),
                root_id: store.root_id.clone(),
                project_id: workspace.clone(),
                workspace_id: workspace.clone(),
                generation_id: generation.clone(),
                checkout: storage::binding(&checkout).unwrap(),
                data: data.clone(),
            },
            &recipe,
            &BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap();
        let receipt = GenerationReceipt {
            root_id: store.root_id.clone(),
            workspace_id: workspace,
            generation_id: generation,
            plan_digest: crate::execution::process::digest(&plan).unwrap(),
            root: storage::binding(&root).unwrap(),
            data: storage::binding(&data).unwrap(),
            directory: storage::binding(&directory).unwrap(),
            services: BTreeMap::from([(
                "acme".into(),
                storage::binding(&directory.join("acme")).unwrap(),
            )]),
            paths: {
                let mut paths = plan::owned_paths(&data).unwrap();
                paths.insert(
                    "tmp".into(),
                    storage::binding(&directory.join(".tmp")).unwrap(),
                );
                paths
            },
        };
        let path = directory.join("plan.json");
        storage::atomic(&path, &storage::encode(&plan).unwrap()).unwrap();
        storage::atomic(
            &directory.join("owner.json"),
            &storage::encode(&receipt).unwrap(),
        )
        .unwrap();
        Self {
            _temp: temp,
            plan,
            path,
            receipt,
        }
    }
    fn command(&self) -> Command {
        self.plan.services["acme"].command.clone()
    }
}

#[test]
fn unknown_guard_plans_and_replaced_executables_refuse_before_application_code() {
    let mut f = Fixture::new();
    assert_eq!(run(&f.path, "missing").unwrap_err().code, "runtime_plan");
    f.plan.version = 99;
    f.receipt.plan_digest = crate::execution::process::digest(&f.plan).unwrap();
    storage::atomic(&f.path, &storage::encode(&f.plan).unwrap()).unwrap();
    storage::atomic(
        &f.path.parent().unwrap().join("owner.json"),
        &storage::encode(&f.receipt).unwrap(),
    )
    .unwrap();
    assert_eq!(run(&f.path, "acme").unwrap_err().code, "runtime_plan");
    let executable = f.plan.checkout.path.join("tool");
    fs::write(&executable, "#!/bin/sh\ntouch forbidden\n").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let mut command = f.command();
    command.executable = plan::executable_receipt(&executable).unwrap();
    fs::rename(&executable, executable.with_extension("original")).unwrap();
    fs::write(&executable, "#!/bin/sh\ntouch forbidden\n").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(spawn(&command).unwrap_err().code, "runtime_executable");
    assert!(!f.plan.checkout.path.join("forbidden").exists());
}

#[test]
fn replaced_generation_receipts_and_log_symlinks_preserve_foreign_files() {
    let f = Fixture::new();
    let directory = f.path.parent().unwrap();
    let foreign = f.plan.checkout.path.join("borrowed");
    fs::write(&foreign, "user data").unwrap();
    let log = directory.join("acme/stdout.log");
    std::os::unix::fs::symlink(&foreign, &log).unwrap();
    assert_eq!(
        write_log(std::io::Cursor::new(b"secret output"), &log)
            .unwrap_err()
            .code,
        "state_file"
    );
    assert_eq!(fs::read_to_string(&foreign).unwrap(), "user data");
    let marker = directory.join("owner.json");
    let original = fs::read(&marker).unwrap();
    // A recorded identity is not authority: the receipt's folders are its paths.
    let mut receipt = f.receipt.clone();
    receipt.directory.identity.inode = receipt.directory.identity.inode.wrapping_add(1);
    storage::atomic(&marker, &storage::encode(&receipt).unwrap()).unwrap();
    assert!(plan::verify_storage(&f.path).is_ok());
    storage::atomic(&marker, &original).unwrap();
    let mut receipt = f.receipt;
    receipt.services.get_mut("acme").unwrap().path = foreign;
    storage::atomic(&marker, &storage::encode(&receipt).unwrap()).unwrap();
    assert_eq!(
        plan::verify_storage(&f.path).unwrap_err().code,
        "runtime_storage"
    );
}

#[test]
fn an_exiting_guard_without_its_lock_is_not_a_copy_but_a_live_one_is() {
    let folder = assert_fs::TempDir::new().unwrap();
    fs::write(folder.path().join(FOLDER_LOCK), b"").unwrap();
    let spawn = |seconds: &str| {
        let child = std::process::Command::new("/bin/sleep")
            .arg(seconds)
            .spawn()
            .unwrap();
        let identity = native::identity(child.id()).unwrap().unwrap();
        (child, identity)
    };
    // Released its lock and is about to exit, as a guard does after owner loss.
    let (mut exiting, guard) = spawn("0.2");
    let reaper = std::thread::spawn(move || exiting.wait());
    assert!(!guard_elsewhere(folder.path(), &guard).unwrap());
    reaper.join().unwrap().unwrap();
    // Keeps running without this folder's lock: it serves a copy.
    let (mut copy, guard) = spawn("5");
    assert!(guard_elsewhere(folder.path(), &guard).unwrap());
    copy.kill().unwrap();
    copy.wait().unwrap();
}

#[test]
fn late_same_group_discovery_and_zombie_exit_do_not_become_escape_evidence() {
    use std::os::unix::process::CommandExt;
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("3")
        .process_group(0)
        .spawn()
        .unwrap();
    let member = native::identity(child.id()).unwrap().unwrap();
    let mut report = Report {
        transferred: Vec::new(),
        compose: None,
        generation_id: "fixture".into(),
        service: "acme".into(),
        guard: member.clone(),
        phase: "running".into(),
        application: Some(member.clone()),
        members: Vec::new(),
        exit_code: None,
        signal: None,
        healthy: None,
        cleaned: false,
        issues: Vec::new(),
        escaped: None,
        escaped_members: Vec::new(),
        sandbox: None,
    };
    // The live child was discovered after the original group enumeration.
    retain_member(&mut report, &member, false, &mut |_| false).unwrap();
    assert_eq!(report.members, std::slice::from_ref(&member));
    assert_eq!(report.issues, Vec::<String>::new());
    report.members.clear();
    report.guard = native::identity(std::process::id()).unwrap().unwrap();
    retain_member(&mut report, &member, false, &mut |birth| birth == &member).unwrap();
    assert_eq!(report.members, std::slice::from_ref(&member));
    assert_eq!(report.issues, Vec::<String>::new());
    assert_eq!(report.escaped_members, Vec::new());
    report.members.clear();
    retain_member(&mut report, &member, false, &mut |_| false).unwrap();
    assert_eq!(report.members, Vec::new());
    assert_eq!(report.issues, ["process_escaped"]);
    assert_eq!(report.escaped_members, std::slice::from_ref(&member));
    let escaped = report.escaped.clone().unwrap();
    assert!(
        escaped.starts_with(&format!("pid {} (", member.pid)),
        "{escaped}"
    );
    child.kill().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while native::running(&member).unwrap() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    // Before wait/reaping, a zombie can retain its native birth while no longer
    // appearing in the live group inventory.
    report.members.clear();
    report.issues.clear();
    retain_member(&mut report, &member, false, &mut |_| false).unwrap();
    assert_eq!(report.members, Vec::new());
    assert_eq!(report.issues, Vec::<String>::new());
    child.wait().unwrap();
    assert_eq!(native::group_membership(&member, member.pid).unwrap(), None);
}

fn empty_report(guard: &crate::execution::process::model::Native) -> Report {
    Report {
        transferred: Vec::new(),
        compose: None,
        generation_id: "fixture".into(),
        service: "acme".into(),
        guard: guard.clone(),
        phase: "running".into(),
        application: None,
        members: Vec::new(),
        exit_code: None,
        signal: None,
        healthy: None,
        cleaned: false,
        issues: Vec::new(),
        escaped: None,
        escaped_members: Vec::new(),
        sandbox: None,
    }
}

#[test]
fn a_member_running_a_setuid_program_stays_watched_without_ending_supervision() {
    let fixture = native::fixtures::SetuidMember::start();
    let member = fixture.identity.clone();
    let guard = native::identity(std::process::id()).unwrap().unwrap();
    // The tracking pass that ended shells: the member is neither an error
    // nor forgotten, but moves to the watched set.
    let mut known = BTreeMap::from([(member.pid, member.clone())]);
    let mut unverifiable = BTreeMap::new();
    sweep(&mut known, &mut unverifiable).unwrap();
    assert!(known.is_empty());
    assert_eq!(unverifiable.get(&member.pid), Some(&member));
    for terminal in [true, false] {
        let mut report = empty_report(&guard);
        retain_member(&mut report, &member, terminal, &mut |_| false).unwrap();
        assert_eq!(report.members, Vec::new(), "terminal: {terminal}");
        assert_eq!(report.issues, Vec::<String>::new(), "terminal: {terminal}");
    }
    // Still alive at cleanup: the run cannot count as cleaned, and recovery
    // keeps it as an escaped birth until it is gone.
    let mut report = empty_report(&guard);
    record_unverifiable(&mut report, &unverifiable).unwrap();
    assert_eq!(report.escaped_members, std::slice::from_ref(&member));
    assert_eq!(report.issues, ["process_escaped"]);
    // Once it exits, the watched set empties and cleanup may finish.
    drop(fixture);
    sweep(&mut known, &mut unverifiable).unwrap();
    assert!(unverifiable.is_empty());
}

#[test]
fn stop_signals_continue_past_members_that_cannot_be_verified() {
    let unreadable = native::fixtures::SetuidMember::start();
    let mut readable = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let verified = native::identity(readable.id()).unwrap().unwrap();
    // The unreadable member comes first; it is skipped, never signaled
    // individually, and does not stop the verified member's signal.
    let failures = signal_members(&[unreadable.identity.clone(), verified], false);
    assert_eq!(failures, Vec::<String>::new());
    let status = readable.wait().unwrap();
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(15)
    );
    assert_eq!(
        native::observe(&unreadable.identity).unwrap(),
        native::Observation::Unreadable
    );
}

#[test]
fn escape_capacity_failure_persists_a_structured_recovery_barrier() {
    let f = Fixture::new();
    let guard = native::identity(std::process::id()).unwrap().unwrap();
    let mut absent = guard.clone();
    absent.birth_seconds += 1;
    let mut report = Report {
        transferred: Vec::new(),
        compose: None,
        generation_id: f.plan.generation_id.clone(),
        service: "acme".into(),
        guard: crate::execution::process::model::Native {
            pid: 0,
            ..guard.clone()
        },
        phase: "running".into(),
        application: None,
        members: Vec::new(),
        exit_code: None,
        signal: None,
        healthy: None,
        cleaned: false,
        issues: vec!["process_escaped".into()],
        escaped: None,
        escaped_members: vec![absent; 4096],
        sandbox: None,
    };
    let directory = f.path.parent().unwrap().join("acme");
    save(&directory, &report).unwrap();
    let error = retain_member(&mut report, &guard, false, &mut |_| false).unwrap_err();
    assert_eq!(error.code, "process_escape_capacity");
    save_failure(&f.path, "acme", &error);
    let saved: Report =
        storage::decode(&storage::read(&directory.join("report.json")).unwrap()).unwrap();
    assert_eq!(saved.phase, "recovery_required");
    assert!(saved.issues.contains(&error.code));
    assert!(saved.issues.contains(&error.to_string()));
    assert!(!saved.escaped_members.contains(&guard));
}

#[test]
fn managed_path_receipts_refuse_aliases_permissions_and_replacements() {
    let f = Fixture::new();
    let marker = f.path.parent().unwrap().join("owner.json");
    for key in ["unknown", "config"] {
        let mut receipt = f.receipt.clone();
        receipt.paths.insert(key.into(), f.plan.checkout.clone());
        storage::atomic(&marker, &storage::encode(&receipt).unwrap()).unwrap();
        assert_eq!(
            plan::verify_storage(&f.path).unwrap_err().code,
            "runtime_storage"
        );
    }
    storage::atomic(&marker, &storage::encode(&f.receipt).unwrap()).unwrap();
    let config = f.receipt.data.path.join("config");
    let saved = f.receipt.data.path.join("saved-config");
    fs::rename(&config, &saved).unwrap();
    std::os::unix::fs::symlink(&saved, &config).unwrap();
    assert_eq!(
        plan::verify_storage(&f.path).unwrap_err().code,
        "path_identity"
    );
    fs::remove_file(&config).unwrap();
    fs::rename(saved, config).unwrap();
    let cache = f.receipt.data.path.join("cache");
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        plan::owned_paths(&f.receipt.data.path).unwrap_err().code,
        "private_permissions"
    );
    fs::set_permissions(cache, fs::Permissions::from_mode(0o700)).unwrap();
    let alias = f.plan.checkout.path.join("alias");
    std::os::unix::fs::symlink(&f.receipt.data.path, &alias).unwrap();
    assert_eq!(
        plan::owned_paths(&alias).unwrap_err().code,
        "runtime_storage"
    );
    assert!(plan::verify_storage(&f.path).is_ok());
}
