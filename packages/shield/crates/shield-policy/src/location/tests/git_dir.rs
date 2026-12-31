//! Git directory selectors and arguments naming a linked worktree's Git file.
use super::NoPatterns;
use crate::location::{Observer, selector_within};
use crate::{
    hub_workspace::fixtures,
    policy::{resolution::normalized::Input, rules::resources::Resources},
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// A main checkout `acme` with its Git folder and a sibling linked worktree
/// `acme-feature`, as Git writes them, below a fresh canonical folder.
#[expect(clippy::unwrap_used, reason = "fixture setup fails the calling test")]
fn workspace() -> (assert_fs::TempDir, PathBuf, PathBuf) {
    let temp = assert_fs::TempDir::new().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (main, checkout) = (base.join("acme"), base.join("acme-feature"));
    fs::create_dir_all(main.join(".git/objects")).unwrap();
    let _ = fixtures::checkout(&main, &checkout);
    (temp, main, checkout)
}

fn verified(main: &Path) -> impl Fn(&Path, &Path) -> bool + '_ {
    move |_, candidate| candidate == main
}

fn unverified(_: &Path, _: &Path) -> bool {
    false
}

#[test]
fn a_workspace_git_file_selects_its_verified_main_checkout_only() {
    let (_temp, main, checkout) = workspace();
    let gitfile = checkout.join(".git");
    let select = |base: &Path, verifies: &dyn Fn(&Path, &Path) -> bool| {
        selector_within(base, &gitfile, &checkout, None, verifies)
    };
    assert!(select(&checkout, &verified(&main)));
    // Without Hub's verification the repository data stays outside.
    assert!(!select(&checkout, &unverified));
    // The Git file's work tree is the checkout, not a folder below it.
    fs::create_dir(checkout.join("src")).unwrap();
    assert!(!select(&checkout.join("src"), &verified(&main)));
    // A configured work tree other than the checkout.
    let admin = main.join(".git/worktrees/acme-feature");
    fs::write(
        admin.join("config.worktree"),
        "[core]\n\tworktree = ../../..\n",
    )
    .unwrap();
    assert!(!select(&checkout, &verified(&main)));
    fs::remove_file(admin.join("config.worktree")).unwrap();
    // Shield's files in the main checkout stay out of reach.
    fs::create_dir_all(main.join(".shield/objects")).unwrap();
    let alternates = main.join(".git/objects/info");
    fs::create_dir_all(&alternates).unwrap();
    fs::write(alternates.join("alternates"), "../../.shield/objects\n").unwrap();
    assert!(!select(&checkout, &verified(&main)));
    fs::remove_file(alternates.join("alternates")).unwrap();
    assert!(select(&checkout, &verified(&main)));
    // A Git file whose administrative folder does not link back to it.
    fs::write(
        admin.join("gitdir"),
        format!("{}\n", main.join("other/.git").display()),
    )
    .unwrap();
    assert!(!select(&checkout, &verified(&main)));
}

#[test]
fn a_git_file_inside_the_working_folder_needs_no_hub_record() {
    let temp = assert_fs::TempDir::new().unwrap();
    let base = temp.path().canonicalize().unwrap();
    // The repository lives inside the folder its linked worktree uses.
    let (main, checkout) = (base.join("acme"), base.join("acme-feature"));
    fs::create_dir_all(main.join(".git/objects")).unwrap();
    let _ = fixtures::checkout(&main, &checkout);
    fs::create_dir(base.join("repos")).unwrap();
    fs::rename(&main, base.join("repos/acme")).unwrap();
    let admin = base.join("repos/acme/.git/worktrees/acme-feature");
    fs::write(
        checkout.join(".git"),
        "gitdir: ../repos/acme/.git/worktrees/acme-feature\n",
    )
    .unwrap();
    fs::write(
        admin.join("config.worktree"),
        "[core]\n\tworktree = ../../../../..\n",
    )
    .unwrap();
    // The configured work tree is the base, which holds the repository.
    assert!(selector_within(
        &base,
        &checkout.join(".git"),
        &base,
        None,
        &unverified
    ));
    // From the checkout, the work tree and the repository are elsewhere.
    assert!(!selector_within(
        &checkout,
        &checkout.join(".git"),
        &checkout,
        None,
        &unverified
    ));
}

#[test]
fn a_gate_entry_git_file_uses_the_configured_work_tree() {
    let temp = assert_fs::TempDir::new().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (main, checkout) = (base.join("acme"), base.join("acme-feature"));
    let common = main.join(".gate/repos/public/.git");
    let admin = common.join("worktrees/feature");
    fs::create_dir_all(common.join("objects")).unwrap();
    fs::create_dir_all(&admin).unwrap();
    let entry = checkout.join(".gate/worktrees-public/feature");
    fs::create_dir_all(&entry).unwrap();
    fs::create_dir_all(checkout.join(".gate/repos")).unwrap();
    std::os::unix::fs::symlink(
        "../worktrees-public/feature",
        checkout.join(".gate/repos/public"),
    )
    .unwrap();
    fs::write(
        entry.join(".git"),
        "gitdir: ../../../../acme/.gate/repos/public/.git/worktrees/feature\n",
    )
    .unwrap();
    fs::write(
        admin.join("gitdir"),
        "../../../../../../../acme-feature/.gate/worktrees-public/feature/.git\n",
    )
    .unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    fs::write(
        admin.join("config.worktree"),
        "[core]\n\tworktree = ../../../../../../../acme-feature\n",
    )
    .unwrap();
    fs::write(
        common.join("config"),
        "[core]\n\tbare = false\n[extensions]\n\tworktreeConfig = true\n",
    )
    .unwrap();
    let gitfile = checkout.join(".gate/repos/public/.git");
    assert!(selector_within(
        &checkout,
        &gitfile,
        &checkout,
        None,
        &verified(&main)
    ));
    assert!(!selector_within(
        &checkout,
        &gitfile,
        &checkout,
        None,
        &unverified
    ));
    // The entry's own folder is not the work tree Git uses.
    assert!(!selector_within(
        &entry,
        &gitfile,
        &checkout,
        None,
        &verified(&main)
    ));
}

#[test]
fn a_linked_git_file_resolves_a_relative_gitdir_from_the_submitted_folder() {
    let (_temp, main, checkout) = workspace();
    fs::write(
        checkout.join(".git"),
        "gitdir: ../acme/.git/worktrees/acme-feature\n",
    )
    .unwrap();
    let select = |path: &Path| selector_within(&checkout, path, &checkout, None, &verified(&main));
    assert!(select(&checkout.join(".git")));
    // Git resolves the pointer from `sub`, where it names nothing, so the
    // administrative folder found from the target proves nothing.
    fs::create_dir(checkout.join("sub")).unwrap();
    std::os::unix::fs::symlink("../.git", checkout.join("sub/alias")).unwrap();
    assert!(!select(&checkout.join("sub/alias")));
}

#[test]
fn selector_link_files_follow_git_parsing_and_need_stable_evidence() {
    let temp = assert_fs::TempDir::new().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let git = base.join("meta/.git");
    fs::create_dir_all(git.join("objects/info")).unwrap();
    fs::create_dir_all(git.join("objects/inside")).unwrap();
    let select = |scope: Option<&crate::location::WorkingFiles>| {
        selector_within(&base, &git, &base, scope, &unverified)
    };
    assert!(select(None));
    // An earlier operation in the request may rewrite the repository files.
    let changed = crate::location::WorkingFiles {
        filesystem_unknown: true,
        ..Default::default()
    };
    assert!(!select(Some(&changed)));
    // Git keeps trailing spaces in an alternates entry, naming the link.
    std::os::unix::fs::symlink(outside.path(), git.join("objects/inside  ")).unwrap();
    let alternates = git.join("objects/info/alternates");
    fs::write(&alternates, "inside  \n").unwrap();
    assert!(!select(None));
    fs::write(&alternates, "inside\n# comment\n").unwrap();
    assert!(select(None));
    // Git decodes a quoted entry; Shield does not follow one.
    fs::write(&alternates, "\"inside\"\n").unwrap();
    assert!(!select(None));
    fs::remove_file(&alternates).unwrap();
    // Git reads `commondir` as one path, embedded newline included.
    fs::create_dir_all(base.join("meta/a")).unwrap();
    fs::write(git.join("commondir"), "../a\n../a\n").unwrap();
    assert!(!select(None));
    fs::remove_file(git.join("commondir")).unwrap();
    // A folder's configured work tree must be the working folder too.
    fs::write(git.join("config"), "[core]\n\tworktree = /srv/acme\n").unwrap();
    assert!(!select(None));
    fs::write(git.join("config"), "\u{feff}[core]\n\tworktree = ../..\n").unwrap();
    assert!(select(None));
}

#[test]
fn git_dir_arguments_check_every_repository_folder_against_the_predicate() {
    let (_temp, _main, checkout) = workspace();
    let cwd = checkout.to_str().unwrap();
    let input = Input::Argv {
        executable: "git".into(),
        arguments: vec![],
        original_input: json!({}),
    };
    let observer = Observer::new(&input, cwd, cwd, None);
    let within = json!({"within":{"root":"project"}});
    let check = |path: &str| {
        observer
            .git_dir_argument(path, &within, &NoPatterns)
            .unwrap()
    };
    // The Git file is inside the project, but its repository is not, and no
    // Hub record verifies the main checkout here.
    assert_eq!(
        observer
            .argument_path(
                ".git",
                &within,
                crate::policy::rules::resources::ArgumentPathOptions::default(),
                &NoPatterns,
            )
            .unwrap(),
        None
    );
    assert_eq!(check(".git"), Some("location_outside"));
    // A folder inside the project passes with its repository folders.
    fs::create_dir_all(checkout.join("meta/.git")).unwrap();
    assert_eq!(check("meta/.git"), None);
    fs::write(checkout.join("meta/.git/commondir"), "../../../acme/.git\n").unwrap();
    assert_eq!(check("meta/.git"), Some("location_outside"));
    // A forged Git file names nothing.
    fs::write(checkout.join("forged"), "gitdir: ../acme/.git\n").unwrap();
    assert_eq!(check("forged"), Some("evidence_unavailable"));
    // An earlier operation in the request may rewrite the repository files.
    fs::remove_file(checkout.join("meta/.git/commondir")).unwrap();
    let changed = crate::location::WorkingFiles {
        filesystem_unknown: true,
        ..Default::default()
    };
    let observer = Observer::new(&input, cwd, cwd, None).with_working_files(Some(&changed));
    assert_eq!(
        observer
            .git_dir_argument("meta/.git", &within, &NoPatterns)
            .unwrap(),
        Some("evidence_unavailable")
    );
}

#[test]
fn git_dir_argument_matches_main_checkout_folders_from_that_checkout() {
    let (_temp, main, checkout) = workspace();
    let cwd = checkout.to_str().unwrap();
    let input = Input::Argv {
        executable: "git".into(),
        arguments: vec![],
        original_input: json!({}),
    };
    let observer = Observer::new(&input, cwd, cwd, None);
    let verified = Some(super::super::VerifiedMain {
        path: main.clone(),
        protected: vec![],
    });
    let check = |name: &str, path: &Path| {
        observer
            .check_path(
                &json!({"within":{"root":"project"},"match":{"one_of":[name]}}),
                &super::super::Target {
                    action: "read",
                    role: "git-dir",
                    path: path.to_owned(),
                    recursive: false,
                    descendants: super::super::Descendants::All,
                    follow: true,
                },
                &NoPatterns,
                verified.as_ref(),
                false,
            )
            .unwrap()
            .is_none()
    };
    let admin = main.join(".git/worktrees/acme-feature");
    assert!(check(".git/worktrees/acme-feature", &admin));
    assert!(!check("worktrees/acme-feature", &admin));
}
