//! Verified local `git fast-export | git fast-import` pipelines.
use super::*;
use crate::{
    configuration::{Candidate, Evaluator},
    location::WorkingFiles,
    policy::{
        Decision, Scope,
        resolution::normalized::{Context, Input},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::Arc,
};

fn init_bare_repo(path: &Path) {
    fs::create_dir_all(path.join("objects/info")).unwrap();
    fs::create_dir_all(path.join("refs/heads")).unwrap();
    fs::write(path.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

fn init_worktree_repo(path: &Path) {
    init_bare_repo(&path.join(".git"));
}

fn init_linked_worktree(main_git: &Path, worktree: &Path) {
    let admin = main_git.join("worktrees/linked");
    fs::create_dir_all(&admin).unwrap();
    fs::create_dir_all(worktree).unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    fs::write(admin.join("HEAD"), "ref: refs/heads/linked\n").unwrap();
    let gitfile = worktree.join(".git");
    fs::write(admin.join("gitdir"), format!("{}\n", gitfile.display())).unwrap();
    fs::write(&gitfile, format!("gitdir: {}\n", admin.display())).unwrap();
}

fn pipeline_rules(destination: &Value, allow_export: bool, with_leading: bool) -> Vec<Value> {
    let mut arguments = json!({
        "kind": "options",
        "prefix": ["fast-import"],
        "flags": [
            "--done",
            "--quiet",
            "--stats",
            "--no-stats",
            "--force",
            "--allow-unsafe-features"
        ],
        "values": [
            "--date-format",
            "--max-pack-size",
            "--big-file-threshold",
            "--depth",
            "--active-branches",
            "--export-marks",
            "--import-marks",
            "--cat-blob-fd"
        ],
        "operands": false
    });
    if with_leading {
        arguments["leading"] = json!({"flags": ["--bare", "--no-pager", "-P"], "values": ["-C", "--git-dir", "--work-tree"]});
    }
    let mut rules = vec![json!({
        "id": "fast-import-local-export",
        "decision": "allow",
        "reason": "Allow bounded local git fast-export | git fast-import migration.",
        "conditions": {
            "domain": "argv",
            "executable": "git",
            "arguments": arguments
        },
        "requirements": {
            "git_fast_import_pipeline": {
                "producer": "local_git_fast_export",
                "destination": destination
            }
        },
        "on_unmet": {"decision": "ask"}
    })];
    if allow_export {
        rules.push(json!({
            "id": "fast-export-local",
            "decision": "allow",
            "reason": "Allow local git fast-export.",
            "conditions": {
                "domain": "argv",
                "executable": "git",
                "arguments": {"kind": "prefix", "values": ["fast-export"]},
                "cwd": {"within": {"root": "project"}}
            }
        }));
    }
    rules
}

fn evaluator_with(rules: &[Value], declarations: &[Value], config_yaml: &str) -> Evaluator {
    let custom = crate::policy::rules::document_with(rules, declarations).unwrap();
    let captured = Candidate::from_yaml(config_yaml)
        .unwrap()
        .capture(&[], Some(&custom.to_string()))
        .unwrap();
    Evaluator::new(vec![(Scope::Project, captured)]).unwrap()
}

fn eval_report(
    evaluator: &Evaluator,
    source: &str,
    project: &str,
    env: Option<BTreeMap<String, String>>,
    working_files: Option<WorkingFiles>,
) -> crate::configuration::NormalizedEvaluation {
    let input = Input::Shell {
        source: source.into(),
        dialect: "bash".into(),
        dialect_version: None,
        original_input: json!({"command": source}),
    };
    let ctx = Context {
        cwd: project.into(),
        environment: env,
        working_files,
    };
    evaluator
        .evaluate_normalized_report(&input, &ctx, project, None, "2026-01-01T00:00:00Z", &|| {
            Ok(())
        })
        .unwrap()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture verifies safe and unsafe producer, consumer, destination, and env matrices"
)]
fn verified_local_git_fast_export_pipeline_allows_safe_imports_and_keeps_unsafe_forms_asking() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let project = base.join("project");
    let outside = base.join("outside");
    let bare_dest = project.join("target/converted.git");
    let worktree_dest = project.join("target/converted-worktree");
    let linked_inside_worktree = project.join("target/linked-inside");
    let empty_dir = project.join("target/not-a-repo");
    let partial_bare = project.join("target/partial.git");
    let bogus_head_bare = project.join("target/bogus-head.git");
    let decoy_worktree = project.join("target/decoy-worktree");
    let backlink_only_worktree = project.join("target/backlink-only");
    let outside_bare = outside.join("external.git");
    let protected_bare = project.join(".shield/repo.git");
    let grouped_protected_bare = project.join(".config/shield/repo.git");
    let alt_outside_bare = project.join("target/alt-outside.git");
    let linked_outside_worktree = project.join("target/linked-outside");
    let scope_protected = project.join("agent-home/repo.git");

    init_worktree_repo(&project);
    init_bare_repo(&bare_dest);
    init_worktree_repo(&worktree_dest);
    init_linked_worktree(&bare_dest, &linked_inside_worktree);
    fs::create_dir_all(&empty_dir).unwrap();
    // Partial bare dir missing `refs/` and bogus `HEAD` file.
    fs::create_dir_all(partial_bare.join("objects")).unwrap();
    fs::write(partial_bare.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(bogus_head_bare.join("objects")).unwrap();
    fs::create_dir_all(bogus_head_bare.join("refs")).unwrap();
    fs::write(bogus_head_bare.join("HEAD"), "not a valid git head\n").unwrap();
    // Decoy worktree: has tracked `HEAD` and `objects/` + `refs/`, AND a `.git`
    // gitfile pointing outside. `.git` must win over bare inference.
    init_bare_repo(&decoy_worktree);
    init_bare_repo(&outside_bare);
    fs::write(
        decoy_worktree.join(".git"),
        format!("gitdir: {}\n", outside_bare.display()),
    )
    .unwrap();
    // Linked worktree whose admin folder has only a back-link and no storage.
    let empty_admin = project.join("target/empty-admin");
    fs::create_dir_all(&empty_admin).unwrap();
    fs::create_dir_all(&backlink_only_worktree).unwrap();
    let backlink_gitfile = backlink_only_worktree.join(".git");
    fs::write(
        empty_admin.join("gitdir"),
        format!("{}\n", backlink_gitfile.display()),
    )
    .unwrap();
    fs::write(
        &backlink_gitfile,
        format!("gitdir: {}\n", empty_admin.display()),
    )
    .unwrap();

    init_bare_repo(&protected_bare);
    init_bare_repo(&grouped_protected_bare);
    init_bare_repo(&alt_outside_bare);
    fs::write(
        alt_outside_bare.join("objects/info/alternates"),
        format!("{}\n", outside_bare.join("objects").display()),
    )
    .unwrap();
    fs::create_dir_all(&linked_outside_worktree).unwrap();
    fs::write(
        linked_outside_worktree.join(".git"),
        format!("gitdir: {}\n", outside_bare.display()),
    )
    .unwrap();
    init_bare_repo(&scope_protected);
    fs::write(project.join("stream.fi"), "done\n").unwrap();

    #[cfg(unix)]
    let symlink_outside = {
        let link = project.join("target/symlink-outside.git");
        std::os::unix::fs::symlink(&outside_bare, &link).unwrap();
        link
    };

    let project_str = project.to_str().unwrap();
    let destination = json!({
        "within": {"root": "project"},
        "exclude": [{"root": "project", "path": ".git"}]
    });
    let scope = WorkingFiles {
        protected: vec![project.join("agent-home")],
        ..Default::default()
    };
    let config = "schema_version: 2\npacks: []\nrules: rules.json\n";
    let dir_decl =
        [json!({"executable": "git", "option": "-C", "paths": "follow", "repeat": "chain"})];

    // Both direct leading-grammar matching AND plain prefix matching via `-C`
    // directory-option fallback must verify the pipeline.
    for (with_leading, decls) in [(true, &[][..]), (false, &dir_decl[..])] {
        let evaluator = evaluator_with(
            &pipeline_rules(&destination, true, with_leading),
            decls,
            config,
        );
        let run = |cmd: &str| {
            eval_report(
                &evaluator,
                cmd,
                project_str,
                Some(BTreeMap::new()),
                Some(scope.clone()),
            )
            .decision
        };

        // Issue #1372 exact example and safe variations succeed (including producer-only
        // and consumer-only `2>/dev/null`).
        let mut allowed = vec![
            "git fast-export --signed-commits=verbatim --use-done-feature --branches --tags | git -C target/converted.git fast-import --done --quiet",
            "git fast-export --all 2>/dev/null | git -C target/converted-worktree fast-import --stats",
            "git fast-export --all | git -C target/converted-worktree fast-import --stats 2>/dev/null",
            "git fast-export --branches | git -C target/linked-inside fast-import --quiet",
        ];
        if with_leading {
            allowed.extend([
                "git fast-export --branches | git --git-dir=target/converted.git fast-import --quiet",
                "git fast-export --branches | git --git-dir=target/linked-inside/.git fast-import --quiet",
            ]);
        }
        for cmd in allowed {
            assert_eq!(
                run(cmd),
                Decision::Allow,
                "safe pipeline should allow (with_leading={with_leading}): {cmd}"
            );
        }

        // Arbitrary stdin, unverified producers, and stderr-merged pipes keep asking.
        for cmd in [
            "git -C target/converted.git fast-import --done --quiet",
            "git -C target/converted.git fast-import --done < stream.fi",
            "cat stream.fi | git -C target/converted.git fast-import --done --quiet",
            "echo done | git -C target/converted.git fast-import --done",
            "git fast-export --branches |& git -C target/converted.git fast-import --quiet",
            "git fast-export --export-marks=marks.txt --branches | git -C target/converted.git fast-import --quiet",
            "git fast-export --import-marks=marks.txt --branches | git -C target/converted.git fast-import --quiet",
            "git -c core.fsmonitor=true fast-export --branches | git -C target/converted.git fast-import --quiet",
            "FOO=1 git fast-export --branches | git -C target/converted.git fast-import --quiet",
            "/opt/homebrew/bin/git fast-export --branches | git -C target/converted.git fast-import --quiet",
        ] {
            assert_eq!(
                run(cmd),
                Decision::Ask,
                "unverified producer should ask (with_leading={with_leading}): {cmd}"
            );
        }

        // Unsafe consumer flags, redirections, assignments, and wrappers keep asking.
        for cmd in [
            "git fast-export --branches | git -C target/converted.git fast-import --force",
            "git fast-export --branches | git -C target/converted.git fast-import --allow-unsafe-features",
            "git fast-export --branches | git --bare -C target/converted.git fast-import --quiet",
            "git fast-export --branches | git -C target/converted.git fast-import --export-marks=marks.txt",
            "git fast-export --branches | git -C target/converted.git fast-import --import-marks=marks.txt",
            "git fast-export --branches | git -C target/converted.git fast-import --cat-blob-fd=3",
            "git fast-export --branches | git -C target/converted.git -c core.bare=false fast-import --quiet",
            "git fast-export --branches | git -C target/converted.git fast-import --quiet > out.txt",
            "git fast-export --branches | GIT_DIR=target/converted.git git fast-import --quiet",
            "git fast-export --branches | env git -C target/converted.git fast-import --quiet",
        ] {
            assert_eq!(
                run(cmd),
                Decision::Ask,
                "unsafe consumer should ask (with_leading={with_leading}): {cmd}"
            );
        }

        // Outside, uninitialized, incomplete, decoy, backlink-only, excluded,
        // alternates-escaping, linked-outside, and protected destinations keep asking.
        let bad_dests = [
            format!(
                "git fast-export --branches | git -C '{}' fast-import --quiet",
                outside_bare.display()
            ),
            "git fast-export --branches | git -C target/not-a-repo fast-import --quiet".into(),
            "git fast-export --branches | git -C target/partial.git fast-import --quiet".into(),
            "git fast-export --branches | git -C target/bogus-head.git fast-import --quiet".into(),
            "git fast-export --branches | git -C target/decoy-worktree fast-import --quiet".into(),
            "git fast-export --branches | git -C target/backlink-only fast-import --quiet".into(),
            "git fast-export --branches | git fast-import --quiet".into(),
            "git fast-export --branches | git -C .shield/repo.git fast-import --quiet".into(),
            "git fast-export --branches | git -C .config/shield/repo.git fast-import --quiet"
                .into(),
            "git fast-export --branches | git -C target/alt-outside.git fast-import --quiet".into(),
            "git fast-export --branches | git -C target/linked-outside fast-import --quiet".into(),
            "git fast-export --branches | git -C agent-home/repo.git fast-import --quiet".into(),
        ];
        for cmd in &bad_dests {
            assert_eq!(
                run(cmd),
                Decision::Ask,
                "bad destination should ask (with_leading={with_leading}): {cmd}"
            );
        }
        #[cfg(unix)]
        assert_eq!(
            run(&format!(
                "git fast-export --branches | git -C '{}' fast-import --quiet",
                symlink_outside.display()
            )),
            Decision::Ask,
            "symlink destination should ask (with_leading={with_leading})"
        );

        // Missing environment evidence (None + no observed nonempty_environment) asks;
        // observed empty nonempty_environment alone allows; dangerous var in either source asks.
        assert_eq!(
            eval_report(
                &evaluator,
                "git fast-export --branches | git -C target/converted.git fast-import --quiet",
                project_str,
                None,
                Some(scope.clone()),
            )
            .decision,
            Decision::Ask
        );
        let observed_clean = WorkingFiles {
            nonempty_environment: Some(Arc::new(BTreeSet::new())),
            ..scope.clone()
        };
        assert_eq!(
            eval_report(
                &evaluator,
                "git fast-export --branches | git -C target/converted.git fast-import --quiet",
                project_str,
                None,
                Some(observed_clean),
            )
            .decision,
            Decision::Allow
        );
        let observed_dirty = WorkingFiles {
            nonempty_environment: Some(Arc::new(BTreeSet::from(["GIT_DIR".into()]))),
            ..scope.clone()
        };
        assert_eq!(
            eval_report(
                &evaluator,
                "git fast-export --branches | git -C target/converted.git fast-import --quiet",
                project_str,
                Some(BTreeMap::new()),
                Some(observed_dirty),
            )
            .decision,
            Decision::Ask
        );
        for var in ["GIT_DIR", "GIT_CONFIG_PARAMETERS", "GIT_EXEC_PATH"] {
            let mut env = BTreeMap::new();
            env.insert(var.into(), "/tmp/override".into());
            assert_eq!(
                eval_report(
                    &evaluator,
                    "git fast-export --branches | git -C target/converted.git fast-import --quiet",
                    project_str,
                    Some(env),
                    Some(scope.clone()),
                )
                .decision,
                Decision::Ask,
                "dangerous env {var} should ask (with_leading={with_leading})"
            );
        }
    }

    // If `git fast-export` itself is NOT allowed by policy, the pipeline asks.
    let no_export_evaluator = evaluator_with(
        &pipeline_rules(&destination, false, false),
        &dir_decl,
        config,
    );
    assert_eq!(
        eval_report(
            &no_export_evaluator,
            "git fast-export --branches | git -C target/converted.git fast-import --quiet",
            project_str,
            Some(BTreeMap::new()),
            Some(scope.clone()),
        )
        .decision,
        Decision::Ask
    );

    // Narrow destination `{root: project, path: target}` from project root cwd allows
    // both `-C target/converted.git` and `--git-dir=target/converted.git`, while
    // rejecting outside siblings.
    let narrow_dest = json!({"within": {"root": "project", "path": "target"}});
    let narrow_eval = evaluator_with(&pipeline_rules(&narrow_dest, true, true), &[], config);
    for cmd in [
        "git fast-export --branches | git -C target/converted.git fast-import --quiet",
        "git fast-export --branches | git --git-dir=target/converted.git fast-import --quiet",
    ] {
        assert_eq!(
            eval_report(
                &narrow_eval,
                cmd,
                project_str,
                Some(BTreeMap::new()),
                Some(scope.clone()),
            )
            .decision,
            Decision::Allow,
            "narrow dest: {cmd}"
        );
    }
    assert_eq!(
        eval_report(
            &narrow_eval,
            &format!(
                "git fast-export --branches | git --git-dir='{}' fast-import --quiet",
                outside_bare.display()
            ),
            project_str,
            Some(BTreeMap::new()),
            Some(scope.clone()),
        )
        .decision,
        Decision::Ask
    );

    // Directory fallback with `--git-dir` (`paths: selector`) or `--work-tree`
    // (`paths: unchanged`) cannot hide an excluded repository or `--work-tree`.
    let archive_bare = project.join("target/archive.git");
    init_bare_repo(&archive_bare);
    let selector_decls = [
        json!({"executable": "git", "option": "--git-dir", "paths": "selector"}),
        json!({"executable": "git", "option": "--work-tree", "paths": "unchanged"}),
    ];
    let exclude_archive = json!({
        "within": {"root": "project"},
        "exclude": [{"root": "project", "path": "target/archive.git"}]
    });
    let selector_eval = evaluator_with(
        &pipeline_rules(&exclude_archive, true, false),
        &selector_decls,
        config,
    );
    for cmd in [
        "git fast-export --branches | git --git-dir=target/archive.git fast-import --quiet",
        "git fast-export --branches | git --work-tree=. fast-import --quiet",
    ] {
        assert_eq!(
            eval_report(
                &selector_eval,
                cmd,
                project_str,
                Some(BTreeMap::new()),
                Some(scope.clone()),
            )
            .decision,
            Decision::Ask,
            "selector/unchanged fallback must not bypass check: {cmd}"
        );
    }

    // `access_paths.deny_write` takes precedence with `project-write-denied`
    // for both an excluded bare repo and an excluded linked common repo, while
    // a permitted sibling still allows.
    let sibling_bare = project.join("target/allowed.git");
    init_bare_repo(&sibling_bare);
    let deny_write_config = "schema_version: 2\npacks: []\nrules: rules.json\naccess_paths:\n  deny_write:\n    - target/converted.git\n";
    let deny_write_eval = evaluator_with(
        &pipeline_rules(&json!({"within": {"root": "write"}}), true, false),
        &dir_decl,
        deny_write_config,
    );
    for cmd in [
        "git fast-export --branches | git -C target/converted.git fast-import --quiet",
        "git fast-export --branches | git -C target/linked-inside fast-import --quiet",
    ] {
        let report = eval_report(
            &deny_write_eval,
            cmd,
            project_str,
            Some(BTreeMap::new()),
            Some(scope.clone()),
        );
        assert_eq!(report.decision, Decision::Deny, "{cmd}");
        let rendered = serde_json::to_string(&report.explanation).unwrap();
        assert!(
            rendered.contains("project-write-denied"),
            "expected project-write-denied for {cmd}: {rendered}"
        );
    }
    assert_eq!(
        eval_report(
            &deny_write_eval,
            "git fast-export --branches | git -C target/allowed.git fast-import --quiet",
            project_str,
            Some(BTreeMap::new()),
            Some(scope),
        )
        .decision,
        Decision::Allow
    );
}
