//! Writable-root resolution, profile text and recipe rules for the write guard.

use super::{declared_path, git_metadata, lenient, profile};
use crate::execution::process::model::{Sandbox, Writable};
use crate::features::configuration::Configuration;
use crate::features::configuration::model::{Sandbox as Declared, SandboxMode};
use crate::workspaces::model::Result;
use assert_fs::TempDir;
use serde_json::json;
use std::{collections::BTreeMap, fs, path::PathBuf};

#[test]
fn the_profile_denies_every_write_before_allowing_roots() {
    let sandbox = Sandbox {
        mode: SandboxMode::WriteGuard,
        writable: vec![
            Writable {
                path: PathBuf::from("/acme/checkout \"quoted\""),
                prefix: false,
            },
            Writable {
                path: PathBuf::from("/acme/home/.tool"),
                prefix: true,
            },
        ],
    };
    let text = profile(&sandbox);
    let deny = text.find("(deny file-write*)").unwrap();
    let allow = text.find("(allow file-write*").unwrap();
    assert!(text.starts_with("(version 1)\n(allow default)\n"));
    assert!(deny < allow, "later rules win, so the denial comes first");
    assert!(text.contains("(subpath \"/dev\")"));
    assert!(text.contains(r#"(subpath "/acme/checkout \"quoted\"")"#));
    assert!(text.contains(r#"(regex #"^/acme/home/\.tool")"#));
    assert!(text.contains("(allow process-exec (literal \"/bin/ps\") (with no-sandbox))"));
}

#[test]
fn declared_paths_expand_home_tokens_and_keep_a_partial_prefix_name() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let home_text = home.to_string_lossy().into_owned();
    let literal = |text: &str| -> Result<String> { Ok(text.to_owned()) };

    let prefix = declared_path("~/.claude*", Some(&home_text), &literal).unwrap();
    assert_eq!(prefix.path, home.join(".claude"));
    assert!(prefix.prefix);

    // Folders a tool creates later resolve through their deepest existing ancestor.
    let missing = declared_path("~/cache/acme/tool", Some(&home_text), &literal).unwrap();
    assert_eq!(missing.path, home.join("cache/acme/tool"));
    assert!(!missing.prefix);

    let token = |text: &str| Ok(text.replace("${hub.paths.cache}", &home_text));
    let expanded = declared_path("${hub.paths.cache}/acme", None, &token).unwrap();
    assert_eq!(expanded.path, home.join("acme"));

    let refused = declared_path("~/acme", None, &literal).unwrap_err();
    assert_eq!(refused.code, "sandbox_path");
    let relative = declared_path("acme", None, &literal).unwrap_err();
    assert_eq!(relative.code, "sandbox_path");
    let traversal = declared_path("/acme/../etc", None, &literal).unwrap_err();
    assert_eq!(traversal.code, "sandbox_path");
}

#[cfg(unix)]
#[test]
fn lenient_resolution_resolves_the_deepest_existing_ancestor_and_keeps_missing_names() {
    let temp = TempDir::new().unwrap();
    let real = temp.path().canonicalize().unwrap().join("real");
    fs::create_dir(&real).unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let resolved = lenient(&link.join("absent/child")).unwrap();
    assert_eq!(resolved, real.join("absent/child"));
}

#[cfg(target_os = "macos")]
#[test]
fn lenient_resolution_matches_the_canonical_form_seatbelt_checks() {
    // Seatbelt sees /private/tmp, not the /tmp symlink.
    let resolved = lenient(std::path::Path::new("/tmp/hub-absent/child")).unwrap();
    assert_eq!(resolved, PathBuf::from("/private/tmp/hub-absent/child"));
}

#[test]
fn linked_worktrees_may_write_objects_and_references_but_not_shared_hooks_or_config() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let common = root.join("repository/.git");
    let own = common.join("worktrees/feature");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("commondir"), "../..\n").unwrap();
    let checkout = root.join("feature");
    fs::create_dir(&checkout).unwrap();
    fs::write(
        checkout.join(".git"),
        "gitdir: ../repository/.git/worktrees/feature\n",
    )
    .unwrap();
    let found = git_metadata(&checkout, &[]);
    let rule = |path: PathBuf, prefix: bool| Writable { path, prefix };
    assert_eq!(
        found,
        [
            rule(own, false),
            rule(common.join("objects"), false),
            rule(common.join("refs"), false),
            rule(common.join("logs"), false),
            rule(common.join("packed-refs"), true),
        ]
    );
    assert!(
        !found
            .iter()
            .any(|w| w.path == common || w.path.ends_with("hooks"))
    );

    // A checkout with its own .git directory needs nothing beyond itself.
    let plain = root.join("plain");
    fs::create_dir_all(plain.join(".git")).unwrap();
    assert_eq!(git_metadata(&plain, &[]), []);
    // Combined providers supply public navigation entries, regardless of layout.
    assert_eq!(git_metadata(&plain, &[checkout]), found);
}

#[test]
fn entries_add_paths_to_the_recipe_sandbox_or_bring_their_own() {
    let parse =
        |value: serde_json::Value| Configuration::parse(&value.to_string(), None, &BTreeMap::new());
    let base = json!({"mode":"write_guard","writable":["~/.cache"]});
    let config = parse(json!({"version":2,"sandbox":base,
        "commands":{"agent":{"command":["agent"],"sandbox":{"mode":"write_guard","writable":["~/.agent*"]}},
                    "plain":{"command":["plain"]}}}))
    .unwrap();
    let recipe = &config.recipe;
    let agent = recipe
        .sandbox_for(recipe.commands["agent"].sandbox.as_ref())
        .unwrap();
    assert_eq!(agent.writable, ["~/.cache", "~/.agent*"]);
    assert_eq!(
        recipe.sandbox_for(recipe.commands["plain"].sandbox.as_ref()),
        recipe.sandbox
    );
    let own = Declared {
        mode: SandboxMode::WriteGuard,
        writable: Vec::new(),
    };
    let mut unconfined = crate::features::configuration::model::Recipe::clone(recipe);
    unconfined.sandbox = None;
    assert_eq!(unconfined.sandbox_for(None), None);
    assert_eq!(unconfined.sandbox_for(Some(&own)), Some(own));
}

#[test]
fn recipes_refuse_relative_patterned_and_compose_sandboxes() {
    let parse = |sandbox: serde_json::Value| {
        Configuration::parse(
            &json!({"version":2,"sandbox":sandbox}).to_string(),
            None,
            &BTreeMap::new(),
        )
    };
    for accepted in [
        json!({"mode":"write_guard"}),
        json!({"mode":"write_guard","writable":["/acme","~/.acme*","${hub.checkout}/out","${hub.paths.cache}"]}),
    ] {
        assert!(parse(accepted.clone()).is_ok(), "{accepted}");
    }
    for refused in [
        json!({"mode":"strict"}),
        json!({"mode":"write_guard","writable":["relative"]}),
        json!({"mode":"write_guard","writable":["/acme/*/tool"]}),
        json!({"mode":"write_guard","writable":["/acme/../etc"]}),
        json!({"mode":"write_guard","writable":["${hub.ports.WEB}/x"]}),
        json!({"mode":"write_guard","writable":["/acme/${hub.checkout}"]}),
    ] {
        assert!(parse(refused.clone()).is_err(), "{refused}");
    }
    let compose = Configuration::parse(
        &json!({"version":2,"services":{"db":{"kind":"compose","files":["compose.yaml"],
            "sandbox":{"mode":"write_guard"}}}})
        .to_string(),
        None,
        &BTreeMap::new(),
    );
    assert!(compose.is_err());
}
