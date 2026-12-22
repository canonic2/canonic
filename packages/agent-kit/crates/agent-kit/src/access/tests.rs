use super::*;

fn roots(names: &[&str]) -> Roots {
    names.iter().map(|s| (*s).to_owned()).collect()
}

fn dest(agent: &str) -> &'static Destination {
    destination(agent).expect("a supported agent")
}

#[test]
fn a_list_merge_owns_only_what_it_adds_and_withdraws_one_occurrence() {
    let claude = dest("claude");
    let source = r#"{
  "permissions": {
    "allow": ["Bash(ls)"],
    "additionalDirectories": ["/acme/user", "/acme/shared"]
  },
  "theme": "dark"
}
"#;
    let selected = roots(&["/acme/shared", "/acme/feature"]);
    let added = merge(claude, Some(source), &Roots::new(), &selected).unwrap();
    // A matching entry already present stays the user's.
    assert_eq!(added.owned, roots(&["/acme/feature"]));
    assert!(added.changed);
    let after = added.source.unwrap();
    assert_eq!(
        present(claude, Some(&after)).unwrap(),
        ["/acme/user", "/acme/shared", "/acme/feature"]
    );
    assert!(after.contains("\"theme\": \"dark\"") && after.contains("Bash(ls)"));

    // Repeating the merge is a no-op.
    let again = merge(claude, Some(&after), &added.owned, &selected).unwrap();
    assert!(!again.changed);
    assert_eq!(again.owned, added.owned);

    // Another writer duplicates the owned root; withdrawal removes only ours.
    let duplicated = after.replace("\"/acme/user\"", "\"/acme/feature\", \"/acme/user\"");
    let withdrawn = merge(claude, Some(&duplicated), &added.owned, &Roots::new()).unwrap();
    assert!(withdrawn.owned.is_empty());
    assert_eq!(
        present(claude, withdrawn.source.as_deref()).unwrap(),
        ["/acme/feature", "/acme/user", "/acme/shared"]
    );
}

#[test]
fn a_withdrawal_that_empties_the_member_removes_it_and_an_empty_one_stays() {
    // Withdrawing the last owned root removes the member, not the table's
    // other settings.
    let claude = dest("claude");
    let source = "{\"permissions\": {\"allow\": [\"Bash(ls)\"], \"additionalDirectories\": [\"/acme/feature\"]}}\n";
    let withdrawn = merge(
        claude,
        Some(source),
        &roots(&["/acme/feature"]),
        &Roots::new(),
    )
    .unwrap();
    let after = withdrawn.source.unwrap();
    assert!(!after.contains("additionalDirectories"), "{after}");
    assert!(after.contains("Bash(ls)"));

    let codex = dest("codex");
    let source = "model = \"o4\"\n\n[sandbox_workspace_write]\nnetwork_access = false\nwritable_roots = [\"/acme/feature\"]\n";
    let withdrawn = merge(
        codex,
        Some(source),
        &roots(&["/acme/feature"]),
        &Roots::new(),
    )
    .unwrap();
    let after = withdrawn.source.unwrap();
    assert!(!after.contains("writable_roots"), "{after}");
    assert!(after.contains("network_access = false") && after.contains("model = \"o4\""));

    let opencode = dest("opencode");
    let source = "{\"permission\": {\"edit\": \"allow\", \"external_directory\": {\"/acme/feature/**\": \"allow\"}}}\n";
    let withdrawn = merge(
        opencode,
        Some(source),
        &roots(&["/acme/feature"]),
        &Roots::new(),
    )
    .unwrap();
    let after = withdrawn.source.unwrap();
    assert!(!after.contains("external_directory"), "{after}");
    assert!(after.contains("\"edit\""));

    // A table the withdrawal emptied goes too; the rest of the file stays.
    let source = "{\n  \"permissions\": {\n    \"additionalDirectories\": [\"/acme/feature\"]\n  },\n  \"theme\": \"dark\"\n}\n";
    let after = merge(
        claude,
        Some(source),
        &roots(&["/acme/feature"]),
        &Roots::new(),
    )
    .unwrap()
    .source
    .unwrap();
    assert!(!after.contains("permissions"), "{after}");
    assert_eq!(
        crate::document::parse_json_value(&after, true).unwrap(),
        serde_json::json!({"theme": "dark"})
    );
    let source =
        "model = \"o4\"\n\n[sandbox_workspace_write]\nwritable_roots = [\"/acme/feature\"]\n";
    let after = merge(
        codex,
        Some(source),
        &roots(&["/acme/feature"]),
        &Roots::new(),
    )
    .unwrap()
    .source
    .unwrap();
    assert!(!after.contains("sandbox_workspace_write"), "{after}");
    assert!(after.contains("model = \"o4\""));
    let source = "{\"$schema\": \"https://opencode.ai/config.json\", \"permission\": {\"external_directory\": {\"/acme/feature/**\": \"allow\"}}}\n";
    let after = merge(
        opencode,
        Some(source),
        &roots(&["/acme/feature"]),
        &Roots::new(),
    )
    .unwrap()
    .source
    .unwrap();
    assert!(!after.contains("permission"), "{after}");

    // A member the user left empty, with nothing owned, is not touched.
    let empty = "{\"context\": {\"includeDirectories\": []}}\n";
    let merged = merge(dest("gemini"), Some(empty), &Roots::new(), &Roots::new()).unwrap();
    assert!(!merged.changed);
    assert_eq!(merged.source.as_deref(), Some(empty));
}

#[test]
fn an_owned_root_the_user_removed_is_not_restored_as_owned_twice() {
    let gemini = dest("gemini");
    let previous = roots(&["/acme/feature"]);
    // The owned entry is gone: a merge adds it again and owns the new one.
    let merged = merge(
        gemini,
        Some("{\n  // keep\n  \"context\": {\"includeDirectories\": []}\n}\n"),
        &previous,
        &previous,
    )
    .unwrap();
    assert_eq!(merged.owned, previous);
    let after = merged.source.unwrap();
    assert!(after.contains("// keep"), "{after}");
    assert!(holds(gemini, Some(&after), &previous).unwrap());
}

#[test]
fn codex_roots_preserve_other_settings_and_inline_tables() {
    let codex = dest("codex");
    let source = "model = \"o\"\nsandbox_workspace_write = { network_access = false }\n[other]\nset = true\n";
    let selected = roots(&["/acme/feature"]);
    let merged = merge(codex, Some(source), &Roots::new(), &selected).unwrap();
    let after = merged.source.unwrap();
    let doc: toml_edit::DocumentMut = after.parse().unwrap();
    assert_eq!(
        doc["sandbox_workspace_write"]["network_access"].as_bool(),
        Some(false)
    );
    assert_eq!(doc["other"]["set"].as_bool(), Some(true));
    assert_eq!(present(codex, Some(&after)).unwrap(), ["/acme/feature"]);
    let removed = merge(codex, Some(&after), &merged.owned, &Roots::new()).unwrap();
    assert_eq!(
        present(codex, removed.source.as_deref()).unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn opencode_allow_entries_keep_user_decisions() {
    let opencode = dest("opencode");
    let source = r#"{"permission":{"external_directory":{"/acme/feature/**":"deny","*":"ask"}}}"#;
    let selected = roots(&["/acme/feature", "/acme/main"]);
    let merged = merge(opencode, Some(source), &Roots::new(), &selected).unwrap();
    // The user's deny for the same folder stays theirs and is not reported as a root.
    assert_eq!(merged.owned, roots(&["/acme/main"]));
    let after = merged.source.unwrap();
    let value: Value = serde_json::from_str(&after).unwrap();
    assert_eq!(
        value["permission"]["external_directory"]["/acme/feature/**"],
        "deny"
    );
    assert_eq!(
        value["permission"]["external_directory"]["/acme/main/**"],
        "allow"
    );
    assert_eq!(present(opencode, Some(&after)).unwrap(), ["/acme/main"]);

    // A decision changed after publication is not withdrawn.
    let edited = after.replace("\"/acme/main/**\": \"allow\"", "\"/acme/main/**\": \"ask\"");
    let kept = merge(opencode, Some(&edited), &merged.owned, &Roots::new()).unwrap();
    assert!(!kept.changed);
    assert!(kept.owned.is_empty());
}

/// `OpenCode` applies the last matching pattern, so the user's patterns keep
/// their order and granted roots never widen past them.
#[test]
fn opencode_patterns_keep_their_order_and_grants_never_widen() {
    let opencode = dest("opencode");
    let keys = |source: &str| -> Vec<String> {
        let start = source.find("\"external_directory\"").unwrap();
        let mut keys = Vec::new();
        for pattern in ["/acme/private/**", "*", "/acme/review/**", "/acme/main/**"] {
            if let Some(at) = source[start..].find(&format!("\"{pattern}\"")) {
                keys.push((at, pattern.to_owned()));
            }
        }
        keys.sort();
        keys.into_iter().map(|(_, key)| key).collect()
    };
    let source = r#"{"permission":{"external_directory":{"/acme/private/**":"allow","*":"deny"}}}"#;
    let added = merge(
        opencode,
        Some(source),
        &Roots::new(),
        &roots(&["/acme/review"]),
    )
    .unwrap();
    let after = added.source.unwrap();
    assert_eq!(keys(&after), ["/acme/private/**", "*", "/acme/review/**"]);
    let withdrawn = merge(opencode, Some(&after), &added.owned, &Roots::new()).unwrap();
    assert_eq!(keys(&withdrawn.source.unwrap()), ["/acme/private/**", "*"]);

    // A name with a pattern character would match siblings, and a root
    // holding another writer's exclusion would override it: neither is granted.
    let source = r#"{"permission":{"external_directory":{"/acme/main/secret/**":"deny"}}}"#;
    let selected = roots(&["/acme/review*", "/acme/main", "/acme/other?"]);
    let merged = merge(opencode, Some(source), &Roots::new(), &selected).unwrap();
    assert!(!merged.changed);
    assert!(merged.owned.is_empty());
    // An owned root that became ungrantable is withdrawn, not left unowned.
    let owned = roots(&["/acme/main"]);
    let held = r#"{"permission":{"external_directory":{"/acme/main/secret/**":"deny","/acme/main/**":"allow"}}}"#;
    let merged = merge(opencode, Some(held), &owned, &owned).unwrap();
    assert!(merged.owned.is_empty());
    assert!(!merged.source.unwrap().contains("\"/acme/main/**\""));
    // A list destination names folders literally.
    let claude = merge(
        dest("claude"),
        None,
        &Roots::new(),
        &roots(&["/acme/review*"]),
    )
    .unwrap();
    assert_eq!(claude.owned, roots(&["/acme/review*"]));
}

#[test]
fn opencode_two_documents_and_missing_files_are_left_alone() {
    let opencode = dest("opencode");
    let selected = roots(&["/acme/main"]);
    for source in [
        None,
        Some(r#"{"permissions": [{"action": "read", "resource": "/x/*", "effect": "allow"}]}"#),
        Some(r#"{"mcp": {"servers": {"acme": {"command": ["acme"]}}}}"#),
    ] {
        let merged = merge(opencode, source, &Roots::new(), &selected).unwrap();
        assert!(!merged.changed, "{source:?}");
        assert!(merged.owned.is_empty());
    }
    // A 1.x document with servers is edited.
    let v1 = r#"{"mcp": {"acme": {"type": "local", "command": ["acme"]}}}"#;
    assert!(
        merge(opencode, Some(v1), &Roots::new(), &selected)
            .unwrap()
            .changed
    );
}

#[test]
fn malformed_settings_and_roots_are_refused_without_rewriting() {
    let selected = roots(&["/acme/feature"]);
    for (agent, source) in [
        ("claude", "{"),
        ("claude", r#"{"permissions": []}"#),
        (
            "claude",
            r#"{"permissions": {"additionalDirectories": "/acme"}}"#,
        ),
        (
            "claude",
            r#"{"permissions": {"additionalDirectories": [1]}}"#,
        ),
        ("gemini", r#"{"context": {"includeDirectories": {}}}"#),
        ("codex", "invalid = ["),
        ("codex", "sandbox_workspace_write = false"),
        ("codex", "[sandbox_workspace_write]\nwritable_roots = [1]"),
        (
            "opencode",
            r#"{"permission": {"external_directory": "ask"}}"#,
        ),
        (
            "opencode",
            r#"{"permission": {"external_directory": {"/x/**": 1}}}"#,
        ),
    ] {
        assert!(
            merge(dest(agent), Some(source), &Roots::new(), &selected).is_err(),
            "{agent}: {source}"
        );
    }
    for root in ["relative", "/acme/../escape", "/acme/./x", "/acme/"] {
        assert!(
            merge(dest("claude"), None, &Roots::new(), &roots(&[root])).is_err(),
            "{root}"
        );
    }
    let many: Roots = (0..=MAX_ROOTS).map(|i| format!("/acme/{i}")).collect();
    assert!(merge(dest("claude"), None, &Roots::new(), &many).is_err());
}

#[test]
fn a_missing_file_is_created_only_when_something_is_added() {
    let claude = dest("claude");
    let none = merge(claude, None, &Roots::new(), &Roots::new()).unwrap();
    assert_eq!(none.source, None);
    assert!(!none.changed);
    let created = merge(claude, None, &Roots::new(), &roots(&["/acme/feature"])).unwrap();
    let value: Value = serde_json::from_str(created.source.as_deref().unwrap()).unwrap();
    assert_eq!(
        value["permissions"]["additionalDirectories"],
        serde_json::json!(["/acme/feature"])
    );
}

#[test]
fn a_member_moves_between_documents_without_touching_other_settings() {
    for agent in ["claude", "codex"] {
        let destination = dest(agent);
        let owned = roots(&["/acme/feature"]);
        let with = merge(destination, None, &Roots::new(), &owned)
            .unwrap()
            .source;
        let stripped = without(destination, with.as_deref()).unwrap();
        assert_eq!(
            present(destination, stripped.as_deref()).unwrap(),
            Vec::<String>::new()
        );
        let other = if agent == "codex" {
            "model = \"o\"\n"
        } else {
            "{\"theme\": \"dark\"}\n"
        };
        let moved = with_member_of(destination, Some(other), with.as_deref())
            .unwrap()
            .unwrap();
        assert!(moved.contains("dark") || moved.contains("model"), "{moved}");
        assert!(holds(destination, Some(&moved), &owned).unwrap());
        // A source holding no member removes it; none stays none.
        let removed = with_member_of(destination, Some(&moved), Some(other)).unwrap();
        assert_eq!(
            present(destination, removed.as_deref()).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(with_member_of(destination, None, None).unwrap(), None);
    }
}

#[test]
fn collapse_keeps_outermost_roots_without_adding_parents() {
    let kept = collapse(
        [
            "/acme/main",
            "/acme/main/.gate/worktrees/x",
            "/acme/feature",
            "/acme/main",
        ]
        .map(PathBuf::from),
    );
    assert_eq!(
        kept,
        [PathBuf::from("/acme/feature"), PathBuf::from("/acme/main")]
    );
    // Siblings sharing a prefix are not nested.
    let siblings = collapse(["/acme/main", "/acme/main-feature"].map(PathBuf::from));
    assert_eq!(siblings.len(), 2);
}
