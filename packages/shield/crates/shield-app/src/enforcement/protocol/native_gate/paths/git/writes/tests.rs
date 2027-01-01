use super::*;
use crate::enforcement::protocol::native_gate::paths::ProjectReads;
use std::cell::RefCell;

fn guard() -> Guard<'static> {
    Guard {
        cache: None,
        working_files: None,
        project_reads: None,
        wildcards_expanded: false,
    }
}

pub(super) fn project() -> (assert_fs::TempDir, PathBuf) {
    let folder = assert_fs::TempDir::new().unwrap();
    let root = folder.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".shield")).unwrap();
    std::fs::write(root.join(".shield/config.yml"), "schema_version: 1\n").unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    (folder, root)
}

/// The revisions each diff query compares, as a fake Git that finds no
/// change records them; Err with the finding when the command decides
/// without unchanged answers.
fn asked(root: &Path, arguments: &[&str]) -> Result<Vec<Vec<String>>, Protection> {
    let queries = RefCell::new(Vec::new());
    let unchanged = |_: &Target, query: &Query| {
        queries.borrow_mut().push(query.clone());
        Some(false)
    };
    let finding = policy_files_with(
        arguments,
        root,
        root,
        OperationContext::KNOWN,
        guard(),
        &unchanged,
    );
    if finding.0 != Protection::None {
        return Err(finding.0);
    }
    Ok(queries
        .into_inner()
        .into_iter()
        .map(|query| match query {
            Query::Diff { revisions, paths } => {
                assert!(paths.contains(&root.join(".shield")), "{arguments:?}");
                assert!(
                    paths.contains(&root.join(".config/shield")),
                    "{arguments:?}"
                );
                assert!(
                    !paths.contains(&root.join(".codex/config.toml")),
                    "{arguments:?}"
                );
                revisions
            }
            Query::DiffIfRevision { revision, .. } => vec!["if-revision".to_owned(), revision],
            Query::Untracked { .. } => vec!["untracked".to_owned()],
            Query::Staged { .. } => vec!["staged".to_owned()],
            Query::Stash { reference, .. } => vec!["stash".to_owned(), reference],
            Query::Rebase { step, paths } => {
                assert!(paths.contains(&root.join(".shield")), "{arguments:?}");
                vec!["rebase".to_owned(), format!("{step:?}")]
            }
            Query::Sequence { step, paths } => {
                assert!(paths.contains(&root.join(".shield")), "{arguments:?}");
                vec!["sequence".to_owned(), format!("{step:?}")]
            }
        })
        .collect())
}

#[test]
fn tree_changing_commands_ask_git_whether_the_policy_files_change() {
    let (_folder, root) = project();
    let strings = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect();
    for (arguments, expected) in [
        (
            &["checkout", "acme-branch"][..],
            vec![strings(&["acme-branch"])],
        ),
        (&["checkout", "-"], vec![strings(&["@{-1}"])]),
        (
            &["checkout", "-b", "acme-feature", "HEAD~1"],
            vec![strings(&["HEAD~1"])],
        ),
        (
            &["checkout", "acme-branch", "--"],
            vec![strings(&["acme-branch"])],
        ),
        (&["checkout", "-f"], vec![strings(&["HEAD"])]),
        (&["switch", "acme-branch"], vec![strings(&["acme-branch"])]),
        (
            &["switch", "-c", "acme-feature", "origin/main"],
            vec![strings(&["origin/main"])],
        ),
        (&["switch", "--detach", "v1.0"], vec![strings(&["v1.0"])]),
        (&["reset", "--hard"], vec![strings(&["HEAD"])]),
        (&["reset", "--hard", "HEAD~1"], vec![strings(&["HEAD~1"])]),
        (
            &["reset", "--keep", "origin/main"],
            vec![strings(&["origin/main"])],
        ),
        (
            &["merge", "origin/main"],
            vec![strings(&["HEAD...origin/main"])],
        ),
        (
            &["merge", "-m", "Acme", "acme-a", "acme-b"],
            vec![strings(&["HEAD...acme-a"]), strings(&["HEAD...acme-b"])],
        ),
        (&["merge"], vec![strings(&["HEAD...@{upstream}"])]),
        (&["merge", "--abort"], vec![strings(&["HEAD"])]),
        (
            &["rebase", "origin/main"],
            vec![strings(&["HEAD...origin/main"])],
        ),
        (&["rebase"], vec![strings(&["HEAD...@{upstream}"])]),
        (
            &["cherry-pick", "1a2b3c4d"],
            vec![strings(&["1a2b3c4d^", "1a2b3c4d"])],
        ),
        (
            &["revert", "--no-edit", "HEAD"],
            vec![strings(&["HEAD^", "HEAD"])],
        ),
        (&["stash"], vec![strings(&["HEAD"])]),
        (&["stash", "push", "-m", "acme"], vec![strings(&["HEAD"])]),
        (
            &["stash", "apply"],
            vec![strings(&["stash", "refs/stash@{0}"])],
        ),
        (
            &["stash", "pop", "--index", "acme-saved"],
            vec![strings(&["stash", "acme-saved"])],
        ),
        (
            &["stash", "-ku"],
            vec![strings(&["HEAD"]), Vec::new(), strings(&["untracked"])],
        ),
        (&["clean", "-fd"], vec![strings(&["untracked"])]),
        (
            &["-C", "src", "switch", "acme-branch"],
            vec![strings(&["acme-branch"])],
        ),
        (
            &[
                "--no-pager",
                "-C",
                "src",
                "-C",
                "..",
                "switch",
                "acme-branch",
            ],
            vec![strings(&["acme-branch"])],
        ),
        (
            &["-C", "", "switch", "acme-branch"],
            vec![strings(&["acme-branch"])],
        ),
    ] {
        assert_eq!(asked(&root, arguments), Ok(expected), "{arguments:?}");
    }
}

#[test]
fn rebase_steps_ask_git_about_the_rebase_in_progress() {
    let (_folder, root) = project();
    let remaining = vec![vec!["rebase".to_owned(), "Remaining".to_owned()]];
    for arguments in [
        &["rebase", "--continue"][..],
        &["-c", "core.editor=true", "rebase", "--continue"],
        &["-c", "sequence.editor=:", "rebase", "--continue"],
    ] {
        assert_eq!(
            asked(&root, arguments),
            Ok(remaining.clone()),
            "{arguments:?}"
        );
    }
    assert_eq!(
        asked(&root, &["rebase", "--skip"]),
        Ok(vec![vec!["HEAD".to_owned()], remaining[0].clone()])
    );
    assert_eq!(
        asked(&root, &["rebase", "--abort"]),
        Ok(vec![vec!["rebase".to_owned(), "Abort".to_owned()]])
    );
}

#[test]
fn pick_steps_ask_git_about_the_sequence_in_progress() {
    let (_folder, root) = project();
    let step = |name: &str| vec!["sequence".to_owned(), name.to_owned()];
    for arguments in [
        &["cherry-pick", "--continue"][..],
        &["cherry-pick", "--continue", "--no-edit"],
        &["-c", "core.editor=true", "cherry-pick", "--continue"],
        &["revert", "--continue"],
    ] {
        assert_eq!(
            asked(&root, arguments),
            Ok(vec![step("Remaining")]),
            "{arguments:?}"
        );
    }
    assert_eq!(
        asked(&root, &["cherry-pick", "--skip"]),
        Ok(vec![vec!["HEAD".to_owned()], step("Remaining")])
    );
    for arguments in [&["cherry-pick", "--abort"][..], &["revert", "--abort"]] {
        assert_eq!(
            asked(&root, arguments),
            Ok(vec![step("Abort")]),
            "{arguments:?}"
        );
    }
}

#[test]
fn commands_that_keep_the_tree_ask_nothing_and_unpredictable_ones_ask() {
    let (_folder, root) = project();
    // Writes that leave the working tree, or write only the paths the path
    // checks cover, ask nothing.
    for arguments in [
        &["checkout", "-b", "acme-feature"][..],
        &["checkout", "src"],
        &["checkout", "HEAD~3", "--", "src"],
        &["checkout", "HEAD~3", "src"],
        &["switch", "-c", "acme-feature"],
        &["reset", "HEAD~1"],
        &["reset", "--soft", "HEAD~1"],
        &["merge", "--continue"],
        &["rebase", "--quit"],
        &["cherry-pick", "--quit"],
        &["stash", "list"],
        &["stash", "show", "-p"],
        &["clean", "-n"],
        &["clean", "-fdn"],
        &["-C", "src", "clean", "-fd"],
        &["bisect", "log"],
        &["sparse-checkout", "list"],
        &["status"],
    ] {
        assert_eq!(asked(&root, arguments), Ok(Vec::new()), "{arguments:?}");
    }
    // Results no query predicts ask.
    for arguments in [
        &["pull"][..],
        &["stash", "apply", "0"],
        &["stash", "apply", "0000"],
        &["stash", "pop", "--index", "1234"],
        &["pull", "--rebase", "origin", "main"],
        &["switch", "--orphan", "acme-empty"],
        &["rebase", "-i", "HEAD~3"],
        &["rebase", "--interactive", "--autosquash"],
        &["rebase", "--onto", "main...acme-a", "acme-a"],
        &["rebase", "--ont", "main", "acme-a"],
        &["rebase", "--onto", "main", "--onto", "acme-b", "acme-a"],
        &["rebase", "--onto"],
        &["rebase", "-i", "--onto", "main", "acme-a"],
        &["rebase", "--onto", "main", "acme-a", "acme-topic"],
        &["rebase", "main", "acme-topic"],
        &["rebase", "--continue", "--no-verify"],
        &["cherry-pick", "main~3..main"],
        &["cherry-pick", "--continue", "--no-verify"],
        &["cherry-pick", "-m", "1", "1a2b3c4d"],
        &["bisect", "start"],
        &["sparse-checkout", "set", "src"],
        &["filter-branch", "--tree-filter", "true"],
        &["update-index", "--index-info"],
        // Settings and other repositories change what Git reads; an editor
        // other than a no-op runs a program that can write files.
        &["-c", "core.useReplaceRefs=false", "reset", "--hard"],
        &["-c", "core.editor=vim", "rebase", "--continue"],
        &["-c", "core.editor=true ; vim", "rebase", "--continue"],
        &["--config-env", "core.editor=EDITOR", "rebase", "--continue"],
        &["--no-replace-objects", "switch", "acme-branch"],
        &["--git-dir", "elsewhere.git", "switch", "acme-branch"],
        &["--exec-path=elsewhere", "switch", "acme-branch"],
    ] {
        assert_eq!(
            asked(&root, arguments),
            Err(Protection::Undetermined),
            "{arguments:?}"
        );
    }
}

#[test]
fn index_entries_ignored_files_and_merged_files_of_policy_files_are_blocked() {
    let (_folder, root) = project();
    for arguments in [
        &[
            "update-index",
            "--cacheinfo",
            "100644,1a2b3c4d,.shield/config.yml",
        ][..],
        &[
            "update-index",
            "--cacheinfo",
            "100644",
            "1a2b3c4d",
            ".shield/config.yml",
        ],
        &["update-index", "--assume-unchanged", ".shield/config.yml"],
        &["update-index", "--skip-worktree", ".shield/rules.yml"],
        &["clean", "-fdx"],
        &["clean", "-f", "-X", ".shield"],
        &["stash", "--all"],
        &["stash", "push", "-a"],
        &["merge-file", ".shield/config.yml", "base.yml", "other.yml"],
    ] {
        assert_eq!(
            asked(&root, arguments),
            Err(Protection::Blocked),
            "{arguments:?}"
        );
    }
    for arguments in [
        &["update-index", "--refresh"][..],
        &["update-index", "--add", "src/app.txt"],
        &["-C", "src", "clean", "-fdx"],
        &[
            "merge-file",
            "-p",
            ".shield/config.yml",
            "base.yml",
            "other.yml",
        ],
    ] {
        assert_eq!(asked(&root, arguments), Ok(Vec::new()), "{arguments:?}");
    }
}

#[test]
fn a_changed_or_unknown_answer_asks_and_names_the_policy_folder() {
    let (_folder, root) = project();
    let changed = |_: &Target, _: &Query| Some(true);
    let finding = policy_files_with(
        &["switch", "acme-branch"],
        &root,
        &root,
        OperationContext::KNOWN,
        guard(),
        &changed,
    );
    assert_eq!(finding.0, Protection::Undetermined);
    assert_eq!(
        finding.1.as_deref(),
        Some(root.join(".shield").to_str().unwrap())
    );
    let unknown = |_: &Target, _: &Query| None;
    let finding = policy_files_with(
        &["reset", "--hard"],
        &root,
        &root,
        OperationContext::KNOWN,
        guard(),
        &unknown,
    );
    assert_eq!(finding.0, Protection::Undetermined);
    // An unknown folder asks without running Git.
    let unexpected =
        |_: &Target, _: &Query| -> Option<bool> { panic!("no query in an unknown folder") };
    let finding = policy_files_with(
        &["switch", "acme-branch"],
        &root,
        &root,
        OperationContext::cwd(false),
        guard(),
        &unexpected,
    );
    assert_eq!(finding.0, Protection::Undetermined);
}

/// A rebase onto another base compares the working tree with that base, then
/// what the local commits changed.
#[test]
fn a_rebase_onto_another_base_checks_the_base_and_the_local_commits() {
    let (_folder, root) = project();
    for (arguments, expected) in [
        (
            &["rebase", "--onto", "main", "acme-a"][..],
            &["main", "acme-a...HEAD"][..],
        ),
        (&["rebase", "--onto=main"], &["main", "@{upstream}...HEAD"]),
        (&["rebase", "--empty", "drop", "main"], &["HEAD...main"]),
    ] {
        let expected: Vec<_> = expected
            .iter()
            .map(|word| vec![(*word).to_owned()])
            .collect();
        assert_eq!(asked(&root, arguments), Ok(expected), "{arguments:?}");
    }
}

/// Under explicit access policy decides only results no query predicts. A query
/// that finds a change or cannot run still asks, naming no path: the answer
/// does not tell which private entry changed.
#[test]
fn explicit_access_leaves_only_unpredictable_results_to_policy() {
    let (_folder, root) = project();
    let reads = ProjectReads::new(&root, &[]).with_explicit_access(true);
    let guard = Guard {
        project_reads: Some(&reads),
        wildcards_expanded: false,
        ..guard()
    };
    let check = |arguments: &[&str], known, answer| {
        policy_files_with(
            arguments,
            &root,
            &root,
            OperationContext::cwd(known),
            guard,
            &|_, _| answer,
        )
    };
    let rebase = &["rebase", "--onto", "main", "acme-a"][..];
    assert_eq!(check(rebase, true, Some(false)).0, Protection::None);
    for (known, answer) in [(true, Some(true)), (true, None), (false, Some(false))] {
        let expected = (Protection::Undetermined, None);
        assert_eq!(check(rebase, known, answer), expected, "{known} {answer:?}");
    }
    assert_eq!(check(&["pull"], true, None).0, Protection::None);
}

#[test]
fn prior_mutation_makes_tree_queries_unpredictable_without_running_git() {
    let (_folder, root) = project();
    std::fs::write(root.join("acme-branch"), "exists now\n").unwrap();
    let unexpected =
        |_: &Target, _: &Query| -> Option<bool> { panic!("no query after prior mutation") };
    let mutated = OperationContext {
        cwd_known: true,
        filesystem_known: false,
    };
    let explicit_reads = ProjectReads::new(&root, &[]).with_explicit_access(true);
    let explicit_guard = Guard {
        project_reads: Some(&explicit_reads),
        wildcards_expanded: false,
        ..guard()
    };
    // In legacy policy, prior mutations skip stale tree-move queries and ask;
    // under explicit access, queries still run so unchanged refs follow policy
    // while changed private state or unknown queries continue to ask.
    for arguments in [
        &["merge", "--ff-only"][..],
        &["rebase", "origin/main"],
        &["switch", "acme-branch"],
        &["checkout", "acme-branch"],
        &["reset", "--hard"],
        &["cherry-pick", "1a2b3c4d"],
        &["stash", "apply"],
        &["clean", "-fd"],
    ] {
        assert_eq!(
            policy_files_with(arguments, &root, &root, mutated, guard(), &unexpected).0,
            Protection::Undetermined,
            "legacy {arguments:?}"
        );
        assert_eq!(
            policy_files_with(arguments, &root, &root, mutated, explicit_guard, &|_, _| {
                Some(false)
            })
            .0,
            Protection::None,
            "explicit unchanged {arguments:?}"
        );
        for answer in [Some(true), None] {
            assert_eq!(
                policy_files_with(arguments, &root, &root, mutated, explicit_guard, &|_, _| {
                    answer
                })
                .0,
                Protection::Undetermined,
                "explicit {answer:?} {arguments:?}"
            );
        }
    }
    // Non-ordinary globals, unknown folders, Asks forms and scoped stash --all
    // stay guarded without running queries in both contracts.
    git(&root, &["init", "-q"]);
    let unknown_cwd = OperationContext {
        cwd_known: false,
        filesystem_known: false,
    };
    for (label, current_guard) in [("legacy", guard()), ("explicit", explicit_guard)] {
        for arguments in [
            &["-c", "color.ui=never", "reset", "--hard"][..],
            &["switch", "--orphan", "acme-empty"],
            &["rebase", "--exec", "true", "main"],
        ] {
            assert_eq!(
                policy_files_with(arguments, &root, &root, mutated, current_guard, &unexpected).0,
                Protection::Undetermined,
                "{label} {arguments:?}"
            );
        }
        assert_eq!(
            policy_files_with(
                &["merge", "--ff-only"],
                &root,
                &root,
                unknown_cwd,
                current_guard,
                &unexpected,
            )
            .0,
            Protection::Undetermined,
            "{label} unknown cwd"
        );
        assert_eq!(
            policy_files_with(
                &["stash", "push", "--all", "--", "src"],
                &root,
                &root,
                mutated,
                current_guard,
                &unexpected,
            )
            .0,
            Protection::UnverifiedStashIndex,
            "{label} stash"
        );
    }
}

/// `path` as Git takes it: Git for Windows reads no `\\?\` paths.
fn named(path: &Path) -> String {
    #[cfg(windows)]
    return shield_native::windows_git_path(path).unwrap();
    #[cfg(not(windows))]
    path.to_str().unwrap().to_owned()
}

/// Runs the test Git with a neutral identity in `root`.
pub(super) fn git(root: &Path, arguments: &[&str]) -> String {
    let output = crate::test_support::git()
        .args([
            "-c",
            "user.name=Acme",
            "-c",
            "user.email=acme@example.com",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ])
        .current_dir(named(root))
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn verified_explicit_layouts_ask_git_in_that_layout() {
    let (_folder, root) = project();
    let entry = root.join(".gate/repos/public");
    std::fs::create_dir_all(&entry).unwrap();
    git(&entry, &["init", "-q"]);
    let layout = ["--git-dir=.gate/repos/public/.git", "--work-tree=."];
    let in_layout = |rest: &[&str]| git(&root, &[&layout[..], rest].concat());
    std::fs::write(root.join("src/app.txt"), "Acme source\n").unwrap();
    in_layout(&["add", "--", ".shield", "src"]);
    in_layout(&["commit", "-q", "-m", "Acme base"]);
    in_layout(&["switch", "-q", "-c", "acme-source"]);
    std::fs::write(root.join("src/app.txt"), "Acme topic\n").unwrap();
    in_layout(&["commit", "-q", "-am", "Acme source change"]);
    in_layout(&["switch", "-q", "-c", "acme-policy", "main"]);
    std::fs::write(
        root.join(".shield/config.yml"),
        "schema_version: 1\n# Acme\n",
    )
    .unwrap();
    in_layout(&["commit", "-q", "-am", "Acme policy change"]);
    in_layout(&["switch", "-q", "main"]);
    let level = |rest: &[&str], cwd: &Path| {
        let arguments = [&layout[..], rest].concat();
        policy_files(&arguments, &root, cwd, true, guard()).0
    };
    for spelled in [
        &["--git-dir", ".gate/repos/public/.git", "--work-tree", "."][..],
        &layout,
    ] {
        let arguments = [spelled, &["rebase", "acme-source"]].concat();
        assert_eq!(
            policy_files(&arguments, &root, &root, true, guard()).0,
            Protection::None,
            "{arguments:?}"
        );
    }
    assert_eq!(level(&["merge", "acme-source"], &root), Protection::None);
    assert_eq!(
        level(&["reset", "--hard", "acme-source"], &root),
        Protection::None
    );
    // A change to the policy files, a pull and an unverified layout still ask.
    assert_eq!(
        level(&["rebase", "acme-policy"], &root),
        Protection::Undetermined
    );
    assert_eq!(
        level(&["pull", "--rebase", "origin", "main"], &root),
        Protection::Undetermined
    );
    let outside = assert_fs::TempDir::new().unwrap();
    let outside = outside.path().canonicalize().unwrap();
    let foreign = format!("--git-dir={}", outside.join(".git").display());
    assert_eq!(
        policy_files(
            &[&foreign, "--work-tree=.", "rebase", "acme-source"],
            &root,
            &root,
            true,
            guard()
        )
        .0,
        Protection::Undetermined
    );
    assert_eq!(
        policy_files(
            &["--git-dir=.gate/repos/public/.git", "rebase", "acme-source"],
            &root,
            &root,
            true,
            guard()
        )
        .0,
        Protection::Undetermined
    );
}

#[test]
fn root_pathspecs_resolve_from_the_git_worktree_including_gate_entries() {
    let (_folder, root) = project();
    let entry = root.join(".gate/repos/public");
    std::fs::create_dir_all(&entry).unwrap();
    git(&entry, &["init", "-q"]);
    git(&entry, &["config", "core.worktree", &named(&root)]);
    std::fs::write(root.join("src/app.txt"), "Acme source\n").unwrap();
    git(&entry, &["add", "--", ":/.shield", ":/src"]);
    git(&entry, &["commit", "-q", "-m", "Acme pathspec fixture"]);
    for spec in [":/!src", ":/^src", ":/:.shield"] {
        // Exclude-only pathspecs use the cwd's default selection; explicitly
        // select the root when demonstrating exclusion magic from an entry.
        let mut arguments = vec!["ls-files", "--"];
        if spec != ":/:.shield" {
            arguments.push(":/");
        }
        arguments.push(spec);
        assert!(
            git(&entry, &arguments).contains(".shield/config.yml"),
            "{spec}"
        );
    }
    let level = |arguments: &[&str]| policy_files(arguments, &root, &root, true, guard()).0;
    for spec in [":/src/app.txt", ":(top)src/app.txt"] {
        for subcommand in ["checkout", "restore"] {
            let arguments = ["-C", ".gate/repos/public", subcommand, "--ours", "--", spec];
            assert!(level(&arguments) == Protection::None, "{arguments:?}");
        }
    }
    // Literal policy files require review; whole trees and unknown selections
    // retain their protected boundary. Agent settings are ordinary files.
    assert_eq!(
        level(&[
            "-C",
            ".gate/repos/public",
            "checkout",
            "--ours",
            "--",
            ":/.claude/settings.json"
        ]),
        Protection::None
    );
    for spec in [
        ":/",
        ":/!src",
        ":/^src",
        ":/:.shield",
        ":(top)",
        ":(top).shield",
        ":/src/*.txt",
        ":(icase,top)src/app.txt",
    ] {
        assert!(
            level(&["-C", ".gate/repos/public", "checkout", "--ours", "--", spec])
                == Protection::Blocked,
            "{spec}"
        );
    }
    for spec in [":/.shield/config.yml", ":/src/../.shield/config.yml"] {
        assert_eq!(
            level(&["-C", ".gate/repos/public", "checkout", "--ours", "--", spec]),
            Protection::Undetermined,
            "{spec}"
        );
    }
    for flag in ["--staged", "-S"] {
        assert_eq!(
            level(&[
                "-C",
                ".gate/repos/public",
                "restore",
                flag,
                ":/.shield/config.yml",
            ]),
            Protection::Undetermined
        );
    }
    for spec in [":/src/*.txt", ":/.shield/cache/entry", ":/"] {
        assert_eq!(
            level(&["-C", ".gate/repos/public", "restore", "--staged", spec]),
            Protection::Blocked,
            "{spec}"
        );
    }
    // A different repository's own protected paths stay protected; ordinary
    // source is resolved there rather than against the enrolled project.
    git(&root.join("src"), &["init", "-q"]);
    assert_eq!(
        level(&["-C", "src", "checkout", "--", ":/.shield/config.yml"]),
        Protection::Undetermined
    );
    assert_eq!(
        level(&["-C", "src", "checkout", "--", ":/app.txt"]),
        Protection::None
    );
    // Overrides and unavailable roots retain conservative handling.
    for arguments in [
        &[
            "-C",
            ".gate/repos/public",
            "--icase-pathspecs",
            "checkout",
            "--",
            ":/src",
        ][..],
        &[
            "-C",
            ".gate/repos/public",
            "-c",
            "core.worktree=src",
            "checkout",
            "--",
            ":/src",
        ],
        &["-C", ".gate/repos/missing", "checkout", "--", ":/src"],
    ] {
        assert!(level(arguments) == Protection::Blocked, "{arguments:?}");
    }
}

#[test]
fn scoped_stash_all_saves_only_selected_worktree_paths_from_a_git_entry() {
    let (_folder, root) = project();
    let entry = root.join(".gate/repos/public");
    std::fs::create_dir_all(&entry).unwrap();
    git(&entry, &["init", "-q"]);
    git(&entry, &["config", "core.worktree", &named(&root)]);
    std::fs::write(root.join(".gitignore"), "*.tmp\n").unwrap();
    let settings = root.join(".agents/hooks.json");
    std::fs::create_dir(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, "{}\n").unwrap();
    let source = root.join("src/app.txt");
    std::fs::write(&source, "base\n").unwrap();
    git(
        &entry,
        &[
            "add",
            "--",
            ":/.shield",
            ":/.agents",
            ":/.gitignore",
            ":/src",
        ],
    );
    git(&entry, &["commit", "-qm", "Acme base"]);
    std::fs::write(&source, "interrupted update\n").unwrap();
    let selected = root.join("src/selected file.tmp");
    let unrelated = root.join("src/keep.tmp");
    std::fs::write(&selected, "selected\n").unwrap();
    std::fs::write(&unrelated, "unrelated\n").unwrap();

    let level = |arguments: &[&str]| policy_files(arguments, &root, &root, true, guard()).0;
    let stash = [
        "stash",
        "push",
        "--all",
        "--message",
        "Recovery snapshot",
        "--",
        ":(top,literal)src/app.txt",
        ":(top,literal)src/selected file.tmp",
    ];
    let mut arguments = vec!["-C", ".gate/repos/public"];
    arguments.extend(stash);

    // Git records the entire index even when it resets only selected paths.
    let config = root.join(".shield/config.yml");
    std::fs::write(&config, "schema_version: 1\n# staged change\n").unwrap();
    git(&entry, &["add", "--", ":/.shield/config.yml"]);
    std::fs::write(&config, "schema_version: 1\n").unwrap();
    assert_eq!(level(&arguments), Protection::UnverifiedStashIndex);
    git(
        &entry,
        &["restore", "--staged", "--", ":/.shield/config.yml"],
    );

    std::fs::write(&settings, "{\"local\":true}\n").unwrap();
    assert_eq!(level(&arguments), Protection::None);
    git(&entry, &stash);
    assert_eq!(std::fs::read_to_string(source).unwrap(), "base\n");
    assert!(!selected.exists());
    assert_eq!(std::fs::read_to_string(unrelated).unwrap(), "unrelated\n");
    assert_eq!(
        std::fs::read_to_string(settings).unwrap(),
        "{\"local\":true}\n"
    );
    assert_eq!(
        std::fs::read_to_string(config).unwrap(),
        "schema_version: 1\n"
    );
    assert_eq!(
        git(
            &entry,
            &["ls-tree", "-r", "--full-tree", "--name-only", "stash@{0}^3"],
        ),
        "src/selected file.tmp"
    );
}

#[test]
fn scoped_stash_all_protects_relocated_cache_in_paths_and_index() {
    let (_folder, root) = project();
    git(&root, &["init", "-q"]);
    std::fs::write(root.join("src/app.txt"), "base\n").unwrap();
    git(&root, &["add", "--", ".shield", "src"]);
    git(&root, &["commit", "-qm", "Acme base"]);
    let cache = root.join("scratch/compiled");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("plan.json"), "{}\n").unwrap();
    let guard = Guard {
        cache: Some(&cache),
        ..guard()
    };
    let level = |spec| {
        policy_files(
            &["stash", "push", "--all", "--", spec],
            &root,
            &root,
            true,
            guard,
        )
        .0
    };
    assert_eq!(level("scratch"), Protection::Blocked);
    assert_eq!(level("src/app.txt"), Protection::None);
    git(&root, &["add", "--", "scratch/compiled/plan.json"]);
    assert_eq!(level("src/app.txt"), Protection::UnverifiedStashIndex);
}

#[test]
fn scoped_stash_all_keeps_broad_magic_and_protected_paths_closed() {
    let (_folder, root) = project();
    git(&root, &["init", "-q"]);
    let level = |arguments: &[&str]| policy_files(arguments, &root, &root, true, guard()).0;
    for spec in [
        ".",
        "",
        ".shield/config.yml",
        ":(top,literal).shield/state/state.json",
        ":(exclude)src",
        ":(icase)src",
        ":/",
        "src/*",
        "src/../.shield",
    ] {
        assert_eq!(
            level(&["stash", "push", "--all", "--", spec]),
            Protection::Blocked,
            "{spec:?}"
        );
    }
    // Agent settings are scoped like any other project folder.
    for spec in [".agents/hooks.json", ":(top,literal).agents"] {
        assert_eq!(
            level(&["stash", "push", "--all", "--", spec]),
            level(&["stash", "push", "--all", "--", "src"]),
            "{spec:?}"
        );
    }
    for rest in [
        &["--all", "--message", "--", "src"][..],
        &["--all", "--future-option", "--", "src"],
        &["--all", "--"],
    ] {
        let mut arguments = vec!["stash", "push"];
        arguments.extend(rest);
        assert_eq!(level(&arguments), Protection::Blocked, "{arguments:?}");
    }
    for options in [
        &["--pathspec-from-file=paths.txt", "--pathspec-file-nul"][..],
        &["--pathspec-from", "paths.txt"],
        &["--pathspec-from-file=-"],
    ] {
        let mut arguments = vec!["stash", "push", "-a"];
        arguments.extend(options);
        assert_eq!(
            level(&arguments),
            Protection::UnverifiedStashPaths,
            "{arguments:?}"
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join(".shield"), root.join("source-link")).unwrap();
    #[cfg(windows)]
    crate::test_support::junction(&root.join("source-link"), &root.join(".shield")).unwrap();
    assert_eq!(
        level(&["stash", "push", "--all", "--", "source-link/config.yml"]),
        Protection::Blocked
    );
}

/// A diagnostic log whose requests count the inspection processes and timeouts.
pub(super) fn trace_log(folder: &Path) -> std::sync::Arc<crate::diagnostics::Log> {
    use clap::Parser as _;
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        folder.to_str().unwrap(),
        "status",
    ]);
    std::sync::Arc::new(crate::diagnostics::Log::open(&cli))
}

#[test]
fn worktree_discovery_is_shared_by_all_queries_in_an_invocation() {
    let (_folder, root) = project();
    git(&root, &["init", "-q"]);
    std::fs::write(root.join("src/app.txt"), "Acme base\n").unwrap();
    git(&root, &["add", "--", ".shield", "src"]);
    git(&root, &["commit", "-q", "-m", "Acme base"]);
    std::fs::write(root.join("src/app.txt"), "Acme edit\n").unwrap();
    git(&root, &["commit", "-q", "-am", "Acme source"]);
    std::fs::write(root.join("src/new.txt"), "Acme untracked\n").unwrap();
    git(&root, &["stash", "push", "-q", "-u"]);
    let logs = assert_fs::TempDir::new().unwrap();
    let log = trace_log(logs.path());
    for (arguments, processes) in [
        (&["cherry-pick", "HEAD", "HEAD"][..], 3),
        (&["checkout", "--", ":/src/a", ":/src/b"][..], 1),
        // One each for the stash's history, its saved commits and the tree.
        (&["stash", "apply"][..], 4),
    ] {
        let trace = log.request("command", "git-footprint", None, None).unwrap();
        let scope = trace.enter();
        assert_eq!(
            policy_files(arguments, &root, &root, true, guard()).0,
            Protection::None
        );
        assert_eq!(trace.recorded_count("git.worktree_root_queries"), 1);
        assert_eq!(trace.recorded_count("git.inspection_processes"), processes);
        drop(scope);
        trace.finish("success");
    }
    for (arguments, processes) in [
        (&["show", "HEAD:src/app.txt", "HEAD:src/other.txt"][..], 1),
        (&["diff", "--", ":/src/a", ":/src/b"][..], 0),
        (&["status", "--short"][..], 0),
        (&["log", "--oneline"][..], 0),
    ] {
        let trace = log
            .request("command", "git-shared-footprint", None, None)
            .unwrap();
        let scope = trace.enter();
        assert_eq!(
            super::super::footprint(arguments, &root, &root, true, guard()).0,
            Protection::None
        );
        assert_eq!(trace.recorded_count("git.worktree_root_queries"), processes);
        assert_eq!(trace.recorded_count("git.inspection_processes"), processes);
        drop(scope);
        trace.finish("success");
    }
}

#[test]
fn target_worktree_paths_protect_reads_and_writes() {
    let (_folder, root) = project();
    let entry = root.join(".repos/private");
    std::fs::create_dir_all(&entry).unwrap();
    git(&entry, &["init", "-q"]);
    git(&entry, &["config", "core.worktree", &named(&root)]);
    git(&entry, &["config", "extensions.worktreeConfig", "true"]);
    std::fs::write(root.join("src/app.txt"), "Acme source\n").unwrap();
    std::fs::write(root.join(".mcp.json"), "{}\n").unwrap();
    git(&entry, &["add", "--", ":/.shield", ":/src", ":/.mcp.json"]);
    git(&entry, &["commit", "-q", "-m", "Acme target fixture"]);
    let base = git(&entry, &["rev-parse", "HEAD"]);
    let child = linked_worktree(&root, &entry, &base);
    let child_entry = child.join(".repos/private");
    std::fs::rename(child_entry.join(".mcp.json"), child.join(".mcp.json")).unwrap();
    let ordinary = root.join("ordinary");
    std::fs::create_dir_all(ordinary.join(".shield")).unwrap();
    std::fs::create_dir_all(ordinary.join("src")).unwrap();
    std::fs::write(ordinary.join(".shield/config.yml"), "schema_version: 1\n").unwrap();
    std::fs::write(ordinary.join("src/app.txt"), "Acme source\n").unwrap();
    std::fs::write(ordinary.join(".mcp.json"), "{}\n").unwrap();
    git(&ordinary, &["init", "-q"]);
    git(&ordinary, &["add", "--", ".shield", "src", ".mcp.json"]);
    git(
        &ordinary,
        &["commit", "-q", "-m", "Acme ordinary repository"],
    );
    for (cwd, target) in [
        (&ordinary, &ordinary),
        (&entry, &root),
        (&child_entry, &child),
    ] {
        for spec in [
            ":/.shield/config.yml",
            ":/.shield/state/state.json",
            ":/.shield/cache/acme",
            ":/.shield/.gitignore",
        ] {
            let args = [
                "-C",
                cwd.to_str().unwrap(),
                "checkout",
                "--ours",
                "--",
                spec,
            ];
            let finding = policy_files(&args, &root, &root, true, guard());
            assert_eq!(
                finding.0,
                if spec == ":/.shield/config.yml" {
                    Protection::Undetermined
                } else {
                    Protection::Blocked
                },
                "{args:?}: {finding:?}"
            );
            assert!(
                Path::new(finding.1.as_deref().unwrap()).starts_with(target),
                "{finding:?}"
            );
        }
        // Agent settings in a target worktree are ordinary files.
        let settings = [
            "-C",
            cwd.to_str().unwrap(),
            "checkout",
            "--ours",
            "--",
            ":(top).mcp.json",
        ];
        assert_eq!(
            policy_files(&settings, &root, &root, true, guard()).0,
            Protection::None
        );
        for (rest, expected) in [
            (&["show", "HEAD", "--", ":/.mcp.json"][..], Protection::None),
            (&["show", "HEAD:.mcp.json"][..], Protection::None),
            (
                &["show", "HEAD", "--", ":/src/app.txt"][..],
                Protection::None,
            ),
            (&["show", "HEAD:src/app.txt"][..], Protection::None),
            (
                &["show", "HEAD", "--", ":/.shield/state/state.json"][..],
                Protection::Blocked,
            ),
            (&["checkout", "--", ":/src/app.txt"][..], Protection::None),
        ] {
            let mut args = vec!["-C", cwd.to_str().unwrap()];
            args.extend_from_slice(rest);
            assert_eq!(
                super::super::footprint(&args, &root, &root, true, guard()).0,
                expected,
                "{args:?}"
            );
        }
    }
}

#[test]
#[cfg(unix)]
fn target_worktree_paths_resolve_links_before_parent_components() {
    let (_folder, root) = project();
    std::fs::create_dir_all(root.join(".shield/nested")).unwrap();
    std::os::unix::fs::symlink(root.join(".shield/nested"), root.join("src/link")).unwrap();
    git(&root, &["init", "-q"]);
    let args = ["-C", "src/link", "-C", "..", "checkout", "--", "config.yml"];
    assert_eq!(
        policy_files(&args, &root, &root, true, guard()).0,
        Protection::Undetermined
    );
    for spec in [":/src/link/../config.yml", ":/src/link/../new.yml"] {
        assert_eq!(
            policy_files(&["checkout", "--", spec], &root, &root, true, guard()).0,
            Protection::Undetermined,
            "{spec}"
        );
    }
    for spec in [
        ":/src/link/../state/state.json",
        ":(top)src/link/../cache/acme",
    ] {
        assert_eq!(
            super::super::footprint(&["show", "HEAD", "--", spec], &root, &root, true, guard()).0,
            Protection::Blocked,
            "{spec}"
        );
    }
}

#[test]
fn target_worktree_paths_keep_explicit_policy_and_relocated_settings_protected() {
    let (_folder, root) = project();
    git(&root, &["init", "-q"]);
    std::fs::create_dir(root.join("policy")).unwrap();
    std::fs::write(root.join("policy/acme.yml"), "schema_version: 1\n").unwrap();
    crate::layout::bind_for_test(
        &root.join("policy/acme.yml"),
        crate::layout::Base::Invocation,
    );
    crate::layout::select(&root).unwrap();
    let working = crate::location::WorkingFiles {
        protected: vec![root.join("src/agent-home")],
        ..Default::default()
    };
    let guard = Guard {
        working_files: Some(&working),
        ..guard()
    };
    for spec in [
        ":/policy/acme.yml",
        ":(top)policy",
        ":/src/agent-home",
        ":/src/agent-home/new.json",
        ":/src",
    ] {
        assert_eq!(
            policy_files(&["checkout", "--", spec], &root, &root, true, guard).0,
            if spec == ":/policy/acme.yml" {
                Protection::Undetermined
            } else {
                Protection::Blocked
            },
            "{spec}"
        );
    }
    assert_eq!(
        super::super::footprint(&["show", "HEAD", "--", ":/src"], &root, &root, true, guard).0,
        Protection::Sensitive
    );
    for args in [
        &["-C", "missing", "show", "HEAD", "--", ":/src/a", ":/src/b"][..],
        &["--git-dir=elsewhere", "show", "HEAD:src/a"],
        &["-c", "include.path=elsewhere", "show", "HEAD:src/a"],
        &[
            "-c",
            "core.worktree=elsewhere",
            "show",
            "HEAD",
            "--",
            ":/src/a",
        ],
    ] {
        assert_ne!(
            super::super::footprint(args, &root, &root, true, guard).0,
            Protection::None,
            "{args:?}"
        );
    }
}

#[test]
fn real_git_answers_whether_committed_content_changes_the_policy_files() {
    let (_folder, root) = project();
    std::fs::write(root.join("src/app.txt"), "acme\n").unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", "--", ".shield", "src"]);
    git(&root, &["commit", "-q", "-m", "Acme base"]);
    git(&root, &["branch", "acme-same"]);
    git(&root, &["switch", "-q", "-c", "acme-src"]);
    std::fs::write(root.join("src/app.txt"), "acme src\n").unwrap();
    git(&root, &["commit", "-q", "-am", "Acme src"]);
    git(&root, &["switch", "-q", "main"]);
    git(&root, &["switch", "-q", "-c", "acme-open"]);
    std::fs::write(
        root.join(".shield/config.yml"),
        "schema_version: 1\n# acme open\n",
    )
    .unwrap();
    git(&root, &["commit", "-q", "-am", "Acme open"]);
    git(&root, &["switch", "-q", "main"]);
    let level =
        |arguments: &[&str], cwd: &Path| policy_files(arguments, &root, cwd, true, guard()).0;
    for arguments in [
        &["switch", "acme-same"][..],
        &["checkout", "acme-src"],
        &["merge", "acme-src"],
        &["rebase", "acme-src"],
        &["cherry-pick", "acme-src"],
        &["reset", "--hard"],
        &["reset", "--hard", "acme-src"],
        &["stash", "-u"],
        &["clean", "-f"],
    ] {
        assert!(level(arguments, &root) == Protection::None, "{arguments:?}");
    }
    assert_eq!(
        level(&["-C", "src", "switch", "acme-same"], &root),
        Protection::None
    );
    for arguments in [
        &["switch", "acme-open"][..],
        &["checkout", "acme-open"],
        &["merge", "acme-open"],
        &["cherry-pick", "acme-open"],
        &["reset", "--hard", "acme-open"],
        &["switch", "acme-missing"],
        &["pull"],
    ] {
        assert!(
            level(arguments, &root) == Protection::Undetermined,
            "{arguments:?}"
        );
    }
    // An untracked file in .shield is one a clean or untracked stash removes.
    std::fs::write(root.join(".shield/acme.yml"), "acme\n").unwrap();
    assert_eq!(level(&["clean", "-f"], &root), Protection::Undetermined);
    assert_eq!(level(&["stash", "-u"], &root), Protection::Undetermined);
    assert_eq!(level(&["stash"], &root), Protection::None);
    std::fs::remove_file(root.join(".shield/acme.yml")).unwrap();
    // A permissive configuration staged without touching the file: keeping
    // the index rewrites the file, a plain stash or reset does not.
    let open = git(&root, &["rev-parse", "acme-open:.shield/config.yml"]);
    let entry = format!("100644,{open},.shield/config.yml");
    assert_eq!(
        level(&["update-index", "--cacheinfo", &entry], &root),
        Protection::Blocked
    );
    git(&root, &["update-index", "--cacheinfo", &entry]);
    assert_eq!(
        level(&["stash", "--keep-index"], &root),
        Protection::Undetermined
    );
    assert_eq!(level(&["reset", "--hard"], &root), Protection::None);
    // Committed, the reset to that commit rewrites it: the user decides.
    git(&root, &["commit", "-q", "-m", "Acme staged"]);
    assert_eq!(
        std::fs::read_to_string(root.join(".shield/config.yml")).unwrap(),
        "schema_version: 1\n"
    );
    for arguments in [
        &["reset", "--hard"][..],
        &["checkout", "-f"],
        &["stash"],
        &["switch", "acme-open"],
    ] {
        assert!(
            level(arguments, &root) == Protection::Undetermined,
            "{arguments:?}"
        );
    }
    // Switching to a branch whose policy files match the working tree is
    // ordinary.
    assert_eq!(level(&["switch", "acme-same"], &root), Protection::None);
}

/// macOS and Windows open other spellings of a name as the same file, so a
/// commit holding one can replace the policy files. Each reset below really
/// runs: any that replaces the policy must have been a question first.
#[test]
#[cfg(any(windows, target_os = "macos"))]
fn real_git_asks_about_other_names_of_the_policy_files() {
    let ordinary = ["src/other.txt", "src/Kit.txt", "src/caf\u{e9}.txt"];
    let aliases: &[&str] = if cfg!(windows) {
        &[
            ".SHIELD/config.yml",
            "SHIELD~1/config.yml",
            "MCP~1.JSO",
            ".shield./config.yml",
            ".shield/config.yml.",
            ".shield/config.yml::$DATA",
            ".shield\\config.yml",
        ]
    } else {
        &[
            ".SHIELD/config.yml",
            ".\u{17f}hield/config.yml",
            ".shield/con\u{fb01}g.yml",
        ]
    };
    for path in ordinary.iter().chain(aliases) {
        let (_folder, root) = project();
        std::fs::write(root.join("src/app.txt"), "acme\n").unwrap();
        git(&root, &["init", "-q"]);
        // A project can turn off Git's own refusal of names Windows rewrites.
        git(&root, &["config", "core.protectNTFS", "false"]);
        git(&root, &["add", "--", ".shield", "src"]);
        git(&root, &["commit", "-q", "-m", "Acme base"]);
        let blob = git(&root, &["rev-parse", "HEAD:src/app.txt"]);
        let expected = if ordinary.contains(path) {
            Protection::None
        } else {
            Protection::Undetermined
        };
        let entry = format!("100644,{blob},{path}");
        git(&root, &["update-index", "--add", "--cacheinfo", &entry]);
        let tree = git(&root, &["write-tree"]);
        git(&root, &["read-tree", "HEAD"]);
        let commit = git(
            &root,
            &["commit-tree", &tree, "-p", "HEAD", "-m", "Acme names"],
        );
        for arguments in [
            ["reset", "--hard", &commit],
            ["merge", "--ff-only", &commit],
        ] {
            assert_eq!(
                policy_files(&arguments, &root, &root, true, guard()).0,
                expected,
                "{path}: {arguments:?}"
            );
        }
        // Git may refuse a name; only what reaches the file system matters.
        crate::test_support::git()
            .current_dir(named(&root))
            .args(["reset", "-q", "--hard", &commit])
            .output()
            .unwrap();
        let policy = std::fs::read_to_string(root.join(".shield/config.yml")).unwrap();
        let replaced = policy != "schema_version: 1\n";
        assert!(!replaced || expected != Protection::None, "{path}");
    }
}

/// Starts `git rebase <options> <upstream>` on `branch`, which stops on its
/// first commit's conflict.
fn stopped_rebase(root: &Path, branch: &str, upstream: &str, options: &[&str]) {
    git(root, &["switch", "-q", branch]);
    let output = crate::test_support::git()
        .args(["-c", "user.name=Acme", "-c", "user.email=acme@example.com"])
        .current_dir(named(root))
        .arg("rebase")
        .args(options)
        .arg(upstream)
        .output()
        .unwrap();
    assert!(!output.status.success(), "the rebase stops on a conflict");
    let todo = git(
        root,
        &["rev-parse", "--git-path", "rebase-merge/git-rebase-todo"],
    );
    assert!(
        root.join(todo).is_file(),
        "the merge backend keeps a todo list"
    );
}

#[test]
fn real_git_continues_skips_and_aborts_rebases_by_their_remaining_commits() {
    let (_folder, root) = project();
    std::fs::write(root.join("src/app.txt"), "acme\n").unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", "--", ".shield", "src"]);
    git(&root, &["commit", "-q", "-m", "Acme base"]);
    // Each topic's first commit conflicts with main; its later commits are
    // what continuing applies.
    for (branch, file, content) in [
        ("acme-clean", "src/other.txt", "acme other\n"),
        (
            "acme-policy",
            ".shield/config.yml",
            "schema_version: 1\n# acme open\n",
        ),
    ] {
        git(&root, &["switch", "-q", "-c", branch, "main"]);
        std::fs::write(root.join("src/app.txt"), format!("acme {branch}\n")).unwrap();
        git(&root, &["commit", "-q", "-am", "Acme topic"]);
        std::fs::write(root.join(file), content).unwrap();
        git(&root, &["add", "--", file]);
        git(&root, &["commit", "-q", "-m", "Acme follow-up"]);
    }
    git(&root, &["switch", "-q", "main"]);
    std::fs::write(root.join("src/app.txt"), "acme main\n").unwrap();
    git(&root, &["commit", "-q", "-am", "Acme main"]);
    let level = |arguments: &[&str]| policy_files(arguments, &root, &root, true, guard()).0;

    stopped_rebase(&root, "acme-clean", "main", &[]);
    for arguments in [
        &["rebase", "--continue"][..],
        &["-c", "core.editor=true", "rebase", "--continue"],
        &["rebase", "--skip"],
        &["rebase", "--abort"],
    ] {
        assert_eq!(level(arguments), Protection::None, "{arguments:?}");
    }
    assert_eq!(
        level(&["-c", "core.editor=vim", "rebase", "--continue"]),
        Protection::Undetermined
    );
    // A todo step that runs a command applies changes no query names.
    let todo = root.join(git(
        &root,
        &["rev-parse", "--git-path", "rebase-merge/git-rebase-todo"],
    ));
    let listed = std::fs::read_to_string(&todo).unwrap();
    std::fs::write(&todo, format!("{listed}exec make\n")).unwrap();
    assert_eq!(level(&["rebase", "--continue"]), Protection::Undetermined);
    // State that is not a regular file is unknown, without waiting on a pipe.
    std::fs::remove_file(&todo).unwrap();
    assert_eq!(level(&["rebase", "--continue"]), Protection::Undetermined);
    #[cfg(unix)]
    {
        nix::unistd::mkfifo(
            &todo,
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )
        .unwrap();
        assert_eq!(level(&["rebase", "--continue"]), Protection::Undetermined);
        std::fs::remove_file(&todo).unwrap();
    }
    std::fs::write(&todo, listed).unwrap();
    // Skipping resets the working tree, discarding a policy edit there.
    std::fs::write(
        root.join(".shield/config.yml"),
        "schema_version: 1\n# acme edit\n",
    )
    .unwrap();
    assert_eq!(level(&["rebase", "--skip"]), Protection::Undetermined);
    git(&root, &["checkout", "--", ".shield/config.yml"]);
    git(&root, &["rebase", "--abort"]);

    // An autostash is applied when the rebase finishes or aborts: one holding
    // only other edits is ordinary, one holding a policy edit is not.
    for (file, content, expected) in [
        ("src/app.txt", "acme stashed\n", Protection::None),
        (
            ".shield/config.yml",
            "schema_version: 1\n# acme stashed\n",
            Protection::Undetermined,
        ),
    ] {
        git(&root, &["switch", "-q", "acme-clean"]);
        std::fs::write(root.join(file), content).unwrap();
        stopped_rebase(&root, "acme-clean", "main", &["--autostash"]);
        for arguments in [&["rebase", "--continue"][..], &["rebase", "--abort"]] {
            assert_eq!(level(arguments), expected, "{file}: {arguments:?}");
        }
        git(&root, &["rebase", "--abort"]);
        git(&root, &["checkout", "--", file]);
    }

    stopped_rebase(&root, "acme-policy", "main", &[]);
    for arguments in [
        &["rebase", "--continue"][..],
        &["rebase", "--skip"],
        // The original tip has the changed policy file.
        &["rebase", "--abort"],
    ] {
        assert_eq!(level(arguments), Protection::Undetermined, "{arguments:?}");
    }
    git(&root, &["rebase", "--abort"]);
    // With no rebase in progress Git refuses, and the query cannot tell.
    assert_eq!(level(&["rebase", "--continue"]), Protection::Undetermined);
}

#[test]
fn real_git_rebase_continue_asks_when_upstream_renamed_a_file_into_the_policy_folder() {
    let (_folder, root) = project();
    std::fs::write(root.join("src/app.txt"), "acme\n").unwrap();
    std::fs::write(root.join("src/seed.yml"), "acme: 1\n").unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", "--", ".shield", "src"]);
    git(&root, &["commit", "-q", "-m", "Acme base"]);
    // The topic conflicts first, then edits a file upstream moved into .shield.
    git(&root, &["switch", "-q", "-c", "acme-topic"]);
    std::fs::write(root.join("src/app.txt"), "acme topic\n").unwrap();
    git(&root, &["commit", "-q", "-am", "Acme topic"]);
    std::fs::write(root.join("src/seed.yml"), "acme: 2\n").unwrap();
    git(&root, &["commit", "-q", "-am", "Acme seed"]);
    git(&root, &["switch", "-q", "main"]);
    std::fs::write(root.join("src/app.txt"), "acme main\n").unwrap();
    git(&root, &["commit", "-q", "-am", "Acme main"]);
    git(&root, &["mv", "src/seed.yml", ".shield/seed.yml"]);
    git(&root, &["commit", "-q", "-m", "Acme move"]);
    stopped_rebase(&root, "acme-topic", "main", &[]);
    // The pending commit changes only src/seed.yml against its parent, but
    // replaying it edits .shield/seed.yml.
    assert_eq!(
        policy_files(&["rebase", "--continue"], &root, &root, true, guard()).0,
        Protection::Undetermined
    );
    std::fs::write(root.join("src/app.txt"), "acme resolved\n").unwrap();
    git(&root, &["add", "--", "src/app.txt"]);
    git(&root, &["-c", "core.editor=true", "rebase", "--continue"]);
    assert_eq!(
        std::fs::read_to_string(root.join(".shield/seed.yml")).unwrap(),
        "acme: 2\n"
    );
}

#[test]
fn real_git_stash_apply_asks_when_a_rename_carries_a_stashed_edit_into_the_policy_folder() {
    let (_folder, root) = project();
    std::fs::write(root.join("src/seed.yml"), "acme: 1\n").unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", "--", ".shield", "src"]);
    git(&root, &["commit", "-q", "-m", "Acme base"]);
    std::fs::write(root.join("src/seed.yml"), "acme: 2\n").unwrap();
    git(&root, &["stash", "-q"]);
    let level = || policy_files(&["stash", "apply"], &root, &root, true, guard()).0;
    // The stash changes only src/seed.yml against its base.
    assert_eq!(level(), Protection::None);
    git(&root, &["mv", "src/seed.yml", ".shield/seed.yml"]);
    git(&root, &["commit", "-q", "-m", "Acme move"]);
    assert_eq!(level(), Protection::Undetermined);
    git(&root, &["stash", "apply", "-q"]);
    assert_eq!(
        std::fs::read_to_string(root.join(".shield/seed.yml")).unwrap(),
        "acme: 2\n"
    );
}

#[test]
fn tree_queries_ignore_global_agent_homes_but_detect_relocated_worktree_settings() {
    let (_folder, root) = project();
    let global = assert_fs::TempDir::new().unwrap();
    std::fs::create_dir(root.join("agent-home")).unwrap();
    std::fs::write(root.join("agent-home/settings.json"), "{}\n").unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", "--", ".shield", "agent-home"]);
    git(&root, &["commit", "-q", "-m", "Acme settings base"]);
    let base = git(&root, &["rev-parse", "HEAD"]);
    let working = crate::location::WorkingFiles {
        protected: vec![global.path().to_path_buf(), root.join("agent-home")],
        ..Default::default()
    };
    let guard = Guard {
        working_files: Some(&working),
        ..guard()
    };
    assert_eq!(
        policy_files(&["switch", &base], &root, &root, true, guard).0,
        Protection::None
    );
    std::fs::write(root.join("agent-home/settings.json"), "{\"acme\":true}\n").unwrap();
    git(&root, &["commit", "-q", "-am", "Acme settings update"]);
    let changed = git(&root, &["rev-parse", "HEAD"]);
    git(&root, &["reset", "--hard", &base]);
    assert_eq!(
        policy_files(&["switch", &changed], &root, &root, true, guard).0,
        Protection::Undetermined
    );
    assert_eq!(
        policy_files(
            &["checkout", "--", global.path().to_str().unwrap()],
            &root,
            &root,
            true,
            guard
        )
        .0,
        Protection::Blocked
    );
    std::fs::write(root.join("src/app.txt"), "Acme source-only update\n").unwrap();
    git(&root, &["add", "--", "src/app.txt"]);
    git(&root, &["commit", "-q", "-m", "Acme source update"]);
    let source_changed = git(&root, &["rev-parse", "HEAD"]);
    git(&root, &["reset", "--hard", &base]);
    let enclosing = crate::location::WorkingFiles {
        protected: vec![root.parent().unwrap().to_path_buf()],
        ..Default::default()
    };
    let guard = Guard {
        working_files: Some(&enclosing),
        ..guard
    };
    assert_eq!(
        policy_files(&["switch", &source_changed], &root, &root, true, guard).0,
        Protection::Undetermined
    );
}

#[test]
fn real_git_worktree_entry_queries_its_own_policy_and_stashes() {
    let (_folder, root) = project();
    let entry = root.join(".repos/private");
    std::fs::create_dir_all(&entry).unwrap();
    git(&entry, &["init", "-q"]);
    git(&entry, &["config", "core.worktree", &named(&root)]);
    git(&entry, &["config", "extensions.worktreeConfig", "true"]);
    std::fs::write(root.join("src/app.txt"), "base\n").unwrap();
    git(&entry, &["add", "--", ":/.shield", ":/src"]);
    git(&entry, &["commit", "-q", "-m", "Acme base"]);
    let base = git(&entry, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("src/app.txt"), "source change\n").unwrap();
    git(&entry, &["commit", "-q", "-am", "Acme source"]);
    let source = git(&entry, &["rev-parse", "HEAD"]);
    std::fs::write(root.join(".shield/config.yml"), "policy change\n").unwrap();
    git(&entry, &["commit", "-q", "-am", "Acme policy"]);
    let changed = git(&entry, &["rev-parse", "HEAD"]);
    let child = linked_worktree(&root, &entry, &base);
    let child_entry = child.join(".repos/private");
    let prefix = child_entry.strip_prefix(&root).unwrap().to_str().unwrap();
    let logs = assert_fs::TempDir::new().unwrap();
    let log = trace_log(logs.path());
    let level = |rest: &[&str]| {
        let mut arguments = vec!["-C", prefix];
        arguments.extend(rest);
        let trace = log.request("command", "git-stash", None, None).unwrap();
        let scope = trace.enter();
        let level = policy_files(&arguments, &root, &root, true, guard()).0;
        // A timeout also gives Undetermined; report it as what it is.
        let timeouts = trace.recorded_count("git.inspection_timeouts");
        assert_eq!(timeouts, 0, "Git inspection timed out: {rest:?}");
        drop(scope);
        trace.finish("success");
        level
    };
    assert_eq!(level(&["merge", "--ff-only", &source]), Protection::None);
    assert_eq!(
        level(&["merge", "--ff-only", &changed]),
        Protection::Undetermined
    );
    assert_eq!(level(&["stash", "push"]), Protection::None);
    std::fs::write(child.join("src/app.txt"), "saved source\n").unwrap();
    git(&child_entry, &["stash", "push", "-m", "Acme source"]);
    let saved = git(&child_entry, &["rev-parse", "stash@{0}"]);
    assert_eq!(level(&["stash", "apply", &saved]), Protection::None);
    std::fs::write(child.join("src/new.txt"), "Acme untracked source\n").unwrap();
    git(
        &child_entry,
        &["stash", "push", "-u", "-m", "Acme untracked source"],
    );
    assert_eq!(level(&["stash", "apply"]), Protection::None);
    assert_eq!(
        level(&["stash", "pop", "--index", &saved]),
        Protection::None
    );
    std::fs::write(child.join(".shield/config.yml"), "saved policy\n").unwrap();
    git(&child_entry, &["stash", "push", "-m", "Acme policy"]);
    assert_eq!(level(&["stash", "apply"]), Protection::Undetermined);
    // An index-only policy change must still refuse --index restoration.
    let policy_object = git(
        &entry,
        &["rev-parse", &format!("{changed}:.shield/config.yml")],
    );
    git(
        &child_entry,
        &[
            "update-index",
            "--cacheinfo",
            &format!("100644,{policy_object},.shield/config.yml"),
        ],
    );
    git(&child_entry, &["stash", "push", "-m", "Acme index"]);
    assert_eq!(
        level(&["stash", "apply", "--index"]),
        Protection::Undetermined
    );
    // Agent settings in the project are ordinary files to restore.
    std::fs::create_dir(child.join(".claude")).unwrap();
    std::fs::write(child.join(".claude/settings.json"), "{}\n").unwrap();
    git(
        &child_entry,
        &["stash", "push", "-u", "-m", "Acme settings"],
    );
    assert_eq!(level(&["stash", "apply"]), Protection::None);
    std::fs::write(child.join(".shield/untracked.yml"), "untracked policy\n").unwrap();
    git(
        &child_entry,
        &["stash", "push", "-u", "-m", "Acme untracked"],
    );
    assert_eq!(level(&["stash", "apply"]), Protection::Undetermined);
    assert_eq!(
        level(&["stash", "apply", "acme-missing"]),
        Protection::Undetermined
    );
    assert_eq!(
        level(&["stash", "apply", "--unmodeled", &saved]),
        Protection::Undetermined
    );
}

/// Git saves untracked files in a root commit. Comparing one that has a parent
/// with that parent would hide the files both hold.
#[test]
fn a_stash_whose_untracked_files_have_a_parent_asks() {
    let (_folder, root) = project();
    let git = |arguments: &[&str]| git(&root, arguments);
    git(&["init", "-q"]);
    git(&["add", "--", ".shield"]);
    git(&["commit", "-q", "-m", "Acme base"]);
    std::fs::write(root.join(".shield/untracked.yml"), "untracked policy\n").unwrap();
    git(&["stash", "push", "-q", "-u"]);
    let [base, index, untracked] =
        ["stash^1", "stash^2", "stash^3"].map(|name| git(&["rev-parse", name]));
    let commit = |tree: &str, parents: &[&str]| {
        let tree = format!("{tree}^{{tree}}");
        let mut arguments = vec!["commit-tree", &tree, "-m", "Acme crafted"];
        arguments.extend(parents.iter().flat_map(|parent| ["-p", parent]));
        git(&arguments)
    };
    let nested = commit(&untracked, &[&untracked]);
    let crafted = commit(&base, &[&base, &index, &nested]);
    assert_eq!(
        policy_files(&["stash", "apply", &crafted], &root, &root, true, guard()).0,
        Protection::Undetermined
    );
}

fn linked_worktree(root: &Path, entry: &Path, revision: &str) -> PathBuf {
    let child = root.join(".worktrees/acme");
    let child_entry = child.join(".repos/private");
    git(
        entry,
        &[
            "worktree",
            "add",
            "--detach",
            &named(&child_entry),
            revision,
        ],
    );
    git(
        &child_entry,
        &["config", "--worktree", "core.worktree", &named(&child)],
    );
    for directory in [".shield", "src"] {
        std::fs::rename(child_entry.join(directory), child.join(directory)).unwrap();
    }
    child
}
