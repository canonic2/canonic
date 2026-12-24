//! Ordered file tool formatting and host admission.
#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    config::{Layer, Settings},
    policy::Source,
    tools::{
        Error,
        formatter::{Formatters, Project, Requirement},
    },
};
use std::{collections::BTreeMap, path::Path};

#[cfg(all(feature = "sessions", unix))]
#[path = "support/opencode.rs"]
mod support;

fn formatters(texts: &[&str]) -> Result<Formatters, Error> {
    let layers = texts
        .iter()
        .map(|s| Layer::parse(Source::Global, s).expect("valid layer"));
    Formatters::resolve(&Settings::resolve(layers).expect("valid settings"))
}

#[test]
fn language_server_settings_round_trip_without_enabling_formatters() -> Result<(), Error> {
    let text = r#"{"lsp":{"review":{"command":["example-lsp"],"extensions":[".rs"],"initialization":{"custom":true}}}}"#;
    let layer = Layer::parse(Source::Project(0), text).expect("language server settings");
    let original = layer.document()["lsp"].clone();
    let settings = Settings::resolve([layer]).expect("resolved settings");
    assert_eq!(settings.values()["lsp"], original);
    assert_eq!(
        names(&Formatters::resolve(&settings)?, "lib.rs"),
        Vec::<&str>::new()
    );
    Ok(())
}

fn names<'a>(catalog: &'a Formatters, file: &str) -> Vec<&'a str> {
    catalog
        .matching(Path::new(file))
        .map(|item| item.name.as_str())
        .collect()
}

#[test]
fn ordered_overrides_preserve_builtins_reset_and_match_final_case_sensitive_suffix()
-> Result<(), Error> {
    let entries = r#"{"formatter":{
        "z-first":{"command":["first","$FILE"],"extensions":[".md"]},
        "prettier":{"extensions":[".md"]},
        "biome":{"disabled":true},
        "compound":{"extensions":[".part.md"],"command":["other"]},
        "later":{"extensions":[".md"]},
        "a-next":{"extensions":[".md"],"command":["next"]}
    }}"#;
    for input in [vec![], vec![entries, r#"{"formatter":false}"#]] {
        assert_eq!(names(&formatters(&input)?, "a.md"), Vec::<&str>::new());
    }
    let merged = formatters(&[entries, r#"{"formatter":{}}"#])?;
    assert_eq!(
        names(&merged, "a.part.md"),
        ["prettier", "z-first", "a-next"]
    );
    assert_eq!(names(&merged, "a.MD"), Vec::<&str>::new());
    assert_eq!(names(&merged, "a.ts"), ["oxfmt"]);
    assert_eq!(names(&merged, "x.py"), ["ruff", "uv"]);
    assert_eq!(names(&merged, "x.rb"), ["rubocop", "standardrb"]);
    let reset = formatters(&[entries, r#"{"formatter":true}"#])?;
    assert_eq!(names(&reset, "a.part.md"), ["prettier", "biome"]);
    assert_eq!(names(&reset, "app.ts"), ["oxfmt", "prettier", "biome"]);
    Ok(())
}

#[test]
fn default_detection_requires_project_evidence_and_rejects_partial_manifests() -> Result<(), Error>
{
    let entries = formatters(&[r#"{"formatter":true}"#])?;
    let available = |project: &Project| {
        entries
            .matching(Path::new("a.ts"))
            .filter(|item| project.supports(item.requirement))
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>()
    };
    let mut project = Project::default();
    assert_eq!(available(&project), Vec::<&str>::new());
    assert!(
        project
            .manifest(r#"{"dependencies":{"oxfmt":"1"},"devDependencies":[]}"#)
            .is_err()
    );
    project.manifest(r#"{"devDependencies":{"prettier":"3","@biomejs/biome":"1"}}"#)?;
    assert_eq!(available(&project), ["prettier"]);
    project.files.insert("biome.jsonc".into());
    assert_eq!(available(&project), ["prettier", "biome"]);
    project.manifest(r#"{"require-dev":{"laravel/pint":"^1"}}"#)?;
    assert!(project.supports(Requirement::Package("laravel/pint")));
    Ok(())
}

#[test]
fn ancestor_discovery_uses_the_nearest_python_source_and_all_manifests() -> Result<(), Error> {
    let sources = [
        ("pyproject.toml", ""),
        ("package.json", r#"{"dependencies":{"oxfmt":"1"}}"#),
        ("composer.json", "{}"),
        ("pyproject.toml", "[tool.ruff]"),
        ("package.json", r#"{"devDependencies":{"prettier":"1"}}"#),
        ("composer.json", r#"{"require-dev":{"laravel/pint":"1"}}"#),
        ("biome.jsonc", ""),
    ];
    let facts = Project::from_ancestors(sources)?;
    assert!(!facts.supports(Requirement::Ruff));
    assert!(facts.supports(Requirement::Package("laravel/pint")));
    let builtins = formatters(&[r#"{"formatter":true}"#])?;
    let packages: Vec<_> = builtins
        .matching(Path::new("a.ts"))
        .filter(|entry| facts.supports(entry.requirement))
        .filter_map(|entry| entry.requirement.npm_package())
        .collect();
    assert_eq!(packages, ["oxfmt", "prettier", "@biomejs/biome"]);
    assert!(Requirement::Package("laravel/pint").npm_package().is_none());
    let configured = formatters(&[r#"{"formatter":{"biome":{"command":["own","$FILE"]}}}"#])?;
    let custom = configured
        .entries()
        .iter()
        .find(|entry| entry.name == "biome")
        .unwrap();
    assert!(custom.requirement.npm_package().is_none());
    let extra = sources.into_iter().chain([("requirements.txt", "ruff")]);
    assert!(Project::from_ancestors(extra)?.supports(Requirement::Ruff));
    assert!(Project::from_ancestors([("../ruff.toml", "")]).is_err());
    assert!(Project::from_ancestors(sources.into_iter().chain([("package.json", "{")])).is_err());
    let large = " ".repeat(1024 * 1024);
    let inputs = std::iter::repeat_n(("Pipfile", large.as_str()), 17);
    assert!(matches!(Project::from_ancestors(inputs), Err(Error::Limit)));
    Ok(())
}

#[test]
fn native_evidence_is_scoped_by_source_and_failed_probes_withdraw_support() -> Result<(), Error> {
    let mut project = Project::default();
    project.observe(
        "package.json",
        r#"{"devDependencies":{"oxfmt":"1"},"peerDependencies":{"prettier":"1"}}"#,
    )?;
    assert!(project.supports(Requirement::Package("oxfmt")));
    assert!(!project.supports(Requirement::Package("prettier")));
    project.observe("composer.json", r#"{"require":{"laravel/pint":"1"}}"#)?;
    assert!(project.supports(Requirement::Package("laravel/pint")));
    project.observe("biome.jsonc", "{}")?;
    assert!(project.supports(Requirement::Biome));
    assert!(!project.supports(Requirement::Ruff));
    project.observe("pyproject.toml", "[tool.ruff]")?;
    assert!(project.supports(Requirement::Ruff));
    assert!(project.observe("../package.json", "{}").is_err());
    assert_eq!(Requirement::Air.probe().unwrap(), ["--help"]);
    assert_eq!(Requirement::Uv.probe().unwrap(), ["format", "--help"]);
    project.record_probe(Requirement::Air, true, "helper\nR language formatter");
    assert!(!project.supports(Requirement::Air));
    project.record_probe(Requirement::Air, true, "A formatter for the R language");
    project.record_probe(Requirement::Uv, true, "");
    for kind in [Requirement::Air, Requirement::Uv] {
        assert!(project.supports(kind));
        project.record_probe(kind, false, "R language formatter");
        assert!(!project.supports(kind));
    }
    Ok(())
}

#[test]
fn registry_exposes_order_arguments_and_overridable_environment() -> Result<(), Error> {
    let catalog =
        formatters(&[r#"{"formatter":{"prettier":{"environment":{"BUN_BE_BUN":"0"}}}}"#])?;
    assert_eq!(catalog.entries().len(), 26);
    assert_eq!(names(&catalog, "header.h++"), ["clang-format"]);
    let entry = |name: &str| catalog.entries().iter().find(|e| e.name == name).unwrap();
    assert_eq!(entry("uv").argv, ["uv", "format", "--", "$FILE"]);
    assert_eq!(entry("oxfmt").argv, ["oxfmt", "$FILE"]);
    assert_eq!(entry("oxfmt").environment["BUN_BE_BUN"], "1");
    assert_eq!(entry("prettier").environment["BUN_BE_BUN"], "0");
    assert_eq!(entry("pint").argv, ["./vendor/bin/pint", "$FILE"]);
    Ok(())
}

#[test]
fn custom_commands_keep_each_argument_and_explicit_environment_private() -> Result<(), Error> {
    let entries = formatters(&[r#"{"formatter":{"rustfmt":{
        "command":["custom","--input=$FILE","$FILE","$OTHER","$FILE=$FILE"],
        "environment":{"MODE":"project"}}}}"#])?;
    let root = tempfile::tempdir().expect("project");
    let file = root.path().join("some $FILE.rs");
    let entry = entries.matching(&file).next().expect("override");
    let base = BTreeMap::from([
        ("MODE".into(), "parent".into()),
        ("BASE".into(), "ok".into()),
    ]);
    let command = entry.command(&root.path().join("formatter"), root.path(), &file, &base)?;
    assert_eq!(command.get_current_dir(), Some(root.path()));
    let args = command
        .get_args()
        .map(|s| s.to_str().expect("UTF-8"))
        .collect::<Vec<_>>();
    assert_eq!(
        args,
        [
            format!("--input={}", file.display()),
            file.display().to_string(),
            "$OTHER".into(),
            format!("{}=$FILE", file.display())
        ]
    );
    let env = command
        .get_envs()
        .map(|(k, v)| (k.to_str().expect("key"), v.and_then(|x| x.to_str())))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        env,
        BTreeMap::from([("BASE", Some("ok")), ("MODE", Some("project"))])
    );
    assert!(
        entry
            .command(Path::new("relative"), root.path(), &file, &base)
            .is_err()
    );
    for text in [
        r#"{"formatter":{"x":{"command":"one string"}}}"#,
        r#"{"formatter":{"x":{"command":["a"],"extensions":[".a"],"environment":{"KEY=":"bad"}}}}"#,
        r#"{"formatter":{"x":{"command":["a"],"extensions":["a"]}}}"#,
    ] {
        assert!(formatters(&[text]).is_err());
    }
    Ok(())
}

#[cfg(all(feature = "sessions", unix))]
#[test]
fn built_in_rustfmt_formats_a_published_file_with_the_selected_toolchain() {
    use canonic_agent_kit::opencode::tools::{edit::Change, formatter::Status};
    use std::{fs, process::Command};

    let location = Command::new("rustup")
        .args(["which", "rustfmt"])
        .output()
        .expect("resolve the project's rustfmt component");
    assert!(location.status.success());
    let output = String::from_utf8(location.stdout).unwrap();
    let program = Path::new(output.trim());
    assert!(program.is_absolute() && program.is_file());

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("rustfmt.toml"), "tab_spaces = 2\n").unwrap();
    let source = "fn example( ){let _x=1;}";
    let change = Change {
        path: root.join("input file.rs"),
        before: None,
        after: Some(source.into()),
        moved_from: None,
    };
    fs::write(&change.path, source).unwrap();
    let catalog = formatters(&[r#"{"formatter":true}"#]).unwrap();
    let report = support::runtime()
        .block_on(catalog.after_native(&change, support::limits(), |entry| {
            assert_eq!(entry.name, "rustfmt");
            entry
                .command(program, &root, &change.path, &BTreeMap::new())
                .map(Some)
        }))
        .unwrap();
    assert_eq!(report.attempts.len(), 1);
    assert_eq!(report.attempts[0].status, Status::Formatted);
    let expected = "fn example() {\n  let _x = 1;\n}\n";
    assert_eq!(report.content.as_deref(), Some(expected));
    assert_eq!(fs::read_to_string(&change.path).unwrap(), expected);
}

#[cfg(all(feature = "sessions", unix))]
#[test]
fn native_formatter_repairs_only_the_mark_after_success() {
    use canonic_agent_kit::opencode::tools::edit::Change;
    use serde_json::json;
    use std::fs;
    support::runtime().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let node = support::node(&root);
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-format.mjs");
        for (mode, text, expected) in [
            ("write", "\u{feff}acme", "\u{feff}ACME\n"),
            ("mark", "acme", "ACME\n"),
        ] {
            let config = json!({"formatter":{"example":{"extensions":[".acme"],
                "command":["node",script,mode,"$FILE"],"environment":{"ACME_MODE":"format"}}}});
            let entries = formatters(&[&config.to_string()]).unwrap();
            let path = root.join("example.acme");
            fs::write(&path, text).unwrap();
            let change = Change {
                path,
                before: None,
                after: Some(text.into()),
                moved_from: None,
            };
            let report = entries
                .after_native(&change, support::limits(), |entry| {
                    entry
                        .command(
                            Path::new(node.get_program()),
                            &root,
                            &change.path,
                            &BTreeMap::new(),
                        )
                        .map(Some)
                })
                .await
                .unwrap();
            assert_eq!(report.content.as_deref(), Some(expected));
            assert_eq!(fs::read_to_string(&change.path).unwrap(), expected);
        }
    });
}

#[cfg(all(feature = "sessions", unix))]
#[test]
fn published_files_run_until_success_and_changed_failures_stop_fallback() {
    use canonic_agent_kit::opencode::tools::{
        edit::{Limits, Proposal},
        formatter::Status,
        local,
    };
    use serde_json::json;
    use std::fs;
    support::runtime().block_on(async {
        let dir = tempfile::tempdir().expect("project");
        let root = dir.path().canonicalize().expect("canonical root");
        let node = support::node(&root);
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-format.mjs");
        let fixture = |mode: &str| json!({
            "extensions":[".acme"], "command":["node",script,mode,"$FILE"], "environment":{"ACME_MODE":"format"}
        });
        for mode in ["reject", "partial"] {
            let config = json!({"formatter":{"z":fixture(mode),"b":fixture("write"),"a":fixture("reject")}});
            let entries = formatters(&[&config.to_string()]).expect("formatters");
            let name = format!("{mode} example.acme");
            let batch = Proposal::Write {path:&name, content:" acme "}
                .plan(&root,None,Limits {input:1024,paths:1,total_bytes:1024,comparison_bytes:1024},|path| Ok(root.join(path)))
                .expect("write plan").preview(local::text).expect("create");
            batch.publish_file(true, |_| true).expect("publish");
            let change = &batch.changes()[0];
            let mut tried = Vec::new();
            let result = entries.after(change,support::limits(), |entry| {
                tried.push(entry.name.clone());
                entry.command(Path::new(node.get_program()),&root,&change.path,&BTreeMap::new()).map(Some)
            }).await;
            if mode == "partial" {
                assert!(matches!(result,Err(Error::Conflict)));
                assert_eq!(tried, ["z"]);
            } else {
                let report = result.expect("second command succeeded");
                assert_eq!(tried, ["z","b"]);
                assert_eq!(report.attempts.iter().map(|a|a.status).collect::<Vec<_>>(), [Status::Failed,Status::Formatted]);
                assert_eq!(report.content.as_deref(),Some("ACME\n"));
            }
            assert_eq!(fs::read_to_string(&change.path).expect("formatted"), "ACME\n");
            assert!(matches!(entries.after(change,support::limits(), |_| panic!("stale launch")).await,Err(Error::Conflict)));
        }
    });
}
