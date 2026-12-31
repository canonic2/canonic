//! Configuration edits, format validation and byte preservation.
use super::*;

#[test]
fn prompt_hook_and_approval_edits_share_the_original_settings_ranges() {
    const EVENT: &str = "UserPromptSubmit";
    let rules = ["mcp__acme__observe".to_owned()];
    let groups = [serde_json::json!({"hooks":[{"type":"command","command":"acme hook"}]})];
    for source in [
        "{}",
        r#"{"unrelated": [ 1, 2 ]}"#,
        r#"{"permissions":{"deny":[]}}"#,
        r#"{
  "permissions": {
"deny": []
  }
}"#,
        r#"{"permissions":{"deny": [ "Bash(other:*)" ]},"hooks":{}}"#,
        r#"{"hooks":{"UserPromptSubmit":[]},"permissions":{"allow":[]}}"#,
        r#"{"permissions":{"allow":[]},"unrelated": [ 1, 2 ]}"#,
    ] {
        let document = Prepared::parse(source, Format::Json).unwrap();
        let edited = document
            .edit_settings(Some(("allow", &rules)), Some((EVENT, &groups)))
            .unwrap();
        let mut expected: Value = serde_json::from_str(source).unwrap();
        expected["permissions"]["allow"] = serde_json::json!(rules);
        expected["hooks"][EVENT] = serde_json::json!(groups);
        assert_eq!(serde_json::from_str::<Value>(&edited).unwrap(), expected);
        for literal in [
            r#""unrelated": [ 1, 2 ]"#,
            r#""deny":[]"#,
            r#""deny": []"#,
            r#""deny": [ "Bash(other:*)" ]"#,
        ] {
            if source.contains(literal) {
                assert!(edited.contains(literal));
            }
        }
        let document = Prepared::parse(edited.as_str(), Format::Json).unwrap();
        assert_eq!(document.edit_settings(None, None).unwrap(), edited);
    }
}

#[test]
fn json_list_helpers_preserve_unrelated_bytes_and_validate_selected_lists() {
    let group = serde_json::json!({"hooks":[{"type":"command","command":"acme hook"}]});
    for source in [
        "{}",
        r#"{"keep": [1, 2]}"#,
        r#"{"hooks":{},"permissions":{}}"#,
    ] {
        let (was, listed) = list_item(source, "items", "acme", true).unwrap();
        assert!(!was);
        assert_eq!(
            list_item(&listed, "items", "acme", true).unwrap(),
            (true, listed.clone())
        );
        let (was, removed) = list_item(&listed, "items", "acme", false).unwrap();
        assert!(was);
        assert_eq!(
            serde_json::from_str::<Value>(&removed).unwrap()["items"],
            serde_json::json!([])
        );
        let (was, hooked) = hook_group(source, "UserPromptSubmit", &group, true).unwrap();
        assert!(!was);
        assert_eq!(
            hook_group(&hooked, "UserPromptSubmit", &group, true).unwrap(),
            (true, hooked.clone())
        );
        let (was, unhooked) = hook_group(&hooked, "UserPromptSubmit", &group, false).unwrap();
        assert!(was);
        assert_eq!(
            serde_json::from_str::<Value>(&unhooked).unwrap()["hooks"]["UserPromptSubmit"],
            serde_json::json!([])
        );
        let (before, allowed) = allow_list(source, &[], &["acme".into()]).unwrap();
        assert_eq!(before, Vec::<String>::new());
        assert_eq!(
            allow_list(&allowed, &[], &["acme".into()]).unwrap(),
            (vec!["acme".into()], allowed.clone())
        );
        let (_, disallowed) = allow_list(&allowed, &["acme".into()], &[]).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&disallowed).unwrap()["permissions"]["allow"],
            serde_json::json!([])
        );
        if source.contains("keep") {
            for text in [&listed, &removed, &hooked, &unhooked, &allowed, &disallowed] {
                assert!(text.contains(r#""keep": [1, 2]"#), "{text}");
            }
        }
    }
    let source =
        r#"{"items":["acme","keep","acme"],"permissions":{"allow":["acme","keep","acme"]}}"#;
    let (_, edited) = list_item(source, "items", "acme", false).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&edited).unwrap()["items"],
        serde_json::json!(["keep"])
    );
    let (_, edited) = allow_list(source, &["acme".into()], &["new".into(), "new".into()]).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&edited).unwrap()["permissions"]["allow"],
        serde_json::json!(["keep", "new"])
    );
    for source in [r#"{"items":1}"#, r#"{"items":[1]}"#] {
        assert!(list_item(source, "items", "acme", false).is_err());
    }
    for source in [r#"{"hooks":1}"#, r#"{"hooks":{"UserPromptSubmit":1}}"#] {
        assert!(hook_group(source, "UserPromptSubmit", &group, false).is_err());
    }
    for source in [r#"{"permissions":1}"#, r#"{"permissions":{"allow":[1]}}"#] {
        assert!(allow_list(source, &[], &[]).is_err());
    }
    assert_eq!(
        list_item("{}", "items", "acme", false).unwrap(),
        (false, "{}".into())
    );
    assert_eq!(
        hook_group("{}", "UserPromptSubmit", &group, false).unwrap(),
        (false, "{}".into())
    );
    assert_eq!(allow_list("{}", &[], &[]).unwrap(), (vec![], "{}".into()));
}

#[test]
fn permission_list_preserves_other_decisions() {
    let source = r#"{"permissions":{"allow": [ "keep" ],"ask":[1],"deny":["old"]}}"#;
    let (previous, edited) =
        permission_list(source, "deny", &["old".into()], &["new".into()]).unwrap();
    assert_eq!(previous, ["old"]);
    assert_eq!(edited, source.replace(r#"["old"]"#, "[\n  \"new\"\n]"));
    assert_eq!(
        permission_list(&edited, "deny", &[], &["new".into()]).unwrap(),
        (vec!["new".into()], edited)
    );
    assert!(permission_list(source, "ask", &[], &[]).is_err());
    assert!(permission_list(source, "unknown", &[], &[]).is_err());
}

#[test]
fn read_permission_lists_preserves_order_and_validates_selected_lists() {
    let source = r#"{"permissions":{"allow":["one","two"],"ask":[1],"deny":["three"]}}"#;
    assert_eq!(
        read_permission_lists(source, &["deny", "allow", "deny"]).unwrap(),
        [
            ("deny", vec!["three".to_owned()]),
            ("allow", vec!["one".to_owned(), "two".to_owned()]),
            ("deny", vec!["three".to_owned()]),
        ]
    );
    assert_eq!(
        read_permission_lists(r#"{"permissions":{"allow":["one"]}}"#, &["ask"]).unwrap(),
        [("ask", Vec::<String>::new())]
    );
    for (source, decisions) in [
        (source, &["deny", "ask"][..]),
        (source, &["unknown"][..]),
        (r#"{"permissions":1}"#, &["allow"][..]),
        (r#"{"permissions":{},}"#, &["allow"][..]),
    ] {
        assert!(read_permission_lists(source, decisions).is_err());
    }
}

#[test]
fn git_conflict_line_requires_a_complete_column_zero_block() {
    let block = "<<<<<<<<< HEAD\r\nmode: ours\r\n||||||||| base\r\nmode: base\r\n=========\r\nmode: theirs\r\n>>>>>>>>> topic";
    assert_eq!(
        git_conflict_line(&format!("\u{feff}version: 2\r\n{block}")),
        Some(2)
    );
    assert_eq!(
        git_conflict_line(&block.replace(">>>>>>>>>", ">>>>>>>")),
        None
    );
    assert_eq!(
        git_conflict_line(&format!("env: |\n  {}", block.replace('\n', "\n  "))),
        None
    );
}

#[test]
fn inserted_json_entries_follow_nested_space_and_tab_indentation() {
    for unit in ["  ", "    ", "\t"] {
        let source = format!(
            "{{\n{unit}\"mcpServers\": {{\n{unit}{unit}\"other\": {{\"command\":\"other\"}}\n{unit}}},\n{unit}\"keep\": true\n}}\n"
        );
        let desired = serde_json::json!({"command":"acme", "args":["mcp", "serve"]});
        let (_, edited) =
            edit(&source, Format::Json, "mcpServers", "acme", Some(&desired)).unwrap();
        let entry = unit.repeat(2);
        let field = unit.repeat(3);
        assert!(
            edited.contains(&format!("\n{entry}\"acme\": {{\n")),
            "{edited}"
        );
        assert!(
            edited.contains(&format!("\n{field}\"command\": \"acme\"")),
            "{edited}"
        );
        assert!(
            edited.contains(&format!("\n{field}\"args\": [\n{field}{unit}\"mcp\",")),
            "{edited}"
        );
        assert!(edited.contains(&format!("\n{entry}\"other\": {{\"command\":\"other\"}},")));
        let parsed: Value = serde_json::from_str(&edited).unwrap();
        assert_eq!(parsed["mcpServers"]["acme"], desired);
        assert_eq!(parsed["keep"], true);
    }
    let compact = "{\"mcpServers\":{}}";
    let (_, edited) = edit(
        compact,
        Format::Json,
        "mcpServers",
        "acme",
        Some(&serde_json::json!({"command":"acme"})),
    )
    .unwrap();
    assert!(
        edited.contains("\n    \"acme\": {\n      \"command\": \"acme\"\n    }\n  }"),
        "{edited}"
    );
    assert!(serde_json::from_str::<Value>(&edited).is_ok());
}

#[test]
fn entry_lookup_matches_removal_edit_values_and_refusals_without_editing() {
    let cases = [
        (
            Format::Json,
            r#"{"s":{"acme":{"command":"acme"},"other":1}}"#,
        ),
        (Format::Json, r#"{"s":{"other":1}}"#),
        (Format::Json, r#"{"other":1}"#),
        (Format::Json, r#"{"s":[1]}"#),
        (
            Format::Toml,
            "[s.acme]\ncommand = \"acme\"\n[s.other]\ncommand = \"x\"\n",
        ),
        (Format::Toml, "[s]\nacme = 1\n"),
        (Format::Toml, "s = 1\n"),
        (Format::Yaml, "s:\n  acme:\n    command: acme\n"),
        (Format::Yaml, "other: 1\n"),
        (Format::Yaml, "s: [1]\n"),
        (Format::Yaml, "- 1\n"),
    ];
    for (format, source) in cases {
        let prepared = Prepared::parse(source, format).unwrap();
        let start = edits();
        let entry = prepared.entry("s", "acme").map_err(|e| e.to_string());
        assert_eq!(edits(), start, "{source}");
        let removed = prepared
            .edit("s", "acme", None)
            .map(|(previous, _)| previous)
            .map_err(|e| e.to_string());
        assert_eq!(entry, removed, "{format:?} {source}");
    }
    let settings = Prepared::parse(r#"{"permissions":{"allow":["a"]}}"#, Format::Json).unwrap();
    assert_eq!(settings.allowed().unwrap(), ["a"]);
    for source in [r#"{"permissions":1}"#, r#"{"permissions":{"allow":[1]}}"#] {
        let prepared = Prepared::parse(source, Format::Json).unwrap();
        assert_eq!(
            prepared.allowed().map_err(|e| e.to_string()),
            prepared
                .permission_list("allow", &[], &[])
                .map(|(rules, _)| rules)
                .map_err(|e| e.to_string())
        );
    }
}

#[test]
fn prepared_strict_json_rejects_jsonc_and_invalid_syntax() {
    for text in [
        "{\"x\":1,}",
        "{\"x\":[1,]}",
        "{/* comment */}",
        "{\"x\":1 // comment\n}",
        "{\"x\":1,\"x\":2}",
        "{} trailing",
        "{\"x\":NaN}",
        "{\"x\":01}",
        "{\"x\":\"\\q\"}",
        "{\u{b}\"x\":1}",
    ] {
        assert!(Prepared::parse(text, Format::Json).is_err(), "{text}");
    }
    for text in ["{\"x\":1,}", "{\"x\":[1,]}", "{/* comment */}"] {
        assert!(Prepared::parse(text, Format::Jsonc).is_ok(), "{text}");
    }
}
