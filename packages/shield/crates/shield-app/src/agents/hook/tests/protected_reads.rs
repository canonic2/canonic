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
        let request = json!({"protocol_version":1,"request_id":"protected-reads-acme",
            "expected_project_id":self.id,"cwd":cwd,
            "operation":{"kind":"shell","source":source,"dialect":"posix"},
            "host":null,"approval_request_id":null});
        protocol::evaluate_native(
            &self.root,
            &serde_json::to_vec(&request).unwrap(),
            &json!({}),
            NativeContext {
                integration: "claude",
                event: Event::Before,
                approval: NativeApproval::Prompt,
                session_mode: crate::review::session_modes::Mode::Default,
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
