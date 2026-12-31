//! CLI discovery, explicit selections and project root detection.
use super::*;

#[cfg(unix)]
#[test]
fn discovery_defaults_follow_catalog_scope_and_explicit_intent() {
    use std::os::unix::fs::PermissionsExt;

    let (temp, context) = fixture();
    let bin = temp.path().join("cli");
    fs::create_dir(&bin).unwrap();
    for (_, names) in agents::catalog() {
        for name in names {
            let path = bin.join(name);
            // Valid executable metadata; discovery must never try to run it.
            fs::write(&path, "not a runnable program").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    // Editor launchers and ambiguous names cannot establish agent identity.
    for name in [
        "code", "cursor", "kilo", "kiro", "windsurf", "copilot", "goose",
    ] {
        let path = bin.join(name);
        fs::write(&path, "not a runnable program").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let paths = vec![temp.path().join("missing"), bin];
    for scope in [Scope::Project, Scope::User] {
        let mut selected = Options {
            scope,
            ..Options::default()
        };
        let expected: Vec<_> = agents::SURFACES
            .iter()
            .filter(|surface| {
                surface.auto_discoverable(scope)
                    && agents::destination(&context, surface.id, scope).is_ok()
            })
            .map(|surface| surface.id.to_owned())
            .collect();
        let detected = detection::defaults_on_path(&context, &selected, &paths);
        assert_eq!(detected, expected);
        for id in ["claude", "codex", "agy", "kimi", "qwen"] {
            assert!(
                detected.iter().any(|agent| agent == id),
                "{id} in {scope:?}"
            );
        }
        assert_eq!(
            detected.iter().any(|agent| agent == "augment-cli"),
            scope == Scope::User,
            "augment-cli auto-discovers only in user scope"
        );
        for id in [
            "copilot-vscode",
            "cursor",
            "kilo",
            "kiro",
            "opencode",
            "windsurf",
            "cline",
            "augment",
            "copilot-cli",
            "goose",
        ] {
            assert!(
                !detected.iter().any(|agent| agent == id),
                "{id} should not auto-discover in {scope:?}"
            );
        }
        selected.remove = true;
        assert_eq!(
            detection::defaults_on_path(&context, &selected, &paths),
            Vec::<String>::new()
        );
        selected.agents = vec!["cursor".into()];
        assert_eq!(
            detection::defaults_on_path(&context, &selected, &paths),
            ["cursor"]
        );
        selected.remove = false;
        assert_eq!(
            detection::defaults_on_path(&context, &selected, &paths),
            ["cursor"]
        );
    }
    assert_eq!(
        detection::defaults_on_path(&context, &Options::default(), &[]),
        Vec::<String>::new()
    );
}

#[cfg(unix)]
#[test]
fn discovery_ignores_bad_candidates_and_follows_executable_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (temp, context) = fixture();
    let bin = temp.path().join("cli");
    fs::create_dir(&bin).unwrap();
    let claude = bin.join("claude");
    fs::write(&claude, "fixture").unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o644)).unwrap();
    fs::create_dir(bin.join("codex")).unwrap();
    symlink(bin.join("missing"), bin.join("kimi")).unwrap();
    let paths = vec![bin.clone()];
    let selected = Options::default();
    assert_eq!(
        detection::defaults_on_path(&context, &selected, &paths),
        Vec::<String>::new()
    );

    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&claude, bin.join("qwen")).unwrap();
    assert_eq!(
        detection::defaults_on_path(&context, &selected, &paths),
        ["claude", "qwen"]
    );
    // An ambiguous CLI remains unselected, even at its supported user scope.
    symlink(&claude, bin.join("goose")).unwrap();
    symlink(&claude, bin.join("copilot")).unwrap();
    assert_eq!(
        detection::defaults_on_path(&context, &selected, &paths),
        ["claude", "qwen"]
    );
    // Existing executables reached via relative PATH entries are not defaults.
    let upward: std::path::PathBuf = std::env::current_dir()
        .unwrap()
        .ancestors()
        .skip(1)
        .map(|_| "..")
        .collect();
    let relative = upward.join(bin.canonicalize().unwrap().strip_prefix("/").unwrap());
    let relative_paths = vec![std::path::PathBuf::new(), ".".into(), relative];
    let user = Options {
        scope: Scope::User,
        ..Options::default()
    };
    assert_eq!(
        detection::defaults_on_path(&context, &user, &relative_paths),
        Vec::<String>::new()
    );
    assert_eq!(
        detection::defaults_on_path(&context, &user, &paths),
        ["claude", "qwen"]
    );
    let explicit = Options {
        agents: vec!["goose".into(), "copilot-cli".into()],
        ..user
    };
    assert_eq!(
        detection::defaults_on_path(&context, &explicit, &paths),
        ["goose", "copilot-cli"]
    );
}

#[test]
fn nested_project_resolution_stops_at_the_closest_checkout() {
    let (_temp, context) = fixture();
    fs::write(context.root.join("gate.yml"), "").unwrap();
    let nested = context.root.join("nested/project/deep");
    fs::create_dir_all(&nested).unwrap();
    assert_eq!(project_root(&nested).unwrap(), context.root);
    fs::write(
        context.root.join("nested/project/.git"),
        "gitdir: elsewhere",
    )
    .unwrap();
    assert_eq!(
        project_root(&nested).unwrap(),
        context.root.join("nested/project")
    );
}

#[test]
fn gate_repository_metadata_resolves_to_its_workspace_but_tasks_stay_boundaries() {
    let (_temp, context) = fixture();
    fs::write(context.root.join("gate.yml"), "").unwrap();
    let metadata = context.root.join(".gate/repos/a/.git/hooks");
    fs::create_dir_all(&metadata).unwrap();
    assert_eq!(project_root(&metadata).unwrap(), context.root);
    assert_eq!(
        project_root(&context.root.join(".gate/repos/a")).unwrap(),
        context.root
    );
    let task = context.root.join(".gate/tasks/acme");
    fs::create_dir_all(task.join("src")).unwrap();
    fs::write(task.join(".git"), "gitdir: elsewhere").unwrap();
    assert_eq!(project_root(&task.join("src")).unwrap(), task);
}
