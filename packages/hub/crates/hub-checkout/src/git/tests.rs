//! Installed Git provider behavior.
use super::*;
use crate::test_support::{Fixture, git};

/// Checkouts of one repository prepared at once add their worktrees in turn:
/// Git refuses an add while another add holds the repository's config lock.
#[cfg(unix)]
#[test]
fn concurrent_preparations_add_worktrees_in_turn() {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = Fixture::new();
    let log = fixture.path("adds.log");
    let wrapper = fixture.path("git-wrapper");
    let installed = fixture.intent("probe").executable;
    // An add waits for the other add to start, so adds that may overlap always
    // do. Taking turns, the other cannot start; the 3 s bound only ends that
    // wait. Hub's own options come before the subcommand.
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n\
             case \" $* \" in *' worktree add '*)\n\
             echo start >> '{log}'\n\
             i=0\n\
             while [ \"$(grep -c start '{log}')\" -lt 2 ] && [ $i -lt 30 ]; do\n\
             sleep 0.1; i=$((i + 1))\n\
             done\n\
             '{git}' \"$@\"; status=$?\n\
             echo end >> '{log}'\n\
             exit $status;;\n\
             esac\n\
             exec '{git}' \"$@\"\n",
            log = log.display(),
            git = installed.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let intents = ["one", "two"].map(|name| {
        let mut intent = fixture.intent(name);
        intent.executable.clone_from(&wrapper);
        fs::create_dir(&intent.destination).unwrap();
        intent
    });
    let start = std::sync::Barrier::new(intents.len());
    std::thread::scope(|scope| {
        for intent in &intents {
            let start = &start;
            scope.spawn(move || {
                let directory = storage::binding(&intent.destination).unwrap();
                start.wait();
                prepare(intent, &directory, false).unwrap();
            });
        }
    });
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "start\nend\nstart\nend\n"
    );
}

#[test]
fn failed_git_commands_report_the_operation_directory_and_stderr() {
    let fixture = Fixture::new();
    let error = Git::installed()
        .unwrap()
        .run(
            &fixture.source,
            &["rev-parse", "--verify", "refs/heads/missing-review-branch"],
        )
        .unwrap_err();
    assert_eq!(error.code, "git_failed");
    let message = error.to_string();
    assert!(message.contains("rev-parse"), "{message}");
    assert!(
        message.contains(fixture.source.to_str().unwrap()),
        "{message}"
    );
    assert!(message.contains("fatal:"), "{message}");
    assert!(!message.contains("withheld"), "{message}");
    assert!(!message.contains('\n'), "{message}");
}

#[test]
fn separate_files_indexes_and_shared_refs_preserve_all_source_bytes() {
    let fixture = Fixture::new();
    fs::write(fixture.source.join("tracked"), "staged\n").unwrap();
    git(&fixture.source, &["add", "tracked"]);
    fs::write(fixture.source.join("tracked"), "dirty\n").unwrap();
    fs::write(fixture.source.join("untracked"), "untracked").unwrap();
    fs::write(fixture.source.join(".env"), "secret fixture").unwrap();
    fs::create_dir(fixture.source.join("deps")).unwrap();
    fs::write(fixture.source.join("deps/library"), "dependency").unwrap();
    let index = fs::read(fixture.source.join(".git/index")).unwrap();
    let (a, ra) = fixture.create("alpha with spaces");
    let (b, rb) = fixture.create("beta");
    assert_eq!(a.commit, fixture.commit);
    assert_eq!(ra.common, rb.common);
    assert_ne!(ra.administration, rb.administration);
    for directory in [&a.destination, &b.destination] {
        assert_eq!(
            fs::read_to_string(directory.join("tracked")).unwrap(),
            "committed\n"
        );
        for omitted in ["untracked", ".env", "deps"] {
            assert!(!directory.join(omitted).exists());
        }
    }
    fs::write(a.destination.join("tracked"), "alpha\n").unwrap();
    git(&a.destination, &["add", "tracked"]);
    assert_eq!(git(&b.destination, &["show", ":tracked"]), "committed");
    assert_eq!(
        fs::read_to_string(b.destination.join("tracked")).unwrap(),
        "committed\n"
    );
    assert_eq!(fs::read(fixture.source.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read_to_string(fixture.source.join("tracked")).unwrap(),
        "dirty\n"
    );
    assert_eq!(
        fs::read_to_string(fixture.source.join("untracked")).unwrap(),
        "untracked"
    );
    assert_eq!(
        fs::read_to_string(fixture.source.join(".env")).unwrap(),
        "secret fixture"
    );
    git(&a.destination, &["tag", "shared-tag"]);
    assert_eq!(
        git(&b.destination, &["rev-parse", "shared-tag"]),
        fixture.commit
    );
    inspect(&a, &ra).unwrap(); // Normal user edits do not invalidate ownership.
    assert!(removal_check(&a, &ra).unwrap().dirty);
}

#[test]
fn a_clean_paused_rebase_preserves_the_autostash_even_after_a_discard_preview() {
    let fixture = Fixture::new();
    let (intent, receipt) = fixture.create("paused");
    let (neighbor, other) = fixture.create("neighbor");
    let root = &intent.destination;
    let tracked = root.join("tracked");
    assert!(!removal_check(&intent, &receipt).unwrap().dirty);
    assert_eq!(discard::evidence(&intent, &receipt).unwrap().count, 0);

    crate::test_support::pause_rebase(root);
    for error in [
        removal_check(&intent, &receipt).unwrap_err(),
        discard::evidence(&intent, &receipt).unwrap_err(),
        remove(&intent, &receipt).unwrap_err(),
        discard::remove(&intent, &receipt, true).unwrap_err(),
    ] {
        assert_eq!(error.code, "checkout_in_progress");
    }
    assert!(!removed(&intent, &receipt).unwrap());
    remove(&neighbor, &other).unwrap();
    git(root, &["rebase", "--abort"]);
    assert_eq!(fs::read_to_string(tracked).unwrap(), "uncommitted work\n");
    assert!(removal_check(&intent, &receipt).unwrap().dirty);
}

#[test]
fn a_missing_worktree_preserves_its_paused_registration() {
    let fixture = Fixture::new();
    let (intent, receipt) = fixture.create("gone");
    fs::remove_dir_all(&intent.destination).unwrap();
    assert!(removal_check(&intent, &receipt).unwrap().missing);
    let marker = receipt.administration.path.join("MERGE_AUTOSTASH");
    fs::write(&marker, &fixture.commit).unwrap();
    for error in [
        removal_check(&intent, &receipt).unwrap_err(),
        remove(&intent, &receipt).unwrap_err(),
        discard::remove(&intent, &receipt, true).unwrap_err(),
    ] {
        assert_eq!(error.code, "checkout_in_progress");
    }
    assert_eq!(fs::read_to_string(&marker).unwrap(), fixture.commit);
    assert!(!removed(&intent, &receipt).unwrap());
    fs::remove_file(marker).unwrap();
    remove(&intent, &receipt).unwrap();
    assert!(removed(&intent, &receipt).unwrap());
}

#[test]
fn checked_removal_deletes_only_a_clean_worktree_and_keeps_its_branch() {
    let f = Fixture::new();
    let (a, ra) = f.create("alpha");
    let (b, rb) = f.create("beta");
    fs::write(f.source.join("tracked"), "source edit\n").unwrap();
    assert!(!removed(&a, &ra).unwrap());
    let check = removal_check(&a, &ra).unwrap();
    assert_eq!(check.head, f.commit);
    assert!(!check.dirty && !check.locked);
    // Git itself refuses untracked work without force; nothing is deleted.
    fs::write(a.destination.join("draft"), "user work").unwrap();
    assert_eq!(remove(&a, &ra).unwrap_err().code, "git_failed");
    assert!(!removed(&a, &ra).unwrap());
    assert_eq!(
        fs::read_to_string(a.destination.join("draft")).unwrap(),
        "user work"
    );
    fs::remove_file(a.destination.join("draft")).unwrap();
    // Ignored dependencies and secrets neither block removal nor survive it.
    fs::write(a.destination.join(".env"), "workspace secret").unwrap();
    fs::create_dir_all(a.destination.join("deps/nested")).unwrap();
    fs::write(a.destination.join("deps/nested/library"), "dependency").unwrap();
    let check = removal_check(&a, &ra).unwrap();
    assert!(!check.dirty && check.blockers.is_empty(), "{check:?}");
    remove(&a, &ra).unwrap();
    assert!(removed(&a, &ra).unwrap());
    assert!(!a.destination.exists());
    assert_eq!(git(&f.source, &["rev-parse", "alpha"]), f.commit);
    assert_eq!(
        fs::read_to_string(f.source.join("tracked")).unwrap(),
        "source edit\n"
    );
    assert!(!removed(&b, &rb).unwrap());
    // A replacement directory at the old path is neither intact nor removed.
    fs::create_dir(&a.destination).unwrap();
    assert_eq!(removed(&a, &ra).unwrap_err().code, "checkout_ambiguous");
}

#[test]
fn linked_sources_existing_branches_pins_and_removal_checks() {
    let f = Fixture::new();
    let (a, ra) = f.create("alpha");
    git(&f.source, &["branch", "available"]);
    let intent = discover(
        &a.destination,
        &f.path("beta"),
        "available".into(),
        false,
        None,
    )
    .unwrap();
    assert_eq!(intent.common, ra.common);
    assert_eq!(intent.source.path, a.destination);
    fs::create_dir(&intent.destination).unwrap();
    let directory = storage::binding(&intent.destination).unwrap();
    let rb = prepare(&intent, &directory, false).unwrap();
    assert_eq!(rb.commit, f.commit);
    let check = removal_check(&intent, &rb).unwrap();
    assert!(!check.dirty && !check.locked);
    fs::write(intent.destination.join(".env"), "local secret").unwrap();
    assert!(!removal_check(&intent, &rb).unwrap().dirty);
    fs::write(intent.destination.join("draft"), "untracked work").unwrap();
    assert!(removal_check(&intent, &rb).unwrap().dirty);
    fs::remove_file(intent.destination.join("draft")).unwrap();
    fs::remove_file(intent.destination.join(".env")).unwrap();
    git(
        &intent.destination,
        &["worktree", "lock", intent.destination.to_str().unwrap()],
    );
    assert!(removal_check(&intent, &rb).unwrap().locked);
    let old = discover(
        &f.source,
        &f.path("old"),
        "old".into(),
        true,
        Some(f.commit.clone()),
    )
    .unwrap();
    fs::write(f.source.join("tracked"), "new\n").unwrap();
    git(&f.source, &["commit", "-am", "new commit"]);
    fs::create_dir(&old.destination).unwrap();
    let r = prepare(&old, &storage::binding(&old.destination).unwrap(), false).unwrap();
    assert_eq!(r.commit, f.commit);
    assert_eq!(
        fs::read_to_string(old.destination.join("tracked")).unwrap(),
        "committed\n"
    );
}

#[test]
fn branch_conflicts_name_the_blocker_before_fetch_and_again_before_add() {
    let fixture = Fixture::new();
    git(&fixture.source, &["branch", "feature"]);
    git(&fixture.source, &["branch", "release/one"]);
    for (wanted, blocked) in [("feature/login", "feature"), ("release", "release/one")] {
        let path = fixture.path("unused");
        let error = discover_for_base(
            &fixture.source,
            &path,
            wanted.into(),
            true,
            Some("HEAD".into()),
        )
        .unwrap_err();
        assert_eq!(error.code, "git_branch");
        assert_eq!(error.context["requested_branch"], wanted);
        assert_eq!(error.context["conflicting_branch"], blocked);
        assert!(error.message.contains(&format!("{blocked:?}")));
        assert!(!path.exists());
    }
    let intent = discover(
        &fixture.source,
        &fixture.path("available"),
        "features/login".into(),
        true,
        None,
    )
    .unwrap();
    fs::create_dir(&intent.destination).unwrap();
    let binding = storage::binding(&intent.destination).unwrap();
    git(&fixture.source, &["branch", "features"]);
    let error = prepare(&intent, &binding, false).unwrap_err();
    assert_eq!(error.context["conflicting_branch"], "features");
    assert!(fs::read_dir(&intent.destination).unwrap().next().is_none());
    assert_eq!(
        git(&fixture.source, &["rev-parse", "refs/heads/features"]),
        fixture.commit
    );
}

#[test]
fn recovery_requires_the_exact_branch_even_at_an_identical_commit() {
    let fixture = Fixture::new();
    let (intent, receipt) = fixture.create("topic");
    git(&intent.destination, &["switch", "-c", "topic\u{a0}"]);
    let error = prepare(&intent, &receipt.directory, true).unwrap_err();
    assert_eq!(error.code, "git_revision");
    let git = Git::for_intent(&intent);
    assert_eq!(
        git.text(&intent.destination, &["symbolic-ref", "HEAD"])
            .unwrap(),
        "refs/heads/topic\u{a0}"
    );
    assert_eq!(
        git.text(&intent.destination, &["rev-parse", "HEAD"])
            .unwrap(),
        intent.commit
    );
}

#[test]
fn conflicts_failures_and_retries_never_overwrite() {
    let f = Fixture::new();
    for (branch, new) in [
        ("main", true),
        ("main", false),
        ("missing", false),
        ("-bad", true),
        ("HEAD", true),
    ] {
        assert!(discover(&f.source, &f.path("nope"), branch.into(), new, None).is_err());
    }
    assert!(
        discover(
            &f.source,
            &f.path("nope"),
            "other".into(),
            false,
            Some("HEAD".into())
        )
        .is_err()
    );
    fs::create_dir(f.path("exists")).unwrap();
    assert_eq!(
        discover(&f.source, &f.path("exists"), "fresh".into(), true, None)
            .unwrap_err()
            .code,
        "checkout_exists"
    );
    let intent = f.intent("retry");
    fs::create_dir(&intent.destination).unwrap();
    let directory = storage::binding(&intent.destination).unwrap();
    fs::write(intent.destination.join("foreign"), "sentinel").unwrap();
    assert_eq!(
        prepare(&intent, &directory, false).unwrap_err().code,
        "git_ambiguous"
    );
    fs::remove_file(intent.destination.join("foreign")).unwrap();
    let r = prepare(&intent, &directory, true).unwrap();
    assert_eq!(prepare(&intent, &directory, true).unwrap(), r);
    fs::write(
        intent.destination.join("tracked"),
        "partial or user changes",
    )
    .unwrap();
    assert_eq!(
        prepare(&intent, &directory, true).unwrap_err().code,
        "git_incomplete"
    );
    let moved = f.path("moved");
    fs::rename(&intent.destination, &moved).unwrap();
    fs::create_dir(&intent.destination).unwrap();
    assert!(inspect(&intent, &r).is_err());
    assert!(removal_check(&intent, &r).is_err());
    assert_eq!(removed(&intent, &r).unwrap_err().code, "checkout_ambiguous");
    assert_eq!(
        fs::read_to_string(moved.join("tracked")).unwrap(),
        "partial or user changes"
    );
    assert!(destination(&f.path("../bad")).is_err());
    assert!(destination(Path::new("/")).is_err());
}

#[test]
fn a_remote_only_branch_name_needs_an_explicit_source() {
    let f = Fixture::new();
    git(
        &f.source,
        &["update-ref", "refs/remotes/origin/review", "HEAD"],
    );
    git(
        &f.source,
        &["update-ref", "refs/remotes/upstream/review", "HEAD"],
    );
    git(
        &f.source,
        &["update-ref", "refs/remotes/origin/team/nested", "HEAD"],
    );
    let refused = discover(&f.source, &f.path("review"), "review".into(), true, None).unwrap_err();
    assert_eq!(refused.code, "git_branch");
    assert!(
        refused.message.contains("--from origin/review"),
        "{refused}"
    );
    assert_eq!(
        refused.context["remote_branches"],
        serde_json::json!(["origin/review", "upstream/review"])
    );
    let gate = require_source_choice(&Git::installed().unwrap(), &f.source, "review", Some("a"))
        .unwrap_err();
    assert!(
        gate.message.contains("--repo-from a=origin/review") && !gate.message.contains("--from "),
        "{gate}"
    );
    assert_eq!(gate.context["repository"], "a");
    for from in ["origin/review", "upstream/review", "HEAD"] {
        let intent = discover(
            &f.source,
            &f.path("review"),
            "review".into(),
            true,
            Some(from.into()),
        )
        .unwrap();
        assert_eq!(intent.commit, f.commit);
    }
    // Only an exact `<remote>/<branch>` name counts.
    discover(&f.source, &f.path("nested"), "nested".into(), true, None).unwrap();
}

#[test]
fn unsupported_repository_modes_refuse_before_creating_paths() {
    for mode in [
        "bare",
        "sparse",
        "filter",
        "attributes",
        "submodule",
        "partial",
        "unborn",
        "sha256",
        "shallow",
    ] {
        let f = Fixture::new();
        let source = match mode {
            "bare" => {
                let p = f.path("bare");
                git(&f.source, &["clone", "--bare", ".", p.to_str().unwrap()]);
                p
            }
            "shallow" => {
                let p = f.path("shallow");
                git(
                    &f.source,
                    &[
                        "clone",
                        "--depth=1",
                        &format!("file://{}", f.source.display()),
                        p.to_str().unwrap(),
                    ],
                );
                p
            }
            "sha256" | "unborn" => {
                let p = f.path("other");
                fs::create_dir(&p).unwrap();
                git(
                    &p,
                    &[
                        "init",
                        if mode == "sha256" {
                            "--object-format=sha256"
                        } else {
                            "--object-format=sha1"
                        },
                    ],
                );
                if mode == "sha256" {
                    git(&p, &["commit", "--allow-empty", "-m", "sha256"]);
                }
                p
            }
            "sparse" => {
                git(&f.source, &["config", "core.sparseCheckout", "true"]);
                f.source.clone()
            }
            "filter" => {
                git(&f.source, &["config", "filter.custom.smudge", "false"]);
                f.source.clone()
            }
            "partial" => {
                git(&f.source, &["config", "remote.origin.promisor", "true"]);
                f.source.clone()
            }
            "attributes" => {
                // Matches no fixture file: the host's own LFS setup would filter it.
                fs::write(f.source.join(".gitattributes"), "*.psd filter=lfs\n").unwrap();
                git(&f.source, &["add", ".gitattributes"]);
                git(&f.source, &["commit", "-m", "attributes"]);
                f.source.clone()
            }
            "submodule" => {
                git(
                    &f.source,
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("160000,{},nested", f.commit),
                    ],
                );
                git(&f.source, &["commit", "-m", "gitlink"]);
                f.source.clone()
            }
            _ => unreachable!(),
        };
        let error =
            discover(&source, &f.path("destination"), "new".into(), true, None).expect_err(mode);
        if !matches!(mode, "bare" | "unborn") {
            assert_eq!(error.code, "git_mode", "{mode}");
            assert!(
                error.message.contains("hub workspace attach"),
                "{mode}: {error}"
            );
        }
        assert!(!f.path("destination").exists());
    }
}

#[test]
fn committed_attributes_without_a_filter_apply_in_the_checkout() {
    let f = Fixture::new();
    fs::create_dir(f.source.join("nested")).unwrap();
    fs::write(
        f.source.join(".gitattributes"),
        "# filter=lfs is not used here\n*.txt text eol=crlf\n*.bin -filter binary\nfilter=name diff\n",
    )
    .unwrap();
    fs::write(
        f.source.join("nested/.gitattributes"),
        b"*.gen linguist-generated\n# \xff",
    )
    .unwrap();
    fs::write(f.source.join("note.txt"), "a\n").unwrap();
    git(&f.source, &["add", "--all"]);
    git(&f.source, &["commit", "-m", "attributes"]);
    let (intent, receipt) = f.create("attributes");
    assert_eq!(
        fs::read(intent.destination.join("note.txt")).unwrap(),
        b"a\r\n"
    );
    remove(&intent, &receipt).unwrap();
    assert!(!intent.destination.exists());

    // A macro in a nested file selects a filter just as a plain pattern does.
    fs::write(
        f.source.join("nested/.gitattributes"),
        "[attr]large\tfilter=lfs -text\n",
    )
    .unwrap();
    git(&f.source, &["commit", "-am", "filter"]);
    let refused = discover(&f.source, &f.path("filtered"), "f".into(), true, None).unwrap_err();
    assert!(refused.message.contains("filter"), "{refused}");
}

#[test]
fn reciprocal_registration_and_metadata_replacement_are_required() {
    let f = Fixture::new();
    let (intent, receipt) = f.create("alpha");
    let backlink = receipt.administration.path.join("gitdir");
    fs::write(&backlink, format!("{}\n", f.source.join(".git").display())).unwrap();
    assert_eq!(
        inspect(&intent, &receipt).unwrap_err().code,
        "git_registration"
    );
    fs::write(
        &backlink,
        format!("{}\n", intent.destination.join(".git").display()),
    )
    .unwrap();
    inspect(&intent, &receipt).unwrap();
    fs::rename(&receipt.administration.path, f.path("old-admin")).unwrap();
    fs::create_dir(&receipt.administration.path).unwrap();
    assert!(inspect(&intent, &receipt).is_err());
}
