use super::{Category, Options, Severity, analyze};
use crate::interface::cli::{Cli, Command};
use clap::Parser;
use std::{fs, path::Path, path::PathBuf};
use tempfile::TempDir;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

#[test]
fn clean_project_passes_with_zero_findings() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path(),
        "AGENTS.md",
        "# Project\n\nSee [guide](docs/guide.md) and `not-a-link.md`.\n\n```md\n[ignored](missing-in-code.md)\n```\n",
    );
    write(temp.path(), "docs/guide.md", "# Guide\n");
    write(
        temp.path(),
        ".agents/rules/style.md",
        "---\ntrigger: always_on\n---\n\nKeep code simple.\n",
    );
    write(
        temp.path(),
        ".agents/skills/release-check/SKILL.md",
        "---\nname: release-check\ndescription: Verify release readiness before tagging.\n---\n\nSee [notes](references/notes.md).\n",
    );
    write(
        temp.path(),
        ".agents/skills/release-check/references/notes.md",
        "# Release notes\n",
    );
    write(
        temp.path(),
        ".claude/agents/reviewer.md",
        "---\nname: reviewer\ndescription: Reviews pull requests independently.\n---\n\nReview carefully.\n",
    );
    write(
        temp.path(),
        ".codex/agents/reviewer.toml",
        "name = \"reviewer\"\ndescription = \"Reviews pull requests.\"\ndeveloper_instructions = \"Review carefully.\"\n",
    );

    let report = analyze(temp.path(), &Options::default()).unwrap();
    assert!(report.passed, "unexpected findings: {:?}", report.findings);
    assert_eq!(report.summary.errors, 0);
    assert_eq!(report.summary.warnings, 0);
    assert!(report.summary.files_scanned >= 5);
}

#[test]
fn detects_agy_rule_limit_and_codex_ancestor_chain_limit() {
    let temp = TempDir::new().unwrap();
    // 25,000 bytes: exceeds AGY 24,000-byte limit, below Codex 32,768-byte single-file cap.
    write(temp.path(), "AGENTS.md", &"a".repeat(25_000));
    // Adding 10,000 bytes in a nested package pushes Codex combined chain to 35,000 > 32,768.
    write(temp.path(), "packages/app/AGENTS.md", &"b".repeat(10_000));

    let report = analyze(
        temp.path(),
        &Options {
            agents: vec!["agy".into(), "codex".into()],
            ..Options::default()
        },
    )
    .unwrap();

    assert!(!report.passed);
    assert!(report.findings.iter().any(|f| {
        f.code == "agy_rule_byte_limit" && f.path == "AGENTS.md" && f.severity == Severity::Error
    }));
    assert!(report.findings.iter().any(|f| {
        f.code == "codex_project_doc_byte_limit"
            && f.path == "packages/app/AGENTS.md"
            && f.severity == Severity::Error
    }));
}

#[test]
fn detects_expanded_include_overflow_and_cyclic_includes() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path(),
        ".agents/rules/parent.md",
        "---\ntrigger: always_on\n---\n\n@[chunk](./chunk.md)\n",
    );
    write(temp.path(), ".agents/rules/chunk.md", &"x".repeat(25_000));
    write(
        temp.path(),
        ".agents/rules/loop-a.md",
        "---\ntrigger: always_on\n---\n\n@[b](./loop-b.md)\n",
    );
    write(
        temp.path(),
        ".agents/rules/loop-b.md",
        "---\ntrigger: always_on\n---\n\n@[a](./loop-a.md)\n",
    );

    let report = analyze(
        temp.path(),
        &Options {
            agents: vec!["agy".into()],
            ..Options::default()
        },
    )
    .unwrap();

    assert!(
        report
            .findings
            .iter()
            .any(|f| { f.code == "agy_rule_byte_limit" && f.path == ".agents/rules/parent.md" })
    );
    assert!(report.findings.iter().any(|f| {
        f.code == "cyclic_include"
            && matches!(
                f.path.as_str(),
                ".agents/rules/loop-a.md" | ".agents/rules/loop-b.md"
            )
    }));
}

#[test]
fn detects_frontmatter_schema_and_toml_errors() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path(),
        ".agents/skills/bad-skill/SKILL.md",
        "---\nname: Bad_Name\n---\n\nMissing description and invalid name.\n",
    );
    write(
        temp.path(),
        ".agents/skills/no-fm/SKILL.md",
        "# Skill without frontmatter\n",
    );
    write(
        temp.path(),
        ".agents/rules/bad-trigger.md",
        "---\ntrigger: whenever\n---\n\nRule text.\n",
    );
    write(
        temp.path(),
        ".codex/agents/broken.toml",
        "name = \"unterminated\n",
    );

    let report = analyze(temp.path(), &Options::default()).unwrap();
    let codes: Vec<&str> = report.findings.iter().map(|f| f.code).collect();
    assert!(codes.contains(&"skill_invalid_name"), "{codes:?}");
    assert!(codes.contains(&"skill_missing_description"), "{codes:?}");
    assert!(codes.contains(&"skill_missing_frontmatter"), "{codes:?}");
    assert!(codes.contains(&"rule_unknown_trigger"), "{codes:?}");
    assert!(codes.contains(&"agent_invalid_toml"), "{codes:?}");
}

#[test]
fn detects_broken_links_includes_and_path_traversal_while_ignoring_code_and_urls() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path(),
        "AGENTS.md",
        "# Guide\n\n\
         - [external](https://example.com/page)\n\
         - [anchor](#section)\n\
         - [template]({{path}}/file.md)\n\
         - [missing](./does-not-exist.md)\n\
         - @[missing-inc](./no-inc.md)\n\
         - [escape](../../outside-root.md)\n\
         - `[code-link](./ignored.md)`\n",
    );

    let report = analyze(temp.path(), &Options::default()).unwrap();
    let link_codes: Vec<(&str, Option<usize>)> = report
        .findings
        .iter()
        .filter(|f| f.category == Category::Links)
        .map(|f| (f.code, f.line))
        .collect();
    assert!(
        link_codes.contains(&("broken_link", Some(6))),
        "{link_codes:?}"
    );
    assert!(
        link_codes.contains(&("broken_include", Some(7))),
        "{link_codes:?}"
    );
    assert!(
        link_codes.contains(&("link_escapes_root", Some(8))),
        "{link_codes:?}"
    );
    assert_eq!(link_codes.len(), 3, "{link_codes:?}");
}

#[test]
fn detects_duplicate_skill_names_within_scope_but_allows_same_skill_across_hosts() {
    let temp = TempDir::new().unwrap();
    let skill = "---\nname: deploy\ndescription: Deploy the app safely.\n---\n\nRun deploy.\n";
    // Same skill mirrored across two host roots: allowed.
    write(temp.path(), ".agents/skills/deploy/SKILL.md", skill);
    write(temp.path(), ".claude/skills/deploy/SKILL.md", skill);
    // Second skill with the same declared name inside the same root: error.
    write(temp.path(), ".agents/skills/deploy-copy/SKILL.md", skill);

    let report = analyze(temp.path(), &Options::default()).unwrap();
    let dupes: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.code == "duplicate_skill_name")
        .collect();
    assert_eq!(dupes.len(), 1, "{dupes:?}");
    assert_eq!(dupes[0].path, ".agents/skills/deploy-copy/SKILL.md");
}

#[test]
fn explicit_source_path_lints_rules_skills_guides_and_packs() {
    let temp = TempDir::new().unwrap();
    write(temp.path(), "sources/guides/AGENTS.md", &"g".repeat(24_500));
    write(temp.path(), "sources/rules/empty.md", "   \n\t\n");
    write(
        temp.path(),
        "sources/packs/demo/skills/alpha/SKILL.md",
        "---\nname: alpha\ndescription: Pack skill.\n---\n\nSee [missing](references/nope.md).\n",
    );

    let report = analyze(
        temp.path(),
        &Options {
            paths: vec![PathBuf::from("sources")],
            agents: vec!["agy".into()],
            ..Options::default()
        },
    )
    .unwrap();

    let codes: Vec<&str> = report.findings.iter().map(|f| f.code).collect();
    assert!(codes.contains(&"agy_rule_byte_limit"), "{codes:?}");
    assert!(codes.contains(&"empty_file"), "{codes:?}");
    assert!(codes.contains(&"broken_link"), "{codes:?}");
}

#[test]
fn strict_mode_and_severity_filter_control_pass_and_output() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path(),
        "AGENTS.md",
        &"a".repeat(21_000), // Triggers AGY near-limit warning (87.5%), no errors.
    );

    let normal = analyze(
        temp.path(),
        &Options {
            agents: vec!["agy".into()],
            ..Options::default()
        },
    )
    .unwrap();
    assert!(normal.passed);
    assert_eq!(normal.summary.warnings, 1);

    let strict = analyze(
        temp.path(),
        &Options {
            agents: vec!["agy".into()],
            strict: true,
            ..Options::default()
        },
    )
    .unwrap();
    assert!(!strict.passed);

    let errors_only = analyze(
        temp.path(),
        &Options {
            agents: vec!["agy".into()],
            min_severity: Some(Severity::Error),
            strict: true,
            ..Options::default()
        },
    )
    .unwrap();
    assert!(errors_only.passed);
    assert_eq!(errors_only.findings.len(), 0);
}

#[test]
fn rejects_unknown_agent_and_missing_path() {
    let temp = TempDir::new().unwrap();
    let bad_agent = analyze(
        temp.path(),
        &Options {
            agents: vec!["not-a-host".into()],
            ..Options::default()
        },
    );
    assert!(bad_agent.is_err());

    let missing_path = analyze(
        temp.path(),
        &Options {
            paths: vec![PathBuf::from("missing-dir")],
            ..Options::default()
        },
    );
    assert!(missing_path.is_err());
}

#[cfg(unix)]
#[test]
fn detects_symlinks_inside_asset_trees() {
    let temp = TempDir::new().unwrap();
    write(temp.path(), "docs/real.md", "# Real\n");
    fs::create_dir_all(temp.path().join(".agents/rules")).unwrap();
    std::os::unix::fs::symlink(
        temp.path().join("docs/real.md"),
        temp.path().join(".agents/rules/linked.md"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        temp.path().join("docs/missing.md"),
        temp.path().join(".agents/rules/dangling.md"),
    )
    .unwrap();

    let report = analyze(temp.path(), &Options::default()).unwrap();
    assert!(report.findings.iter().any(|f| f.code == "symlink_asset"));
    assert!(report.findings.iter().any(|f| f.code == "broken_symlink"));
}

#[test]
fn cli_parses_lint_arguments_and_mcp_catalog_exposes_read_only_lint() {
    let cli = Cli::try_parse_from([
        "hub",
        "--json",
        "lint",
        "--path",
        "sources",
        "--agent",
        "agy",
        "--agent",
        "codex",
        "--severity",
        "warning",
        "--strict",
    ])
    .unwrap();
    assert!(cli.json);
    assert!(matches!(
        cli.command,
        Command::Lint(ref args)
            if args.path == [PathBuf::from("sources")]
                && args.agent == ["agy", "codex"]
                && args.severity == Some(super::api::SeverityArg::Warning)
                && args.strict
    ));

    let catalog = crate::interface::mcp::catalog::catalog().unwrap();
    let tool = catalog.get("lint").expect("lint tool in MCP catalog");
    assert!(tool.read_only());
    assert_eq!(
        tool.input_schema["properties"]["agents"]["items"]["enum"],
        serde_json::json!(["agy", "claude", "codex", "gemini"])
    );
}

#[test]
fn invalid_agent_and_missing_path_return_invalid_arguments_exit_2() {
    let temp = TempDir::new().unwrap();
    let bad_agent = analyze(
        temp.path(),
        &Options {
            agents: vec!["not-a-host".into()],
            ..Options::default()
        },
    )
    .unwrap_err();
    assert_eq!(bad_agent.code, "invalid_arguments");
    assert_eq!(bad_agent.exit_code(), 2);

    let missing_path = analyze(
        temp.path(),
        &Options {
            paths: vec![PathBuf::from("missing-dir")],
            ..Options::default()
        },
    )
    .unwrap_err();
    assert_eq!(missing_path.code, "invalid_arguments");
    assert_eq!(missing_path.exit_code(), 2);
}

#[test]
fn native_mode_ignores_ordinary_agents_and_skills_directories() {
    let temp = TempDir::new().unwrap();
    write(temp.path(), "AGENTS.md", "# Project\n");
    write(
        temp.path(),
        "docs/agents/overview.md",
        "---\ntitle: Overview\n---\n\nJust documentation.\n",
    );
    write(
        temp.path(),
        "src/skills/math/SKILL.md",
        "# Not an installed agent skill\n",
    );

    let report = analyze(temp.path(), &Options::default()).unwrap();
    assert!(report.passed, "unexpected findings: {:?}", report.findings);
    assert_eq!(report.summary.files_scanned, 1);
}

#[test]
fn codex_toml_agent_requires_name_description_and_developer_instructions() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path(),
        ".codex/agents/incomplete.toml",
        "name = \"reviewer\"\n",
    );

    let report = analyze(temp.path(), &Options::default()).unwrap();
    let codes: Vec<&str> = report.findings.iter().map(|f| f.code).collect();
    assert!(codes.contains(&"agent_missing_description"), "{codes:?}");
    assert!(
        codes.contains(&"agent_missing_developer_instructions"),
        "{codes:?}"
    );
}

#[test]
fn explicit_paths_enforce_project_containment_and_deduplicate() {
    let outer = TempDir::new().unwrap();
    let project = outer.path().join("project");
    fs::create_dir_all(&project).unwrap();
    write(outer.path(), "secret.md", "# Outside\n");
    write(&project, "AGENTS.md", "# Project\n");
    write(&project, "sub/dummy.txt", "x");

    let rel_escape = analyze(
        &project,
        &Options {
            paths: vec![PathBuf::from("../secret.md")],
            ..Options::default()
        },
    )
    .unwrap_err();
    assert_eq!(rel_escape.code, "invalid_arguments");

    let abs_escape = analyze(
        &project,
        &Options {
            paths: vec![outer.path().join("secret.md")],
            ..Options::default()
        },
    )
    .unwrap_err();
    assert_eq!(abs_escape.code, "invalid_arguments");

    let dedup = analyze(
        &project,
        &Options {
            paths: vec![
                PathBuf::from("sub/../AGENTS.md"),
                PathBuf::from("AGENTS.md"),
            ],
            ..Options::default()
        },
    )
    .unwrap();
    assert!(dedup.passed, "{:?}", dedup.findings);
    assert_eq!(dedup.summary.files_scanned, 1);
}

#[cfg(unix)]
#[test]
fn explicit_path_rejects_trailing_slash_and_intermediate_escaping_symlinks() {
    let outer = TempDir::new().unwrap();
    let project = outer.path().join("project");
    let external = outer.path().join("external");
    fs::create_dir_all(&project).unwrap();
    write(&external, "AGENTS.md", "# External\n");
    std::os::unix::fs::symlink(&external, project.join("escape_dir")).unwrap();

    let trailing = analyze(
        &project,
        &Options {
            paths: vec![PathBuf::from("escape_dir/")],
            ..Options::default()
        },
    )
    .unwrap_err();
    assert_eq!(trailing.code, "invalid_arguments");

    let intermediate = analyze(
        &project,
        &Options {
            paths: vec![PathBuf::from("escape_dir/AGENTS.md")],
            ..Options::default()
        },
    )
    .unwrap_err();
    assert_eq!(intermediate.code, "invalid_arguments");
}

#[test]
fn per_file_byte_cap_and_depth_limit_prevent_passing() {
    let temp = TempDir::new().unwrap();
    // Over 1 MiB single-file cap.
    write(temp.path(), "AGENTS.md", &"a".repeat(1_048_600));
    // Nested beyond MAX_DEPTH (12).
    write(
        temp.path(),
        "a/b/c/d/e/f/g/h/i/j/k/l/m/n/AGENTS.md",
        "# Deep\n",
    );

    let report = analyze(temp.path(), &Options::default()).unwrap();
    assert!(!report.passed);
    assert!(report.summary.truncated);
    let codes: Vec<&str> = report.findings.iter().map(|f| f.code).collect();
    assert!(codes.contains(&"file_too_large"), "{codes:?}");
    assert!(codes.contains(&"scan_depth_limit"), "{codes:?}");
}

#[test]
fn frontmatter_links_and_protocol_relative_urls_are_not_flagged() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path(),
        ".agents/skills/doc-helper/SKILL.md",
        "---\nname: doc-helper\ndescription: \"Formats [links](not-a-real-file.md) and @[inc](missing.md).\"\n---\n\nSee [CDN](//cdn.example.com/lib.js).\n",
    );

    let report = analyze(temp.path(), &Options::default()).unwrap();
    assert!(report.passed, "unexpected findings: {:?}", report.findings);
}

#[cfg(unix)]
#[test]
fn dangling_symlink_directory_include_and_valid_symlink_include_behave_accurately() {
    let temp = TempDir::new().unwrap();
    write(temp.path(), "docs/big.md", &"x".repeat(25_000));
    fs::create_dir_all(temp.path().join("docs/sub")).unwrap();
    std::os::unix::fs::symlink(
        temp.path().join("docs/does-not-exist.md"),
        temp.path().join("docs/dangling.md"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        temp.path().join("docs/big.md"),
        temp.path().join("docs/valid-link.md"),
    )
    .unwrap();
    write(
        temp.path(),
        "AGENTS.md",
        "# Guide\n\n- [dangling](docs/dangling.md)\n- @[dir](docs/sub)\n- @[valid](docs/valid-link.md)\n",
    );

    let report = analyze(
        temp.path(),
        &Options {
            agents: vec!["agy".into()],
            ..Options::default()
        },
    )
    .unwrap();
    let codes: Vec<&str> = report.findings.iter().map(|f| f.code).collect();
    assert!(codes.contains(&"broken_link"), "{codes:?}");
    assert!(codes.contains(&"invalid_include_target"), "{codes:?}");
    assert!(codes.contains(&"agy_rule_byte_limit"), "{codes:?}");
}

#[test]
fn nested_includes_validate_missing_targets_and_attribute_cycles_to_actual_file() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path(),
        "AGENTS.md",
        "# Root\n\n@[frag](docs/frag.md)\n",
    );
    write(
        temp.path(),
        "docs/frag.md",
        "line 1\nline 2\n@[missing](./nope.md)\n@[loop](loop.md)\n",
    );
    write(
        temp.path(),
        "docs/loop.md",
        "a\nb\nc\nd\n@[back](frag.md)\n",
    );

    let report = analyze(temp.path(), &Options::default()).unwrap();
    assert!(
        report.findings.iter().any(|f| {
            f.code == "broken_include" && f.path == "docs/frag.md" && f.line == Some(3)
        }),
        "{:?}",
        report.findings
    );
    assert!(
        report.findings.iter().any(|f| {
            f.code == "cyclic_include" && f.path == "docs/loop.md" && f.line == Some(5)
        }),
        "{:?}",
        report.findings
    );
}

#[test]
fn cursor_github_and_skill_rules_are_excluded_from_agy_limits() {
    let temp = TempDir::new().unwrap();
    write(temp.path(), ".cursor/rules/big.mdc", &"c".repeat(25_000));
    write(
        temp.path(),
        ".github/instructions/big.instructions.md",
        &"g".repeat(25_000),
    );
    write(
        temp.path(),
        ".agents/skills/my-skill/SKILL.md",
        "---\nname: my-skill\ndescription: Skill with bundled rule.\n---\n\nBody.\n",
    );
    write(
        temp.path(),
        ".agents/skills/my-skill/rules/local.md",
        &"r".repeat(1_000),
    );

    let report = analyze(
        temp.path(),
        &Options {
            agents: vec!["agy".into()],
            ..Options::default()
        },
    )
    .unwrap();
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.code == "agy_rule_byte_limit"),
        "{:?}",
        report.findings
    );
}

#[test]
fn unsafe_path_catches_reserved_skill_folder_name_and_output_escapes_controls() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path(),
        ".agents/skills/CON/SKILL.md",
        "---\nname: con-skill\ndescription: Reserved Windows folder name.\n---\n\nBody.\n",
    );

    let report = analyze(temp.path(), &Options::default()).unwrap();
    assert!(
        report
            .findings
            .iter()
            .any(|f| { f.code == "unsafe_path" && f.path == ".agents/skills/CON/SKILL.md" }),
        "{:?}",
        report.findings
    );

    let data = serde_json::json!({
        "passed": false,
        "agents": ["agy"],
        "summary": {"files_scanned": 1, "errors": 1, "warnings": 0, "truncated": false},
        "findings": [{
            "severity": "error",
            "category": "hygiene",
            "code": "unsafe_path",
            "path": "bad\x1b[31mfile.md",
            "message": "bad\x1b[32mmsg"
        }]
    });
    let cli = Cli::try_parse_from(["hub", "lint"]).unwrap();
    let (rendered, code) = crate::interface::output::render_result(
        &cli,
        &cli.command,
        &data,
        crate::interface::output::Style::plain(false),
    );
    assert_eq!(code, 1);
    assert!(
        !rendered.contains('\x1b'),
        "raw escape leaked: {rendered:?}"
    );
}

#[test]
fn relative_project_root_reports_broken_link_not_escape() {
    let cwd = std::env::current_dir().unwrap();
    // No relative path connects two Windows drives, so stay on this one.
    let temp = if cfg!(windows) {
        TempDir::new_in(&cwd)
    } else {
        TempDir::new()
    }
    .unwrap();
    write(
        temp.path(),
        "AGENTS.md",
        "# Guide\n\n[missing](missing.md)\n",
    );
    let rel_temp = temp.path().strip_prefix(&cwd).map_or_else(
        |_| {
            // Build a relative path from cwd to temp via `..` components.
            let mut rel = PathBuf::new();
            for _ in cwd.components().skip(1) {
                rel.push("..");
            }
            for comp in temp.path().components().skip(1) {
                rel.push(comp.as_os_str());
            }
            rel
        },
        PathBuf::from,
    );

    let report = analyze(&rel_temp, &Options::default()).unwrap();
    assert!(
        report.findings.iter().any(|f| f.code == "broken_link"),
        "{:?}",
        report.findings
    );
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.code == "link_escapes_root"),
        "{:?}",
        report.findings
    );
}

#[test]
fn linked_workspace_lints_workspace_checkout_not_main() {
    let temp = TempDir::new().unwrap();
    let main_root = temp.path().join("main-repo");
    let workspace_checkout = temp.path().join("feature-ws");
    fs::create_dir_all(&main_root).unwrap();
    fs::create_dir_all(&workspace_checkout).unwrap();

    // Initialize minimal Hub state in `main-repo` and link `feature-ws` to it.
    let project_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let workspace_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    write(
        &main_root,
        ".hub/local/state/format.json",
        &format!("{{\"version\":17,\"project_id\":\"{project_id}\"}}\n"),
    );
    let main_canon = fs::canonicalize(&main_root).unwrap();
    let ws_canon = fs::canonicalize(&workspace_checkout).unwrap();
    let location = crate::workspaces::project::locate(&main_canon, true).unwrap();
    crate::workspaces::project::link(&ws_canon, &location, project_id, workspace_id).unwrap();

    // Main repo is clean; linked workspace has a broken link in its own AGENTS.md.
    write(&main_canon, "AGENTS.md", "# Main clean\n");
    write(
        &ws_canon,
        "AGENTS.md",
        "# Feature workspace\n\n[broken](missing-in-workspace.md)\n",
    );

    let cli = Cli {
        root: ws_canon.clone(),
        root_explicit: false,
        config: None,
        agent_config: None,
        json: true,
        command: Command::Lint(super::api::Args::default()),
    };
    let response = crate::envelope(&cli);
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(response["data"]["passed"], false, "{response}");
    assert_eq!(
        response["data"]["root"],
        canonic_agent_kit::lint::normalize_path(&ws_canon)
    );
    let findings = response["data"]["findings"].as_array().unwrap();
    assert!(
        findings.iter().any(|f| f["code"] == "broken_link"),
        "{findings:?}"
    );
}

#[test]
fn native_scan_prunes_gitignored_non_agent_dirs_while_keeping_gitignored_agent_assets() {
    let temp = TempDir::new().unwrap();
    // Both generated cache trees and generated agent files are gitignored.
    write(
        temp.path(),
        ".gitignore",
        "# Comments and blank lines are ignored\n\n\
         /packages/*/cache/\n\
         *.app/\n\
         /AGENTS.md\n\
         /packages/*/AGENTS.md\n\
         .agents/\n\
         .claude/\n\
         .codex/\n",
    );
    // Deep >12-level tree inside gitignored cache/ would trigger `scan_depth_limit` if not pruned.
    write(
        temp.path(),
        "packages/demo/cache/run-1/a/b/c/d/e/f/g/h/i/j/k/l/AGENTS.md",
        "# Ignored cache\n",
    );
    // Unanchored directory glob (`*.app/`) should also be pruned anywhere.
    write(
        temp.path(),
        "packages/app/Runtime.app/a/b/c/d/e/f/g/h/i/j/k/l/m/AGENTS.md",
        "# Ignored bundle\n",
    );
    // Nested `.gitignore` with negation keeps `keep/` while pruning `scratch/`.
    write(
        temp.path(),
        "packages/app/.gitignore",
        "/work/*\n!/work/keep/\n",
    );
    write(
        temp.path(),
        "packages/app/work/scratch/a/b/c/d/e/f/g/h/i/j/k/l/AGENTS.md",
        "# Ignored scratch\n",
    );
    write(temp.path(), "packages/app/work/keep/AGENTS.md", "# Kept\n");
    // Gitignored agent assets MUST still be discovered and linted.
    write(temp.path(), "AGENTS.md", "# Root\n");
    write(temp.path(), "packages/app/AGENTS.md", "# App\n");
    write(
        temp.path(),
        ".agents/rules/root.md",
        "---\ntrigger: always_on\n---\n\nRoot rule.\n",
    );
    write(
        temp.path(),
        ".claude/skills/helper/SKILL.md",
        "---\nname: helper\ndescription: Helper skill.\n---\n\nRun helper.\n",
    );

    let report = analyze(temp.path(), &Options::default()).unwrap();
    assert!(report.passed, "unexpected findings: {:?}", report.findings);
    assert!(!report.summary.truncated);
    assert!(
        !report.findings.iter().any(|f| f.code == "scan_depth_limit"),
        "{:?}",
        report.findings
    );
    // Root AGENTS.md + app AGENTS.md + kept AGENTS.md + .agents/rules/root.md + .claude skill = 5.
    assert_eq!(report.summary.files_scanned, 5);

    // Explicit `--path` must still lint inside a gitignored directory when requested directly.
    let explicit = analyze(
        temp.path(),
        &Options {
            paths: vec![PathBuf::from(
                "packages/demo/cache/run-1/a/b/c/d/e/f/g/h/i/j/k/l/AGENTS.md",
            )],
            ..Options::default()
        },
    )
    .unwrap();
    assert!(explicit.passed, "{:?}", explicit.findings);
    assert_eq!(explicit.summary.files_scanned, 1);
}

#[test]
fn native_scan_follows_gitignore_pattern_syntax() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path(),
        ".gitignore",
        "a/**/deep\n**/gen\n/logs/**\nmid/*/leaf\ncache-?\nrun[0-9]\nv[!1]\n\\#odd\nx.y\nspaced  \n",
    );
    let ignored = [
        "a/deep",
        "a/b/c/deep",
        "lib/gen",
        "logs/day",
        "mid/b/leaf",
        "cache-1",
        "nested/cache-2",
        "run3",
        "v2",
        "#odd",
        "x.y",
        "spaced",
    ];
    let kept = [
        "a/b/c",
        "cache-10",
        "logs",
        "mid/b/c/leaf",
        "nested/a/deep",
        "runx",
        "v1",
        "xzy",
    ];
    // Each file's broken link produces one finding, which shows that its directory was scanned.
    for dir in ignored.iter().chain(&kept) {
        write(
            temp.path(),
            &format!("{dir}/AGENTS.md"),
            "[gone](gone.md)\n",
        );
    }

    let report = analyze(temp.path(), &Options::default()).unwrap();
    let scanned: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.code == "broken_link")
        .map(|f| f.path.trim_end_matches("/AGENTS.md"))
        .collect();
    assert_eq!(scanned, kept);
}

#[test]
fn agy_rules_budget_counts_universal_globs_and_ancestor_chains_but_excludes_scoped_globs() {
    let temp = TempDir::new().unwrap();
    // Root: 16,000 bytes (~4,000 tokens), well within 20,000-token defaultRulesBudget.
    write(temp.path(), "AGENTS.md", &"r".repeat(16_000));

    // Package A: 4 universal-glob rules x 20,000 bytes = 80,000 bytes (~20,000 tokens) + root 4,000 = ~24,000 tokens.
    for i in 0..4 {
        write(
            temp.path(),
            &format!("packages/alpha/.agents/rules/u{i}.md"),
            &format!(
                "---\ntrigger: glob\nglobs: \"**/*\"\n---\n\n{}\n",
                "u".repeat(19_960)
            ),
        );
    }

    // Package B: 5 scoped-glob rules (`**/*.rs`) x 20,000 bytes — must NOT count toward always-on budget.
    for i in 0..5 {
        write(
            temp.path(),
            &format!("packages/beta/.agents/rules/scoped-{i}.md"),
            &format!(
                "---\ntrigger: glob\nglobs: \"**/*.rs\"\n---\n\n{}\n",
                "s".repeat(19_960)
            ),
        );
    }

    // Package C: oversized package AGENTS.md (40,000 bytes, capped to 24,000 bytes by AGY) + 3 universal
    // rules (3 x 20,000 = 60,000) + root (16,000) = 100,000 bytes (~25,000 tokens).
    write(temp.path(), "packages/gamma/AGENTS.md", &"g".repeat(40_000));
    for i in 0..3 {
        write(
            temp.path(),
            &format!("packages/gamma/.agents/rules/arr-{i}.md"),
            &format!(
                "---\ntrigger: glob\nglobs:\n  - \"src/**/*.ts\"\n  - \"./**/*\"\n---\n\n{}\n",
                "a".repeat(19_940)
            ),
        );
    }
    // Nested child under gamma with one tiny rule should not emit a redundant duplicate budget warning.
    write(
        temp.path(),
        "packages/gamma/sub/AGENTS.md",
        "# Small child\n",
    );

    let report = analyze(
        temp.path(),
        &Options {
            agents: vec!["agy".into()],
            ..Options::default()
        },
    )
    .unwrap();

    let budget_paths: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.code == "agy_rules_token_budget")
        .map(|f| f.path.as_str())
        .collect();
    assert!(budget_paths.contains(&"packages/alpha"), "{budget_paths:?}");
    assert!(budget_paths.contains(&"packages/gamma"), "{budget_paths:?}");
    assert!(!budget_paths.contains(&"."), "{budget_paths:?}");
    assert!(!budget_paths.contains(&"packages/beta"), "{budget_paths:?}");
    assert!(
        !budget_paths.contains(&"packages/gamma/sub"),
        "expected redundant child budget warning to be suppressed: {budget_paths:?}"
    );

    let alpha_finding = report
        .findings
        .iter()
        .find(|f| f.code == "agy_rules_token_budget" && f.path == "packages/alpha")
        .unwrap();
    assert!(
        alpha_finding.message.contains("universal-glob"),
        "{}",
        alpha_finding.message
    );

    // Explicit `--path packages/alpha/.agents/rules` also catches over-budget universal globs.
    write(
        temp.path(),
        "packages/alpha/.agents/rules/u4.md",
        &format!(
            "---\ntrigger: glob\nglobs: \"**\"\n---\n\n{}\n",
            "u".repeat(19_960)
        ),
    );
    let explicit = analyze(
        temp.path(),
        &Options {
            paths: vec![PathBuf::from("packages/alpha/.agents/rules")],
            agents: vec!["agy".into()],
            ..Options::default()
        },
    )
    .unwrap();
    assert!(
        explicit
            .findings
            .iter()
            .any(|f| f.code == "agy_rules_token_budget" && f.path == "packages/alpha"),
        "{:?}",
        explicit.findings
    );
}

#[test]
fn agy_budget_reports_substantial_descendant_and_excludes_explicit_guides_and_foreign_host_dirs() {
    let temp = TempDir::new().unwrap();
    // Root alone exceeds 20,000 tokens (84,000 bytes = 21,000 tokens across 4 always-on rules).
    for i in 0..4 {
        write(
            temp.path(),
            &format!(".agents/rules/root-{i}.md"),
            &format!("---\ntrigger: always_on\n---\n\n{}\n", "r".repeat(20_960)),
        );
    }
    // Substantial package child adds 19,000 tokens (below 20,000 standalone, but +19,000 >= 1,000 delta):
    // must STILL be reported rather than hidden behind the over-budget root.
    for i in 0..4 {
        write(
            temp.path(),
            &format!("packages/app/.agents/rules/app-{i}.md"),
            &format!(
                "---\nalwaysApply: false\nglobs: \"**/*.rs, **/*\"\n---\n\n{}\n",
                "a".repeat(18_950)
            ),
        );
    }
    // Tiny child adds < 1,000 tokens below the reported `packages/app` ancestor: suppressed.
    write(temp.path(), "packages/app/tiny/AGENTS.md", "# Tiny\n");
    // Foreign host directory `.codex/AGENTS.md` must not inflate AGY's budget.
    write(temp.path(), ".codex/AGENTS.md", &"c".repeat(20_000));

    let report = analyze(
        temp.path(),
        &Options {
            agents: vec!["agy".into()],
            ..Options::default()
        },
    )
    .unwrap();
    let budget_paths: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.code == "agy_rules_token_budget")
        .map(|f| f.path.as_str())
        .collect();
    assert!(budget_paths.contains(&"."), "{budget_paths:?}");
    assert!(budget_paths.contains(&"packages/app"), "{budget_paths:?}");
    assert!(
        !budget_paths.contains(&"packages/app/tiny"),
        "{budget_paths:?}"
    );
    assert!(!budget_paths.contains(&".codex"), "{budget_paths:?}");

    // Explicit `guides/` folder with multiple unrelated guides must not trigger AGY always-on budget.
    for i in 0..5 {
        write(
            temp.path(),
            &format!("sources/guides/topic-{i}.md"),
            &"g".repeat(20_000),
        );
    }
    let explicit_guides = analyze(
        temp.path(),
        &Options {
            paths: vec![PathBuf::from("sources")],
            agents: vec!["agy".into()],
            ..Options::default()
        },
    )
    .unwrap();
    assert!(
        !explicit_guides
            .findings
            .iter()
            .any(|f| f.code == "agy_rules_token_budget"),
        "{:?}",
        explicit_guides.findings
    );
}

#[test]
fn gitignore_handles_bom_lossy_bytes_and_skips_symlinked_gitignore() {
    let temp = TempDir::new().unwrap();
    // UTF-8 BOM + Latin-1 byte (0xE9) in comment + valid rule must still prune `ignored_dir/`.
    let mut raw = Vec::from("\u{feff}# caf".as_bytes());
    raw.push(0xe9);
    raw.extend_from_slice(b"\n/ignored_dir/\n");
    fs::write(temp.path().join(".gitignore"), raw).unwrap();
    write(
        temp.path(),
        "ignored_dir/a/b/c/d/e/f/g/h/i/j/k/l/m/AGENTS.md",
        "# Ignored\n",
    );
    write(temp.path(), "AGENTS.md", "# Root\n");

    #[cfg(unix)]
    {
        write(temp.path(), "real_ignore.txt", "/symlink_target/\n");
        fs::create_dir_all(temp.path().join("sub")).unwrap();
        std::os::unix::fs::symlink(
            temp.path().join("real_ignore.txt"),
            temp.path().join("sub/.gitignore"),
        )
        .unwrap();
        // Because Git does not follow symlinked `.gitignore`, `sub/symlink_target` is still scanned.
        write(temp.path(), "sub/symlink_target/AGENTS.md", "# Kept\n");
    }

    let report = analyze(temp.path(), &Options::default()).unwrap();
    assert!(report.passed, "unexpected findings: {:?}", report.findings);
    #[cfg(unix)]
    assert_eq!(report.summary.files_scanned, 2);
    #[cfg(not(unix))]
    assert_eq!(report.summary.files_scanned, 1);
}
