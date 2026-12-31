//! Verified session-owned temporary root path predicates and `accept: verified_session_temp`.
use super::NoPatterns;
use crate::{
    configuration::{AccessPaths, Candidate, Evaluator},
    location::{Observer, WorkingFiles},
    policy::{
        Decision, Scope,
        resolution::normalized::{Context, Input},
        rules::resources::{ArgumentPathOptions, Resources},
    },
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Fixture {
    _temp: assert_fs::TempDir,
    project: PathBuf,
    agent_home: PathBuf,
    session_temp: PathBuf,
    shared_tmp: PathBuf,
    extra_write: PathBuf,
    read_only: PathBuf,
    project_cfg: PathBuf,
    project_shield: PathBuf,
    session_cfg: PathBuf,
    session_shield: PathBuf,
    session_grouped_shield: PathBuf,
    session_nested_protected: PathBuf,
    sibling_cfg: PathBuf,
    shared_cfg: PathBuf,
    extra_write_cfg: PathBuf,
    read_only_cfg: PathBuf,
    skill_cfg: PathBuf,
    unapproved_cfg: PathBuf,
    agent_settings: PathBuf,
    #[cfg(unix)]
    escape_shared: PathBuf,
    #[cfg(unix)]
    escape_settings: PathBuf,
    access: AccessPaths,
    live_scope: WorkingFiles,
    preview_scope: WorkingFiles,
}

impl Fixture {
    #[expect(
        clippy::too_many_lines,
        clippy::unwrap_used,
        reason = "fixture setup fails the calling test"
    )]
    fn new() -> Self {
        let temp = assert_fs::TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let project = base.join("project");
        let agent_home = base.join("agent-home");
        let session_temp = agent_home.join("brain/session-1/scratch");
        let sibling_session = agent_home.join("brain/session-2/scratch");
        let shared_tmp = base.join("shared-tmp");
        let extra_write = base.join("extra-write");
        let read_only = base.join("read-only");
        let skills = agent_home.join("skills");
        let unapproved = base.join("unapproved");

        for dir in [
            project.join(".shield"),
            session_temp.join(".shield"),
            session_temp.join(".config/shield"),
            session_temp.join("nested-protected"),
            sibling_session.clone(),
            shared_tmp.clone(),
            extra_write.clone(),
            read_only.clone(),
            skills.clone(),
            unapproved.clone(),
        ] {
            fs::create_dir_all(&dir).unwrap();
        }

        let project_cfg = project.join("vitest.config.mjs");
        let project_shield = project.join(".shield/rules.yml");
        let session_cfg = session_temp.join("vitest.config.mjs");
        let session_shield = session_temp.join(".shield/rules.yml");
        let session_grouped_shield = session_temp.join(".config/shield/rules.yml");
        let session_nested_protected = session_temp.join("nested-protected/secret.mjs");
        let sibling_cfg = sibling_session.join("vitest.config.mjs");
        let shared_cfg = shared_tmp.join("vitest.config.mjs");
        let extra_write_cfg = extra_write.join("vitest.config.mjs");
        let read_only_cfg = read_only.join("vitest.config.mjs");
        let skill_cfg = skills.join("vitest.config.mjs");
        let unapproved_cfg = unapproved.join("vitest.config.mjs");
        let agent_settings = agent_home.join("settings.json");

        for file in [
            &project_cfg,
            &project_shield,
            &session_cfg,
            &session_shield,
            &session_grouped_shield,
            &session_nested_protected,
            &sibling_cfg,
            &shared_cfg,
            &extra_write_cfg,
            &read_only_cfg,
            &skill_cfg,
            &unapproved_cfg,
            &agent_settings,
        ] {
            fs::write(file, "export default {};\n").unwrap();
        }

        #[cfg(unix)]
        let (escape_shared, escape_settings) = {
            let escape_shared = session_temp.join("escape-shared.mjs");
            let escape_settings = session_temp.join("escape-settings.mjs");
            std::os::unix::fs::symlink(&shared_cfg, &escape_shared).unwrap();
            std::os::unix::fs::symlink(&agent_settings, &escape_settings).unwrap();
            (escape_shared, escape_settings)
        };

        let access = AccessPaths {
            read: vec![read_only.to_str().unwrap().to_owned()],
            write: vec![extra_write.to_str().unwrap().to_owned()],
            deny_read: vec![],
            deny_write: vec![],
        };
        let live_scope = WorkingFiles {
            read: vec![agent_home.join("brain/session-1")],
            write: vec![shared_tmp.clone()],
            skills: vec![skills],
            session_temp: vec![session_temp.clone()],
            protected: vec![agent_home.clone(), session_temp.join("nested-protected")],
            ..Default::default()
        };
        let preview_scope = WorkingFiles {
            write: vec![shared_tmp.clone()],
            protected: vec![agent_home.clone()],
            ..Default::default()
        };

        Self {
            _temp: temp,
            project,
            agent_home,
            session_temp,
            shared_tmp,
            extra_write,
            read_only,
            project_cfg,
            project_shield,
            session_cfg,
            session_shield,
            session_grouped_shield,
            session_nested_protected,
            sibling_cfg,
            shared_cfg,
            extra_write_cfg,
            read_only_cfg,
            skill_cfg,
            unapproved_cfg,
            agent_settings,
            #[cfg(unix)]
            escape_shared,
            #[cfg(unix)]
            escape_settings,
            access,
            live_scope,
            preview_scope,
        }
    }

    #[expect(clippy::unwrap_used, reason = "test paths are UTF-8")]
    fn observer(&self, input: &Input, scope: Option<&WorkingFiles>) -> Observer {
        let project = self.project.to_str().unwrap();
        Observer::new(input, project, project, None)
            .with_access_paths(&self.access)
            .with_working_files(scope)
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper asserts valid UTF-8 and no evaluation error"
)]
fn check(
    observer: &Observer,
    path: &Path,
    predicate: &Value,
    options: ArgumentPathOptions,
) -> Option<&'static str> {
    observer
        .argument_path(path.to_str().unwrap(), predicate, options, &NoPatterns)
        .unwrap()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies session_temp root across positive, negative, symlink, and protected cases"
)]
fn session_temp_root_matches_verified_session_scope_and_rejects_other_roots() {
    let fixture = Fixture::new();
    let input = Input::Argv {
        executable: "yarn".into(),
        arguments: vec!["test".into()],
        original_input: json!({}),
    };
    let file_opts = ArgumentPathOptions {
        existing_file: true,
        ..Default::default()
    };
    let within = json!({"within":{"root":"session_temp"}});
    let outside = json!({"outside":{"root":"session_temp"}});
    let exact = json!({"exact":{"root":"session_temp","path":"vitest.config.mjs"}});
    let reaches = json!({"reaches":{"root":"session_temp"}});

    let live = fixture.observer(&input, Some(&fixture.live_scope));
    assert_eq!(check(&live, &fixture.session_cfg, &within, file_opts), None);
    assert_eq!(check(&live, &fixture.session_cfg, &exact, file_opts), None);
    assert_eq!(
        check(&live, &fixture.session_cfg, &outside, file_opts),
        Some("location_outside")
    );
    assert_eq!(
        check(
            &live,
            &fixture.agent_home.join("brain/session-1"),
            &reaches,
            ArgumentPathOptions {
                recursive: true,
                ..Default::default()
            }
        ),
        None
    );

    for rejected in [
        &fixture.project_cfg,
        &fixture.shared_cfg,
        &fixture.extra_write_cfg,
        &fixture.read_only_cfg,
        &fixture.skill_cfg,
        &fixture.sibling_cfg,
        &fixture.unapproved_cfg,
        &fixture.agent_settings,
    ] {
        assert_eq!(
            check(&live, rejected, &within, file_opts),
            Some("location_outside"),
            "{rejected:?}"
        );
    }

    for protected in [
        &fixture.session_shield,
        &fixture.session_grouped_shield,
        &fixture.session_nested_protected,
    ] {
        assert_eq!(
            check(&live, protected, &within, file_opts),
            Some("location_excluded"),
            "{protected:?}"
        );
        assert_eq!(
            check(&live, protected, &outside, file_opts),
            None,
            "{protected:?}"
        );
    }
    // A recursive selection over a session_temp folder holding `.shield` or
    // `<scratch>/.config` holding `<scratch>/.config/shield` is excluded.
    for dir in [&fixture.session_temp, &fixture.session_temp.join(".config")] {
        assert_eq!(
            check(
                &live,
                dir,
                &within,
                ArgumentPathOptions {
                    recursive: true,
                    ..Default::default()
                }
            ),
            Some("location_excluded"),
            "{dir:?}"
        );
    }

    // Default bundle symlinks (`.shield -> policy` and `.config/shield -> policy`)
    // stay excluded under both bundle spelling and resolved physical spelling.
    #[cfg(unix)]
    for bundle in [".shield", ".config/shield"] {
        let alias_root = fixture.agent_home.join(format!(
            "brain/session-1/alias-{}",
            bundle.replace(['.', '/'], "-")
        ));
        let policy_dir = alias_root.join("policy");
        let policy_file = policy_dir.join("rules.yml");
        fs::create_dir_all(&policy_dir).unwrap();
        fs::write(&policy_file, "rules: []\n").unwrap();
        let link = alias_root.join(bundle);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&policy_dir, &link).unwrap();
        let alias_scope = WorkingFiles {
            session_temp: vec![alias_root.clone()],
            ..fixture.live_scope.clone()
        };
        let obs = fixture.observer(&input, Some(&alias_scope));
        for target in [link.join("rules.yml"), policy_file] {
            assert_eq!(
                check(&obs, &target, &within, file_opts),
                Some("location_excluded"),
                "{bundle}: {target:?}"
            );
            assert_eq!(
                check(
                    &obs,
                    &target,
                    &json!({"within":{"root":"project"}}),
                    ArgumentPathOptions {
                        existing_file: true,
                        accept_session_temp: true,
                        ..Default::default()
                    }
                ),
                Some("location_excluded"),
                "{bundle} accept: {target:?}"
            );
        }
    }

    #[cfg(unix)]
    for escaped in [&fixture.escape_shared, &fixture.escape_settings] {
        assert_eq!(
            check(&live, escaped, &within, file_opts),
            Some("location_outside"),
            "{escaped:?}"
        );
    }

    // Absent or empty session-temp observations fail cleanly with unavailable evidence.
    for scope in [None, Some(&fixture.preview_scope)] {
        let obs = fixture.observer(&input, scope);
        assert_eq!(
            check(&obs, &fixture.shared_cfg, &within, file_opts),
            Some("evidence_unavailable")
        );
        assert_eq!(
            check(&obs, &fixture.shared_cfg, &outside, file_opts),
            Some("evidence_unavailable")
        );
    }

    // A not-yet-created session_temp root is valid for non-existing-file path checks.
    let creatable = fixture.agent_home.join("brain/session-1/not-yet-created");
    let creatable_scope = WorkingFiles {
        session_temp: vec![creatable.clone()],
        ..fixture.live_scope.clone()
    };
    let creatable_obs = fixture.observer(&input, Some(&creatable_scope));
    assert_eq!(
        check(
            &creatable_obs,
            &creatable.join("future.mjs"),
            &within,
            ArgumentPathOptions::default()
        ),
        None
    );

    // Existing `root: project` and `root: write` behavior is unchanged.
    let within_project = json!({"within":{"root":"project"}});
    let within_write = json!({"within":{"root":"write"}});
    assert_eq!(
        check(&live, &fixture.session_cfg, &within_project, file_opts),
        Some("location_outside")
    );
    assert_eq!(
        check(&live, &fixture.session_cfg, &within_write, file_opts),
        None
    );
    assert_eq!(
        check(&live, &fixture.shared_cfg, &within_write, file_opts),
        None
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies accept: verified_session_temp across pack preconditions and sibling/protected cases"
)]
fn accept_verified_session_temp_in_pack_precondition_enforces_session_boundary() {
    let fixture = Fixture::new();
    let project_str = fixture.project.to_str().unwrap();
    let pack = json!({
        "schema_version": 2,
        "kind": "pack",
        "id": "acme/node",
        "version": "1.0.0",
        "description": "Acme node pack",
        "license": "MIT",
        "maintainers": ["Acme"],
        "engines": {"shield": "*"},
        "capabilities": [
            "structured-rules-v1",
            "argument-rules-v1",
            "argument-paths-v1",
            "argument-path-file-kind-v1",
            "location-v1",
            "preconditions-v1",
            "session-temp-root-v1",
            "glob-v1"
        ],
        "preconditions": [{
            "id": "code-paths",
            "conditions": {
                "domain": "argv",
                "executable": "yarn",
                "arguments": {
                    "kind": "options",
                    "prefix": ["test"],
                    "flags": [],
                    "values": ["--config"],
                    "require_all": ["--config"],
                    "operands": true
                }
            },
            "requires_any": [{
                "argument_paths": {
                    "grammar": {
                        "kind": "options",
                        "prefix": ["test"],
                        "flags": [],
                        "values": ["--config"],
                        "operands": true
                    },
                    "options": {
                        "--config": {
                            "path": {
                                "within": {"root": "project"},
                                "exclude": [{"root": "project", "path": ".shield"}],
                                "match": {"glob": "*.mjs"}
                            },
                            "kind": "file",
                            "accept": "verified_session_temp"
                        }
                    }
                }
            }],
            "on_unmet": {"decision": "ask", "message": "Config file must be in the project or a verified session temporary folder."}
        }],
        "rules": [{
            "id": "yarn-test",
            "decision": "allow",
            "conditions": {
                "domain": "argv",
                "executable": "yarn",
                "arguments": {
                    "kind": "options",
                    "prefix": ["test"],
                    "flags": [],
                    "values": ["--config"],
                    "operands": true
                }
            }
        }]
    });
    let config = format!(
        "schema_version: 2\npacks:\n  - id: acme/node\n    version: 1.0.0\n    path: cache/node.yml\naccess_paths:\n  read:\n    - {}\n  write:\n    - {}\n",
        fixture.read_only.display(),
        fixture.extra_write.display()
    );
    let captured = Candidate::from_yaml(&config)
        .unwrap()
        .capture(&[pack.to_string()], None)
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, captured)]).unwrap();

    let eval = |config_path: &Path, scope: Option<&WorkingFiles>| {
        let input = Input::Argv {
            executable: "yarn".into(),
            arguments: vec![
                "test".into(),
                "--config".into(),
                config_path.to_string_lossy().into_owned(),
            ],
            original_input: json!({}),
        };
        let ctx = Context {
            cwd: project_str.into(),
            environment: None,
            working_files: scope.cloned(),
        };
        evaluator
            .evaluate_normalized_report(
                &input,
                &ctx,
                project_str,
                None,
                "2026-01-01T00:00:00Z",
                &|| Ok(()),
            )
            .unwrap()
            .decision
    };

    assert_eq!(
        eval(&fixture.project_cfg, Some(&fixture.live_scope)),
        Decision::Allow
    );
    assert_eq!(
        eval(&fixture.project_cfg, Some(&fixture.preview_scope)),
        Decision::Allow
    );
    assert_eq!(eval(&fixture.project_cfg, None), Decision::Allow);
    assert_eq!(
        eval(&fixture.session_cfg, Some(&fixture.live_scope)),
        Decision::Allow
    );

    for rejected in [
        &fixture.shared_cfg,
        &fixture.extra_write_cfg,
        &fixture.read_only_cfg,
        &fixture.skill_cfg,
        &fixture.sibling_cfg,
        &fixture.unapproved_cfg,
        &fixture.agent_settings,
        &fixture.project_shield,
        &fixture.session_shield,
        &fixture.session_grouped_shield,
        &fixture.session_nested_protected,
    ] {
        assert_eq!(
            eval(rejected, Some(&fixture.live_scope)),
            Decision::Ask,
            "live: {rejected:?}"
        );
    }

    #[cfg(unix)]
    for escaped in [&fixture.escape_shared, &fixture.escape_settings] {
        assert_eq!(
            eval(escaped, Some(&fixture.live_scope)),
            Decision::Ask,
            "symlink escape: {escaped:?}"
        );
    }

    for scope in [None, Some(&fixture.preview_scope)] {
        assert_eq!(eval(&fixture.session_cfg, scope), Decision::Ask);
        assert_eq!(eval(&fixture.shared_cfg, scope), Decision::Ask);
        assert_eq!(eval(&fixture.extra_write_cfg, scope), Decision::Ask);
    }

    // Any tampered/symlinked root in the session_temp union fails closed.
    #[cfg(unix)]
    {
        let swapped = fixture.agent_home.join("brain/session-1/swapped");
        std::os::unix::fs::symlink(&fixture.shared_tmp, &swapped).unwrap();
        let tampered_scope = WorkingFiles {
            session_temp: vec![fixture.session_temp.clone(), swapped.clone()],
            ..fixture.live_scope.clone()
        };
        assert_eq!(
            eval(&fixture.session_cfg, Some(&tampered_scope)),
            Decision::Ask
        );
        assert_eq!(
            eval(&swapped.join("vitest.config.mjs"), Some(&tampered_scope)),
            Decision::Ask
        );
    }
}
