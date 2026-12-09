use super::*;
use std::{fs, os::unix::fs::symlink, path::Path};

const DIFF: &str = "diff --git a/readme.txt b/readme.txt\nindex abcd123..abce123 100644\n--- a/readme.txt\n+++ b/readme.txt\n@@ -1,2 +1,2 @@ example heading\n-old\n+new\n *** Update File: literal.txt\n@@ -5 +5,2 @@\n stable\n+another\n";

fn call(server: Server, args: &Value) -> Value {
    let mut messages = initialize(&json!({}), "codex").to_vec();
    messages.push(tool(json!(2), "patch_prepare", args));
    let outputs = exchange(server, &messages);
    reply(&outputs, &json!(2))["result"].clone()
}

#[test]
fn patch_prepare_batches_two_files_for_the_native_hook_without_reading_content() {
    let (server, project) = fixture(Some("codex"));
    let root = &project.review.project_root;
    let path = Path::new(root).join("readme.txt");
    // The file doesn't contain the hunk's preimage. Preparation needs only metadata.
    let original = [0xff, 0xfe];
    fs::write(&path, original).unwrap();
    let second = "diff --git a/.shield/config.yml b/.shield/config.yml\n--- a/.shield/config.yml\n+++ b/.shield/config.yml\n@@ -1 +1 @@\n-before\n+after\n";
    let result = call(server, &json!({"patch":format!("{DIFF}{second}")}));
    assert_eq!(result["isError"], false, "{result}");
    let data = &result["structuredContent"]["data"];
    assert_eq!(data["target_root"], root.as_str());
    assert_eq!(
        data["apply_patch"],
        json!({"command":format!(
            "*** Begin Patch\n*** Update File: {root}/readme.txt\n@@\n-old\n+new\n *** Update File: literal.txt\n@@\n stable\n+another\n*** Update File: {root}/.shield/config.yml\n@@\n-before\n+after\n*** End Patch\n"
        )})
    );
    assert_eq!(fs::read(&path).unwrap(), original);

    let hook = crate::agents::translate_event(
        Path::new(root),
        crate::agents::find("codex").unwrap(),
        &serde_json::to_vec(
            &json!({"hook_event_name":"PreToolUse","tool_name":"apply_patch",
            "tool_use_id":"acme-patch","session_id":"acme-codex","cwd":root,
            "tool_input":data["apply_patch"]}),
        )
        .unwrap(),
        crate::agents::Event::Before,
        &crate::diagnostics::Log::disabled(),
    );
    assert_eq!(
        hook["hookSpecificOutput"]["permissionDecision"], "deny",
        "{hook}"
    );
    assert!(hook.to_string().contains(".shield/config.yml"), "{hook}");
}

#[test]
fn patch_prepare_accepts_only_a_verified_hub_checkout_root_of_this_project() {
    use shield_policy::hub_workspace::fixtures;
    if !crate::test_support::isolated_home(concat!(
        module_path!(),
        "::patch_prepare_accepts_only_a_verified_hub_checkout_root_of_this_project"
    )) {
        return;
    }
    let (server, _project) = fixture(Some("codex"));
    let parent = assert_fs::TempDir::new().unwrap();
    let parent = parent.path().canonicalize().unwrap();
    // Hub's neutral Git fixture uses sibling checkouts.
    let root = parent.join("acme");
    let checkout = parent.join("acme-feature");
    let other = parent.join("acme-other");
    fs::create_dir(&root).unwrap();
    let bundle = Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let context = crate::review::mcp::initialize_fixture(&root, &bundle);
    let entry = fixtures::checkout(&root, &checkout);
    let _unregistered = fixtures::checkout(&root, &other);
    fs::write(checkout.join("readme.txt"), "feature\n").unwrap();
    fs::write(other.join("readme.txt"), "other\n").unwrap();
    fs::create_dir(checkout.join("nested")).unwrap();
    let run = |context: &crate::review::Context, target: &Path| {
        call(
            Server::for_review(context.clone()).unwrap(),
            &json!({"patch":DIFF,"checkout":target}),
        )
    };
    assert_eq!(run(&context, &checkout)["isError"], true);
    let home = std::env::home_dir().unwrap().canonicalize().unwrap();
    fixtures::register(&home, &root, &[&entry]);
    let result = run(&context, &checkout);
    assert_eq!(result["isError"], false, "{result}");
    let data = &result["structuredContent"]["data"];
    assert_eq!(data["target_root"], json!(checkout));
    assert!(
        data["apply_patch"]["command"]
            .as_str()
            .unwrap()
            .contains(&format!(
                "*** Update File: {}/readme.txt\n",
                checkout.display()
            ))
    );
    for target in [&other, &checkout.join("nested"), &root] {
        let refused = run(&context, target);
        assert_eq!(refused["isError"], true, "{refused}");
        assert!(refused.to_string().contains("verified Hub checkout"));
        assert!(refused["structuredContent"]["data"].is_null());
    }
    for path in [".git", shield_policy::hub_workspace::LINK] {
        let server = Server::for_review(context.clone()).unwrap();
        let result = call(
            server,
            &json!({"patch":DIFF.replace("readme.txt", path),"checkout":checkout}),
        );
        assert_eq!(result["isError"], true, "{result}");
        assert!(result["structuredContent"]["data"].is_null());
    }
    let unrelated = call(server, &json!({"patch":DIFF,"checkout":checkout}));
    assert_eq!(unrelated["isError"], true);
    assert_eq!(
        fs::read_to_string(checkout.join("readme.txt")).unwrap(),
        "feature\n"
    );
}

#[test]
fn patch_prepare_refuses_malformed_or_unsafe_input_as_a_whole() {
    let (server, project) = fixture(Some("codex"));
    let root = Path::new(&project.review.project_root);
    fs::write(root.join("readme.txt"), "old\n").unwrap();
    symlink("readme.txt", root.join("alias.txt")).unwrap();
    fs::create_dir(root.join("folder")).unwrap();
    fs::write(root.join("folder/note.txt"), "old\n").unwrap();
    symlink("folder", root.join("alias-folder")).unwrap();
    let malformed = [
        DIFF.replace("+++ b/readme.txt", "+++ b/other.txt"),
        DIFF.replace("readme.txt", "../readme.txt"),
        DIFF.replace("readme.txt", "/readme.txt"),
        DIFF.replace("readme.txt", "a//b"),
        DIFF.replace("readme.txt", "quoted name.txt"),
        DIFF.replace("readme.txt", "missing.txt"),
        DIFF.replace("readme.txt", "alias.txt"),
        DIFF.replace("readme.txt", "alias-folder/note.txt"),
        DIFF.replace("readme.txt", ".shield/state/state.json"),
        DIFF.replace("readme.txt", "folder"),
        DIFF.replace("100644", "120000"),
        DIFF.replace("100644", "160000"),
        DIFF.replace("abce123", "0000000"),
        DIFF.replace("@@ -1,2 +1,2", "@@ -1,3 +1,2"),
        DIFF.replace("@@ -5 +5,2", "@@ -2 +2,2"),
        DIFF.replace("@@ -5 +5,2", "@@ -5 +6,2"),
        DIFF.replace("@@ -5 +5,2", "@@ -4,0 +5"),
        DIFF.replace("+new", "+new --token temporary-example"),
        DIFF.replace("+new\n", "+new\n\\ No newline at end of file\n"),
        DIFF.replace('\n', "\r\n"),
        DIFF.trim_end().to_owned(),
        format!("{DIFF}{DIFF}"),
        format!("{DIFF}diff --git a/new.txt b/new.txt\nnew file mode 100644\n"),
    ];
    let mut messages = initialize(&json!({}), "codex").to_vec();
    for (index, patch) in malformed.iter().enumerate() {
        messages.push(tool(
            json!(index + 2),
            "patch_prepare",
            &json!({"patch":patch}),
        ));
    }
    // These code points fit the schema's character limit but exceed the UTF-8 cap.
    let oversized = DIFF.replace("-old", &format!("-{}", "é".repeat(65_536)));
    let bounds_id = json!(malformed.len() + 2);
    messages.push(tool(
        bounds_id.clone(),
        "patch_prepare",
        &json!({"patch":oversized}),
    ));
    let outputs = exchange(server, &messages);
    for (index, patch) in malformed.iter().enumerate() {
        let result = &reply(&outputs, &json!(index + 2))["result"];
        assert_eq!(result["isError"], true, "{patch}: {result}");
        assert!(
            result["structuredContent"]["data"].is_null(),
            "{patch}: {result}"
        );
    }
    let result = &reply(&outputs, &bounds_id)["result"];
    assert_eq!(result["isError"], true, "{result}");
    assert!(result.to_string().contains("128 KiB of UTF-8"), "{result}");
}
