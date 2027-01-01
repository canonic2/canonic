//! Read-only commands near protected paths, and Git tree moves Shield can
//! inspect, follow ordinary policy: they are never refused as changes to
//! agent settings, Shield policy or Shield's private state.
use super::*;
use crate::enforcement::protocol::{self, NativeApproval, NativeContext};
use crate::location::WorkingFiles;
use std::path::PathBuf;

/// Every executable these cases run, each allowed for any arguments, so only
/// Shield's fixed path protections can refuse them.
const ALLOWED: &[&str] = &[
    "git", "gate", "df", "realpath", "jq", "grep", "shield", "hub", "testrun",
];

struct Project {
    _directory: assert_fs::TempDir,
    root: PathBuf,
    /// An agent's own configuration folder, outside the project.
    home: PathBuf,
    /// The session's saved tool results inside that folder, which it reads.
    results: PathBuf,
    /// An approved write root outside the project.
    scratch: PathBuf,
    id: String,
    scope: WorkingFiles,
}

impl Project {
    fn new(schema: u64) -> Self {
        let directory = assert_fs::TempDir::new().unwrap();
        let parent = directory.path().canonicalize().unwrap();
        let root = parent.join("project");
        let home = parent.join("agent-home");
        let results = home.join("projects/acme/session/tool-results");
        let scratch = parent.join("scratch");
        for folder in [
            root.join("src"),
            root.join(".codex"),
            results.clone(),
            scratch.clone(),
        ] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(root.join(".mcp.json"), "{}").unwrap();
        fs::write(root.join(".codex/hooks.json"), "{}").unwrap();
        fs::write(root.join("gate.yml"), "version: 2\n").unwrap();
        fs::write(home.join("settings.json"), "{}").unwrap();
        fs::write(results.join("output.txt"), "{\"acme\":1}\n").unwrap();
        let rules: Vec<_> = ALLOWED
            .iter()
            .map(|executable| {
                json!({"id":format!("allow-{executable}"),"decision":"allow",
                "conditions":{"domain":"argv","executable":executable,"arguments":{"kind":"any"}}})
            })
            .collect();
        let rules = crate::policy::rules::document(&rules).unwrap().to_string();
        let config = format!("schema_version: {schema}\npacks: []\nrules: rules.yml\n");
        let bundle = Bundle::capture(&config, &[], Some(&rules)).unwrap();
        let id = review::mcp::initialize_fixture(&root, &bundle).project_id;
        let scope = WorkingFiles {
            protected: vec![home.clone()],
            read: vec![results.clone()],
            write: vec![scratch.clone()],
            ..WorkingFiles::default()
        };
        Self {
            _directory: directory,
            root,
            home,
            results,
            scratch,
            id,
            scope,
        }
    }

    fn shell(&self, cwd: &Path, source: &str) -> Value {
        self.shell_as(
            cwd,
            "posix",
            crate::review::session_modes::Mode::Default,
            source,
        )
    }

    fn shell_as(
        &self,
        cwd: &Path,
        dialect: &str,
        session_mode: crate::review::session_modes::Mode,
        source: &str,
    ) -> Value {
        let request = json!({"protocol_version":1,"request_id":"protected-reads-acme",
            "expected_project_id":self.id,"cwd":cwd,
            "operation":{"kind":"shell","source":source,"dialect":dialect},
            "host":null,"approval_request_id":null});
        protocol::evaluate_native(
            &self.root,
            &serde_json::to_vec(&request).unwrap(),
            &json!({}),
            NativeContext {
                integration: "claude",
                event: Event::Before,
                approval: NativeApproval::Prompt,
                session_mode,
                context_complete: true,
                working_files: Some(&self.scope),
            },
            None,
            &|_| {},
        )
        .0
    }

    /// Every source in `sources` is allowed from `cwd`; the failure lists each
    /// refusal with the code and path that decided it.
    #[track_caller]
    fn assert_allowed<S: AsRef<str>>(&self, cwd: &Path, sources: impl IntoIterator<Item = S>) {
        let refused: Vec<_> = sources
            .into_iter()
            .filter_map(|source| {
                let source = source.as_ref();
                let receipt = self.shell(cwd, source);
                (receipt["decision"] != "allow").then(|| {
                    format!(
                        "{source}: {} {} {}",
                        receipt["decision"], receipt["code"], receipt["protected_path"]
                    )
                })
            })
            .collect();
        assert!(refused.is_empty(), "{}", refused.join("\n"));
    }

    /// Commit the project, so Git history and revision paths exist.
    fn commit_all(&self) {
        git(&self.root, &["init", "-q", "-b", "main"]);
        git(&self.root, &["add", "-A"]);
        git(&self.root, &["commit", "-qm", "Acme fixture"]);
    }
}

#[track_caller]
fn git(cwd: &Path, arguments: &[&str]) -> String {
    let output = crate::test_support::git()
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=Acme",
            "-c",
            "user.email=acme@example.com",
            "-c",
            "core.editor=true",
        ])
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.display())
}

/// #864, #151, #574, #204: commands that only read or resolve a protected
/// folder are not changes to it.
#[test]
fn reads_and_lookups_of_protected_folders_are_not_changes() {
    for schema in [1, 2] {
        let project = Project::new(schema);
        let Project {
            root,
            results,
            scratch,
            home,
            ..
        } = &project;
        project.assert_allowed(
            root,
            [
                format!("cd {} && jq -c . output.txt", quoted(results)),
                format!("grep -c acme {}", quoted(&results.join("output.txt"))),
                format!("realpath {}", quoted(scratch)),
                format!("realpath {}", quoted(home)),
                format!("df -h {} {}", quoted(scratch), quoted(root)),
            ],
        );
        // Resolving a path is not a write; creating one in the folder still is.
        let receipt = project.shell(root, &format!("cd {} && touch new.txt", quoted(home)));
        assert_ne!(receipt["decision"], "allow", "{receipt}");
    }
}

/// #765, #746, #431, #432, #245, #204: Git metadata, scoped archives,
/// hashes and exclude pathspecs read only what they name.
#[test]
fn git_metadata_and_scoped_reads_follow_ordinary_policy() {
    for schema in [1, 2] {
        let project = Project::new(schema);
        project.commit_all();
        deny_fixture_reads(&project.root, &[".mcp.json"]);
        let root = &project.root;
        let archive = quoted(&project.scratch.join("src.tar"));
        project.assert_allowed(
            root,
            [
                "git ls-tree -r --name-only --full-tree HEAD .github/hooks .mcp.json .codex"
                    .to_owned(),
                "git show-ref --verify refs/heads/main".to_owned(),
                "git hash-object .shield/config.yml".to_owned(),
                "git hash-object -- .shield/config.yml src/main.rs".to_owned(),
                "git log --format=%H -- . ':(exclude,glob)**/.mcp.json' ':(exclude,glob)**/.codex/**'"
                    .to_owned(),
                "git --git-dir=.git --work-tree=. show HEAD:src/main.rs".to_owned(),
                "git --git-dir=.git --work-tree=. grep -n main HEAD -- src/main.rs".to_owned(),
                format!("git archive --format=tar -o {archive} HEAD:src"),
                format!("git archive --format=tar -o {archive} HEAD src"),
            ],
        );
        // An archive that includes the excluded file stays closed, and so does
        // a hash form Shield does not model where policy files are protected.
        let mut closed = vec![
            format!("git archive --format=tar -o {archive} HEAD"),
            format!("git archive --format=tar -o {archive} HEAD:"),
            format!("git archive --format=tar -o {archive} --add-file=.mcp.json HEAD:src"),
        ];
        if schema == 1 {
            closed.push("git hash-object -w .shield/config.yml".to_owned());
        }
        for source in closed {
            let receipt = project.shell(root, &source);
            assert_ne!(receipt["decision"], "allow", "{source}: {receipt}");
        }
    }
}

/// #155, #144: Gate's ownership lookup and other products' MCP servers are
/// not Shield operator actions.
#[test]
fn gate_explain_and_other_mcp_servers_follow_ordinary_policy() {
    for schema in [1, 2] {
        let project = Project::new(schema);
        let root = &project.root;
        project.assert_allowed(
            root,
            [
                "gate explain src/main.rs .shield/config.yml",
                "shield docs read rule-reference.md --json",
            ],
        );
        // Another product's server, by path, is not a Shield operator action.
        fs::create_dir(root.join("bin")).unwrap();
        fs::write(root.join("bin/gate"), "Acme Gate fixture").unwrap();
        let receipt = project.shell(root, "./bin/gate mcp serve");
        assert_ne!(receipt["code"], "operator-cli", "{receipt}");
        for source in ["shield mcp serve", "acme-unresolved mcp serve"] {
            let receipt = project.shell(root, source);
            assert_eq!(receipt["code"], "operator-cli", "{source}: {receipt}");
        }
    }
}

/// #918: a startup check may isolate another product's server with variables.
/// One that can put another program or other code behind the name keeps the
/// refusal, and so does a copy of Shield whatever the variables are.
#[test]
fn other_mcp_servers_follow_ordinary_policy_with_isolated_state() {
    for schema in [1, 2] {
        let project = Project::new(schema);
        let root = &project.root;
        let state = quoted(&project.scratch);
        fs::create_dir(root.join("bin")).unwrap();
        fs::write(root.join("bin/testrun"), "Acme Testrun fixture").unwrap();
        fs::copy(std::env::current_exe().unwrap(), root.join("bin/hub")).unwrap();
        let initialize = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"acme","version":"1"}}}"#;
        for source in [
            format!("printf '%s\\n' '{initialize}' | ./bin/testrun mcp serve | head -c 300"),
            format!(
                "(cat requests.jsonl; sleep 15) | TESTRUN_DATA_ROOT={state} TESTRUN_BROWSER_ROOT={state}/browser bin/testrun mcp serve"
            ),
            format!("export TESTRUN_DATA_ROOT={state}; ./bin/testrun mcp serve"),
            "export TESTRUN_DATA_ROOT='/tmp/run[1]=trial'; ./bin/testrun mcp serve".into(),
            format!("HOME={state} ./bin/testrun mcp serve"),
        ] {
            let receipt = project.shell(root, &source);
            assert_ne!(receipt["code"], "operator-cli", "{source}: {receipt}");
        }
        // Shield can't read this value, so the user decides.
        let receipt = project.shell(
            root,
            "export LD_PRELOAD=$(pwd)/acme.so; ./bin/testrun mcp serve",
        );
        assert_ne!(receipt["decision"], "allow", "{receipt}");
        for source in [
            "PATH=./bin testrun mcp serve",
            "Path=./bin testrun mcp serve",
            "LD_PRELOAD=./acme.so ./bin/testrun mcp serve",
            "DYLD_INSERT_LIBRARIES=./acme.dylib ./bin/testrun mcp serve",
            "BASH_ENV=./acme.sh ./bin/testrun mcp serve",
            "export LD_PRELOAD=./acme.so; ./bin/testrun mcp serve",
            "export LD_PRELOAD+=./acme.so; ./bin/testrun mcp serve",
            "BASH_ALIASES[testrun]=./bin/hub; testrun mcp serve",
            "TESTRUN_DATA_ROOT=/tmp/acme ./bin/hub mcp serve",
            "HOME=./bin; ~/hub mcp serve",
            "ACME=1 shield mcp serve",
            "ACME=1 acme-unresolved mcp serve",
        ] {
            let receipt = project.shell(root, source);
            assert_eq!(receipt["code"], "operator-cli", "{source}: {receipt}");
        }
    }
}

/// #506: a branch switch in a checkout outside the project cannot change the
/// project's policy files.
#[test]
fn branch_switch_outside_the_project_follows_ordinary_policy() {
    for schema in [1, 2] {
        let project = Project::new(schema);
        let checkout = project.scratch.join("checkout");
        fs::create_dir(&checkout).unwrap();
        fs::write(checkout.join("README.md"), "Acme\n").unwrap();
        git(&checkout, &["init", "-q", "-b", "main"]);
        git(&checkout, &["add", "-A"]);
        git(&checkout, &["commit", "-qm", "Acme"]);
        git(&checkout, &["switch", "-qc", "feature"]);
        fs::write(
            project.root.join(".shield/config.local.yml"),
            json!({"schema_version":1,"access_paths":{"write":[project.scratch]}}).to_string(),
        )
        .unwrap();
        project.assert_allowed(
            &project.root,
            [format!("git -C {} switch main", quoted(&checkout))],
        );
    }
}

/// #836: finishing a cherry-pick follows ordinary policy when the commits it
/// still applies leave the policy files alone.
#[test]
fn rebase_and_pick_steps_that_leave_policy_files_follow_ordinary_policy() {
    for schema in [1, 2] {
        let project = Project::new(schema);
        project.commit_all();
        let root = &project.root;
        git(root, &["switch", "-qc", "feature"]);
        for text in ["one", "two"] {
            fs::write(root.join("src/main.rs"), format!("// {text}\n")).unwrap();
            git(root, &["commit", "-qam", text]);
        }
        let pick = git(root, &["rev-parse", "HEAD"]);
        project.assert_allowed(root, ["git rebase --onto main HEAD~1"]);
        // A cherry-pick stopped on a conflict, resolved and staged.
        git(root, &["switch", "-q", "main"]);
        fs::write(root.join("src/main.rs"), "// main\n").unwrap();
        git(root, &["commit", "-qam", "main"]);
        let stopped = crate::test_support::git()
            .current_dir(root)
            .args(["cherry-pick", pick.trim()])
            .output()
            .unwrap();
        assert!(!stopped.status.success());
        fs::write(root.join("src/main.rs"), "// resolved\n").unwrap();
        git(root, &["add", "src/main.rs"]);
        project.assert_allowed(
            root,
            [
                "git cherry-pick --continue",
                "git -c core.editor=true cherry-pick --continue",
            ],
        );
    }
}

/// #876: restoring a policy file during conflict resolution in a verified Hub
/// checkout of the project, through its own `--git-dir` and `--work-tree`,
/// offers the review the documented restoration forms get instead of being
/// refused as a change to the project's own policy.
#[test]
fn restoring_a_policy_file_in_a_hub_checkout_asks_for_review() {
    use shield_policy::hub_workspace::fixtures;
    if !crate::test_support::isolated_home(concat!(
        module_path!(),
        "::restoring_a_policy_file_in_a_hub_checkout_asks_for_review"
    )) {
        return;
    }
    let project = Project::new(1);
    project.commit_all();
    let root = &project.root;
    let checkout = root.with_file_name("project-feature");
    git(
        root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            checkout.to_str().unwrap(),
        ],
    );
    let entry = fixtures::checkout(root, &checkout);
    let home = std::env::home_dir().unwrap().canonicalize().unwrap();
    fixtures::register(&home, root, &[&entry]);
    let source = "git --git-dir=.git --work-tree=. checkout --ours -- :/.shield/config.yml";
    let receipt = project.shell(&checkout, source);
    assert_eq!(receipt["decision"], "ask", "{receipt}");
    assert_ne!(receipt["code"], "protected-access", "{receipt}");
}

/// Saved text patches at the worktree root can be inspected without applying
/// them. The real command remains subject to the ordinary Git rule.
#[test]
fn git_apply_saved_patch_follows_explicit_policy_without_writing_files() {
    for schema in [1, 2] {
        let project = Project::new(schema);
        project.commit_all();
        let root = &project.root;
        fs::create_dir(root.join("target")).unwrap();
        fs::write(root.join("src/main.rs"), "fn updated() {}\n").unwrap();
        let mut patch = git(root, &["diff", "--", "src/main.rs"]);
        git(root, &["restore", "src/main.rs"]);
        patch.push_str(
            "diff --git a/src/new.rs b/src/new.rs\nnew file mode 100644\n\
             --- /dev/null\n+++ b/src/new.rs\n@@ -0,0 +1 @@\n+fn new() {}\n",
        );
        fs::write(root.join("target/feature.patch"), patch).unwrap();
        git(root, &["apply", "--check", "target/feature.patch"]);
        let source = "git apply target/feature.patch";
        let receipt = project.shell(root, source);
        let expected = if schema == 2 { "allow" } else { "ask" };
        assert_eq!(receipt["decision"], expected, "{receipt}");
        let disabled = crate::review::mode::Disabled {
            root: root.clone(),
            cache: None,
        };
        let operation = json!({"kind":"shell","source":source,"dialect":"posix"});
        assert_eq!(
            protocol::disabled_protection(root, &operation, &disabled, None).is_ok(),
            schema == 2
        );
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "fn main() {}\n"
        );
        assert!(!root.join("src/new.rs").exists());
        if schema == 2 {
            let scratch = project.scratch.join("saved.patch");
            fs::copy(root.join("target/feature.patch"), &scratch).unwrap();
            project.assert_allowed(root, [format!("git apply {}", quoted(&scratch))]);
        }
    }
}

#[test]
fn git_apply_checks_the_whole_patch_and_keeps_exclusions() {
    let project = Project::new(2);
    project.commit_all();
    let root = &project.root;
    let file = root.join("feature.patch");
    let edit = |path: &str| {
        format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-old\n+new\n"
        )
    };
    let command = "git apply feature.patch";
    for path in [
        ".shield/state/data",
        ".config/shield/cache/item",
        ".shield/.gitignore",
    ] {
        fs::write(&file, edit("src/main.rs") + &edit(path)).unwrap();
        let receipt = project.shell(root, command);
        assert_eq!(receipt["code"], "protected-access", "{receipt}");
        assert_eq!(receipt["fixed_protection"], true, "{receipt}");
    }
    fs::write(
        root.join(".shield/config.local.yml"),
        "schema_version: 2\naccess_paths:\n  deny_write: [src]\n  deny_read: [secret.patch]\n",
    )
    .unwrap();
    let rename = "diff --git a/old b/new\nsimilarity index 100%\nrename from old\nrename to new\n";
    fs::write(&file, edit("src/main.rs") + rename).unwrap();
    let mixed = project.shell(root, command);
    assert_eq!(mixed["code"], "project-write-denied", "{mixed}");
    fs::write(&file, rename.replace("new", "src/new")).unwrap();
    let renamed = project.shell(root, command);
    assert_eq!(renamed["code"], "project-write-denied", "{renamed}");
    fs::write(&file, edit("src/main.rs")).unwrap();
    fs::copy(&file, root.join("secret.patch")).unwrap();
    for (source, code) in [
        (command, "project-write-denied"),
        ("git apply secret.patch", "project-read-denied"),
    ] {
        let receipt = project.shell(root, source);
        assert_eq!(receipt["code"], code, "{receipt}");
        assert_eq!(receipt["fixed_protection"], true, "{receipt}");
    }
}

#[test]
fn git_apply_unverified_patch_still_asks() {
    let project = Project::new(2);
    project.commit_all();
    let root = &project.root;
    let file = root.join("feature.patch");
    fs::write(root.join("src/main.rs"), "fn updated() {}\n").unwrap();
    fs::write(&file, git(root, &["diff", "--", "src/main.rs"])).unwrap();
    let asks = |source| {
        let receipt = project.shell(root, source);
        assert_eq!(receipt["decision"], "ask", "{source}: {receipt}");
        assert_eq!(
            receipt["code"], "policy-file-unknown",
            "{source}: {receipt}"
        );
    };
    project.assert_allowed(
        root,
        [
            "git apply -- feature.patch",
            "git apply --check feature.patch",
        ],
    );
    for source in [
        "git apply -",
        "git apply missing.patch",
        "git apply --directory=src feature.patch",
        "git apply feature.patch other.patch",
        "git status && git apply feature.patch",
    ] {
        asks(source);
    }
    for patch in [
        "not a patch\n",
        "diff --git a/src/main.rs b/src/other.rs\n--- a/src/main.rs\n+++ b/src/other.rs\n@@ -1 +1 @@\n-old\n+new\n",
        "diff --git a/old b/new\nsimilarity index 100%\nrename from old\nrename to new\n",
        "diff --git a/link b/link\nnew file mode 120000\n--- /dev/null\n+++ b/link\n@@ -0,0 +1 @@\n+src\n",
    ] {
        fs::write(&file, patch).unwrap();
        asks("git apply feature.patch");
    }
}

#[cfg(unix)]
#[test]
fn git_apply_keeps_dangling_links_and_linked_input_under_review() {
    let project = Project::new(2);
    project.commit_all();
    let root = &project.root;
    fs::write(
        root.join("file.patch"),
        "diff --git a/new b/new\nnew file mode 100644\n--- /dev/null\n+++ b/new\n@@ -0,0 +1 @@\n+text\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("file.patch", root.join("alias.patch")).unwrap();
    let linked = project.shell(root, "git apply alias.patch");
    assert_eq!(linked["code"], "policy-file-unknown", "{linked}");
    std::os::unix::fs::symlink("missing", root.join("new")).unwrap();
    let dangling = project.shell(root, "git apply file.patch");
    assert_eq!(dangling["code"], "policy-file-unknown", "{dangling}");
}

/// #831: no query predicts these results. Where only Shield's private state is
/// protected, policy decides them; where the policy files are too, the user does.
#[test]
fn unpredictable_tree_moves_follow_policy_under_explicit_access() {
    for schema in [1, 2] {
        let project = Project::new(schema);
        project.commit_all();
        for source in [
            "git rebase -i main",
            "git rebase --root",
            "git rebase main acme-topic",
            "git pull --rebase origin main",
            "git cherry-pick main~3..main",
            "git cherry-pick -m 1 main",
            "git bisect start",
        ] {
            let receipt = project.shell(&project.root, source);
            let expected = if schema == 1 { "ask" } else { "allow" };
            assert_eq!(receipt["decision"], expected, "{source}: {receipt}");
        }
    }
}

/// #831: a tree move that changes a protected file, or whose check cannot run,
/// asks, so the user can approve it. So does one that runs a command Shield
/// does not read or that can remove protected files.
#[test]
fn tree_moves_that_can_change_protected_files_ask() {
    for schema in [1, 2] {
        let project = Project::new(schema);
        project.commit_all();
        let root = &project.root;
        git(root, &["switch", "-qc", "feature"]);
        fs::create_dir_all(root.join(".shield/state")).unwrap();
        fs::write(root.join(".shield/state/acme.json"), "{}").unwrap();
        git(root, &["add", "-f", ".shield/state/acme.json"]);
        git(root, &["commit", "-qm", "private state"]);
        git(root, &["switch", "-q", "main"]);
        for source in [
            "git rebase --onto feature main",
            "git rebase feature",
            "git switch feature",
            "git -c color.ui=never reset --hard feature",
            "git -c color.ui=never stash push -u",
            "git rebase --onto acme-missing main",
            "git rebase --exec 'touch .shield/state/acme.json' main",
            "git filter-branch --tree-filter true",
            "git bisect run true",
            "git sparse-checkout set src",
            "git switch --orphan acme-empty",
            "git stash apply 0",
            // Spellings Shield does not recognize.
            "git rebase --ont feature main",
            "git rebase --cont",
            "git switch --cre new feature",
            "git cherry-pick --stdin",
        ] {
            let receipt = project.shell(root, source);
            assert_eq!(receipt["decision"], "ask", "{source}: {receipt}");
            assert_eq!(
                receipt["code"], "policy-file-unknown",
                "{source}: {receipt}"
            );
        }
    }
}

/// Force staging and index edits of private state stay refused.
#[test]
fn private_state_cannot_be_staged_by_path_under_explicit_access() {
    let project = Project::new(2);
    git(&project.root, &["init", "-q", "-b", "main"]);
    fs::create_dir_all(project.root.join(".shield/state")).unwrap();
    fs::write(project.root.join(".shield/state/acme.json"), "{}").unwrap();
    for source in [
        "git add -f .shield/state/acme.json",
        "git add -f .",
        "git update-index --add .shield/state/acme.json",
    ] {
        let receipt = project.shell(&project.root, source);
        assert_eq!(receipt["code"], "protected-access", "{source}: {receipt}");
    }
}

/// A pick or rebase that brings in a policy change still asks.
#[test]
fn rebase_and_pick_steps_that_change_policy_files_still_ask() {
    let project = Project::new(1);
    project.commit_all();
    let root = &project.root;
    git(root, &["switch", "-qc", "feature"]);
    fs::write(root.join(".shield/rules.yml"), "# Acme\n").unwrap();
    git(root, &["commit", "-qam", "policy"]);
    let receipt = project.shell(root, "git rebase -i main~0");
    assert_ne!(receipt["decision"], "allow", "{receipt}");
    git(root, &["switch", "-q", "main"]);
    let receipt = project.shell(root, "git rebase -i feature");
    assert_ne!(receipt["decision"], "allow", "{receipt}");
}

fn chained_git_fixture(schema: u64) -> Project {
    let project = Project::new(schema);
    project.commit_all();
    let root = &project.root;
    // Set up a bare upstream whose main branch advances with a policy change
    // that the local project has not fetched yet.
    let remote = project.scratch.join("upstream.git");
    let peer = project.scratch.join("peer");
    git(
        &project.scratch,
        &["init", "-q", "--bare", "-b", "main", "upstream.git"],
    );
    git(root, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(root, &["push", "-q", "-u", "origin", "main"]);
    git(
        &project.scratch,
        &["clone", "-q", remote.to_str().unwrap(), "peer"],
    );
    fs::write(peer.join(".shield/rules.yml"), "# upstream policy change\n").unwrap();
    git(&peer, &["commit", "-qam", "upstream policy"]);
    git(&peer, &["push", "-q", "origin", "main"]);

    // Prepare local branches and stashes for sibling ref/stash/state checks.
    git(root, &["branch", "acme-same"]);
    git(root, &["switch", "-qc", "acme-open"]);
    fs::write(root.join(".shield/rules.yml"), "# branch policy change\n").unwrap();
    git(root, &["commit", "-qam", "branch policy"]);
    git(root, &["switch", "-q", "main"]);
    git(root, &["switch", "-qc", "acme-state"]);
    fs::write(
        root.join(".shield/.gitignore"),
        "# altered private ignore\n",
    )
    .unwrap();
    git(root, &["add", "-f", "--", ".shield/.gitignore"]);
    git(root, &["commit", "-qm", "branch private state"]);
    git(root, &["switch", "-q", "main"]);
    fs::write(root.join(".shield/rules.yml"), "# stashed policy\n").unwrap();
    git(root, &["stash", "push", "-q", "-m", "policy stash"]);
    fs::write(root.join("src/main.rs"), "fn stashed() {}\n").unwrap();
    git(root, &["stash", "push", "-q", "-m", "source stash"]);
    // Existing files matching branch names test `rm <branch> && git checkout <branch>`.
    fs::write(root.join("acme-open"), "placeholder\n").unwrap();
    fs::write(root.join("acme-state"), "placeholder\n").unwrap();
    project
}

#[test]
fn chained_mutating_commands_make_git_tree_moves_unpredictable() {
    let project = chained_git_fixture(1);
    let root = &project.root;

    // Standalone clean operations and read-only prefixes still inspect Git and
    // allow unchanged tree moves.
    project.assert_allowed(
        root,
        [
            "git stash apply",
            "git checkout acme-open",
            "git stash push --all -- src/main.rs",
            "git status && git merge --ff-only",
            "git diff --stat && git switch acme-same",
            "cd src && git switch acme-same",
            "grep -q main src/main.rs && git merge --ff-only",
            "git status >/dev/null 2>&1 && git merge --ff-only",
            "git merge --ff-only && git fetch",
        ],
    );

    // Chained commands that can move refs, stashes or files before a tree move
    // must ask in legacy policy, including in allow-all and disabled modes.
    for (dialect, source) in [
        ("posix", "git fetch && git merge --ff-only"),
        ("posix", "git merge --ff-only | git fetch"),
        ("posix", "git fetch && git rebase origin/main"),
        ("posix", "git fetch && git reset --hard origin/main"),
        ("posix", "git fetch && git switch -c acme-tmp origin/main"),
        ("posix", "git fetch && git checkout origin/main"),
        (
            "posix",
            "git branch -f acme-same acme-open && git switch acme-same",
        ),
        ("posix", "git reset --soft acme-open && git reset --hard"),
        ("posix", "git stash drop && git stash apply"),
        ("posix", "rm acme-open && git checkout acme-open"),
        ("powershell", "git fetch; git merge --ff-only"),
        ("cmd", "git fetch && git merge --ff-only"),
    ] {
        let receipt = project.shell_as(
            root,
            dialect,
            crate::review::session_modes::Mode::Default,
            source,
        );
        assert_eq!(receipt["decision"], "ask", "{dialect} {source}: {receipt}");
        assert_eq!(
            receipt["code"], "policy-file-unknown",
            "{dialect} {source}: {receipt}"
        );
        assert_eq!(
            receipt["policy_change"], true,
            "{dialect} {source}: {receipt}"
        );
    }

    let allow_all = project.shell_as(
        root,
        "posix",
        crate::review::session_modes::Mode::AllowAll,
        "git fetch && git merge --ff-only",
    );
    assert_eq!(allow_all["decision"], "ask", "{allow_all}");
    assert_eq!(allow_all["code"], "policy-file-unknown", "{allow_all}");

    let disabled = crate::review::mode::Disabled {
        root: root.clone(),
        cache: None,
    };
    for source in [
        "git fetch && git merge --ff-only",
        "rm acme-open && git checkout acme-open",
    ] {
        let op = json!({"kind":"shell","source":source,"dialect":"posix"});
        assert_eq!(
            protocol::disabled_protection(root, &op, &disabled, None),
            Err("protected-access"),
            "{source}"
        );
    }

    // Scoped `git stash push --all` after an index mutation is blocked.
    let stash = project.shell(
        root,
        "git read-tree acme-open && git stash push --all -- src/main.rs",
    );
    assert_eq!(stash["code"], "git-stash-index-unverified", "{stash}");

    // Fetching separately then checking with a read-only prefix catches the
    // fetched upstream policy change.
    git(root, &["fetch", "-q"]);
    let fetched = project.shell(root, "git status && git merge --ff-only");
    assert_eq!(fetched["decision"], "ask", "{fetched}");
    assert_eq!(fetched["code"], "policy-file-unknown", "{fetched}");
}

#[test]
fn chained_git_fetch_follows_policy_under_explicit_access_and_keeps_fixed_guards() {
    let project = chained_git_fixture(2);
    let root = &project.root;

    // Routine chained tree moves whose current refs leave private state
    // unchanged follow policy under explicit access, matching `git pull`.
    project.assert_allowed(
        root,
        [
            "git fetch && git merge --ff-only",
            "git fetch && git rebase origin/main",
            "git branch -f acme-tmp HEAD && git checkout src/main.rs",
        ],
    );
    // Earlier mutations must not bypass private-state queries, lone-word
    // checkout checks, non-ordinary globals, Asks forms or scoped stashes.
    for source in [
        "git branch -f acme-tmp HEAD && git switch acme-state",
        "git branch -f acme-tmp HEAD && git checkout acme-state",
        "git fetch && git -c color.ui=never reset --hard origin/main",
        "git fetch && git rebase --exec 'touch .shield/state/acme.json' origin/main",
    ] {
        let receipt = project.shell(root, source);
        assert_eq!(receipt["decision"], "ask", "{source}: {receipt}");
        assert_eq!(
            receipt["code"], "policy-file-unknown",
            "{source}: {receipt}"
        );
    }
    let disabled = crate::review::mode::Disabled {
        root: root.clone(),
        cache: None,
    };
    let op = json!({
        "kind": "shell",
        "source": "git branch -f acme-tmp HEAD && git switch acme-state",
        "dialect": "posix",
    });
    assert_eq!(
        protocol::disabled_protection(root, &op, &disabled, None),
        Err("protected-access")
    );
    let stash = project.shell(
        root,
        "git read-tree HEAD && git stash push --all -- src/main.rs",
    );
    assert_eq!(stash["code"], "git-stash-index-unverified", "{stash}");
}
