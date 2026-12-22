//! Verifies setup's plans: moving, adding and restoring entries, project ID
//! sharing, earlier bridge entries, refused and skipped entries, managed-entry
//! refusal and review-before-write.

use super::*;
use assert_fs::TempDir;

const ID: &str = "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913";

fn project(root: &TempDir) -> Location {
    Location {
        scope: Scope::Project,
        dir: root.path().to_path_buf(),
    }
}

fn write(root: &TempDir, path: &str, text: &str) {
    let path = root.path().join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(root: &TempDir, path: &str) -> String {
    fs::read_to_string(root.path().join(path)).unwrap()
}

const CLAUDE: &str = r#"{"mcpServers":{
  "acme":{"type":"http","url":"https://mcp.example.com/mcp","timeout":30},
  "local":{"command":"acme-mcp"}},
  "other":"keep"}"#;

const CODEX: &str = "# keep this comment\nmodel = \"acme\"\n\n[mcp_servers.local]\ncommand = \"acme-mcp\" # local server\n\n[mcp_servers.acme]\nurl = \"https://mcp.example.com/mcp\"\nstartup_timeout_sec = 20 # slow start\n";

fn claude_json(root: &TempDir) -> Value {
    serde_json::from_str(&read(root, ".mcp.json")).unwrap()
}

fn codex_entry(text: &str, key: &str) -> Value {
    bridge::codex_entries(text.as_bytes())
        .unwrap()
        .into_iter()
        .find(|(name, _)| name == key)
        .unwrap()
        .1
}

fn both() -> [Client; 2] {
    [Client::Claude, Client::Codex]
}

#[test]
fn moving_rewrites_only_the_url_and_helper_for_both_agents_with_one_project_id() {
    let root = TempDir::new().unwrap();
    write(&root, ".mcp.json", CLAUDE);
    write(&root, ".codex/config.toml", CODEX);
    let first = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &both(),
        true,
    )
    .unwrap();
    assert_eq!(first.changes.len(), 2);
    first.apply().unwrap();

    let claude = claude_json(&root);
    assert_eq!(claude["other"], "keep");
    assert_eq!(claude["mcpServers"]["local"]["command"], "acme-mcp");
    let acme = &claude["mcpServers"]["acme"];
    assert_eq!(acme["timeout"], 30);
    assert_eq!(acme["type"], "http");
    assert_eq!(acme["headersHelper"], "hub mcp auth headers");
    assert!(acme.get("oauth").is_none());
    let target = entry::passthrough_target(acme).unwrap();
    assert_eq!(target.url, "https://mcp.example.com/mcp");
    let id = target.project_id.clone().unwrap();
    assert_eq!(
        acme["url"],
        format!("http://127.0.0.1:4850/p/{id}/https/mcp.example.com/mcp")
    );

    let codex = read(&root, ".codex/config.toml");
    assert!(codex.contains("# keep this comment"));
    assert!(codex.contains("command = \"acme-mcp\" # local server"));
    assert!(codex.contains("startup_timeout_sec = 20 # slow start"));
    let entry = codex_entry(&codex, "acme");
    assert_eq!(entry["http_headers_helper"], "hub mcp auth headers");
    assert_eq!(entry::passthrough_target(&entry), Some(target));
    assert!(codex.contains(&id));

    // Moving again changes nothing.
    let again = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &both(),
        false,
    )
    .unwrap();
    assert_eq!(again.changes, []);
}

#[test]
fn remove_restores_the_original_native_entries() {
    let root = TempDir::new().unwrap();
    write(&root, ".mcp.json", CLAUDE);
    write(&root, ".codex/config.toml", CODEX);
    let original_claude = claude_json(&root);
    let original_codex = bridge::codex_entries(CODEX.as_bytes()).unwrap();
    plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &both(),
        true,
    )
    .unwrap()
    .apply()
    .unwrap();
    let restore = plan(
        &project(&root),
        &Mode::Remove(vec!["acme".into()]),
        &both(),
        true,
    )
    .unwrap();
    assert!(
        restore
            .changes
            .iter()
            .all(|change| change.login().is_none())
    );
    restore.apply().unwrap();
    assert_eq!(claude_json(&root), original_claude);
    let codex = read(&root, ".codex/config.toml");
    assert_eq!(
        bridge::codex_entries(codex.as_bytes()).unwrap(),
        original_codex
    );
    assert!(codex.contains("startup_timeout_sec = 20 # slow start"));
}

#[test]
fn an_earlier_stdio_bridge_entry_moves_to_the_passthrough_and_remove_restores_it() {
    let root = TempDir::new().unwrap();
    let legacy = json!({"mcpServers":{"acme":{"type":"stdio","command":"hub","timeout":30,
        "args":["mcp","auth","bridge","--project-id",ID,"--url","https://mcp.example.com/mcp"]}}});
    write(&root, ".mcp.json", &legacy.to_string());
    let codex = format!(
        "[mcp_servers.acme]\ncommand = \"hub\"\nargs = [\"mcp\", \"auth\", \"bridge\", \"--project-id\", \"{ID}\", \"--url\", \"https://mcp.example.com/mcp\"]\n"
    );
    write(&root, ".codex/config.toml", &codex);
    let moved = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &both(),
        true,
    )
    .unwrap();
    assert!(
        moved.review().contains("earlier Hub bridge"),
        "{}",
        moved.review()
    );
    moved.apply().unwrap();
    let acme = claude_json(&root)["mcpServers"]["acme"].clone();
    assert_eq!(
        acme,
        json!({"type":"http","timeout":30,
            "url":format!("http://127.0.0.1:4850/p/{ID}/https/mcp.example.com/mcp"),
            "headersHelper":"hub mcp auth headers"})
    );
    let entry = codex_entry(&read(&root, ".codex/config.toml"), "acme");
    assert!(entry.get("command").is_none() && entry.get("args").is_none());
    assert_eq!(
        entry::passthrough_target(&entry)
            .unwrap()
            .project_id
            .as_deref(),
        Some(ID),
        "the project keeps its ID"
    );

    // An earlier bridge entry that was never moved is restored directly, too.
    let other = TempDir::new().unwrap();
    write(&other, ".mcp.json", &legacy.to_string());
    plan(
        &project(&other),
        &Mode::Remove(vec!["acme".into()]),
        &[Client::Claude],
        true,
    )
    .unwrap()
    .apply()
    .unwrap();
    assert_eq!(
        claude_json(&other)["mcpServers"]["acme"],
        json!({"type":"http","url":"https://mcp.example.com/mcp","timeout":30})
    );
    // And so is the moved one.
    plan(
        &project(&root),
        &Mode::Remove(vec!["acme".into()]),
        &[Client::Claude],
        true,
    )
    .unwrap()
    .apply()
    .unwrap();
    assert_eq!(
        claude_json(&root)["mcpServers"]["acme"],
        json!({"type":"http","url":"https://mcp.example.com/mcp","timeout":30})
    );
}

#[test]
fn an_earlier_bridge_with_a_hub_held_key_is_refused_and_remove_restores_its_url() {
    let root = TempDir::new().unwrap();
    let keyed = json!({"mcpServers":{"acme":{"command":"hub",
        "args":["mcp","auth","bridge","--url","https://mcp.example.com/mcp","--auth","secret","--secret-header","X-API-Key"]}}});
    write(&root, ".mcp.json", &keyed.to_string());
    let error = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &[Client::Claude],
        true,
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("--remove"), "{error}");
    let restore = plan(
        &project(&root),
        &Mode::Remove(vec!["acme".into()]),
        &[Client::Claude],
        true,
    )
    .unwrap();
    assert!(
        restore.review().contains("give the agent its key again"),
        "{}",
        restore.review()
    );
    restore.apply().unwrap();
    assert_eq!(
        claude_json(&root)["mcpServers"]["acme"],
        json!({"type":"http","url":"https://mcp.example.com/mcp"})
    );
}

#[test]
fn preregistered_clients_move_with_their_callbacks_and_static_keys_are_not_offered() {
    let preregistered = [
        (
            Client::Claude,
            ".mcp.json",
            r#"{"mcpServers":{"acme":{"type":"http","url":"https://mcp.example.com/mcp","oauth":{"clientId":"1234.5678","callbackPort":3118}}}}"#,
        ),
        (
            Client::Codex,
            ".codex/config.toml",
            "[mcp_servers.acme]\nurl = \"https://mcp.example.com/mcp\"\n\n[mcp_servers.acme.oauth]\nclient_id = \"1234.5678\"\n",
        ),
    ];
    for (agent, file, text) in preregistered {
        let root = TempDir::new().unwrap();
        write(&root, file, text);
        let moved = plan(
            &project(&root),
            &Mode::Move(vec!["acme".into()]),
            &[agent],
            true,
        )
        .unwrap();
        let review = moved.review();
        assert!(
            review.contains("OAuth client 1234.5678") && review.contains("/callback"),
            "{review}"
        );
        let target = entry::passthrough_target(&moved.changes[0].after).unwrap();
        assert_eq!(target.client_id.as_deref(), Some("1234.5678"));
        assert!(
            moved.changes[0].after["url"]
                .as_str()
                .unwrap()
                .contains("/c/1234.5678/"),
            "{}",
            moved.changes[0].after
        );
        moved.apply().unwrap();
        let restore = plan(
            &project(&root),
            &Mode::Remove(vec!["acme".into()]),
            &[agent],
            true,
        )
        .unwrap();
        restore.apply().unwrap();
        let restored = entry::entries(agent, Some(read(&root, file).as_bytes())).unwrap();
        let original = entry::entries(agent, Some(text.as_bytes())).unwrap();
        assert_eq!(restored, original);
    }
    let keyed = [
        (
            Client::Claude,
            ".mcp.json",
            r#"{"mcpServers":{"acme":{"url":"https://mcp.example.com/mcp","headers":{"X-API-Key":"acme-fixture-secret"}}}}"#,
        ),
        (
            Client::Codex,
            ".codex/config.toml",
            "[mcp_servers.acme]\nurl = \"https://mcp.example.com/mcp\"\nbearer_token_env_var = \"ACME_KEY\"\n",
        ),
    ];
    for (agent, file, text) in keyed {
        let root = TempDir::new().unwrap();
        write(&root, file, text);
        let error = plan(
            &project(&root),
            &Mode::Move(vec!["acme".into()]),
            &[agent],
            true,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("API key or token"), "{error}");
        assert!(!error.to_string().contains("acme-fixture-secret"));
        assert_eq!(
            candidates(&project(&root), &[agent], false).unwrap(),
            [],
            "a static-key server was offered"
        );
        assert_eq!(read(&root, file), text);
    }
}

#[test]
fn helper_commands_and_mixed_credentials_are_refused() {
    for text in [
        r#"{"mcpServers":{"acme":{"url":"https://mcp.example.com/mcp","oauth":{},"headersHelper":"acme-headers"}}}"#,
        r#"{"mcpServers":{"acme":{"url":"https://mcp.example.com/mcp","oauth":{},"headers":{"X-Org":"acme"}}}}"#,
        r#"{"mcpServers":{"acme":{"type":"sse","url":"https://mcp.example.com/mcp"}}}"#,
    ] {
        let root = TempDir::new().unwrap();
        write(&root, ".mcp.json", text);
        let result = plan(
            &project(&root),
            &Mode::Move(vec!["acme".into()]),
            &[Client::Claude],
            true,
        );
        assert!(result.is_err(), "{text}");
        assert_eq!(read(&root, ".mcp.json"), text);
    }
}

#[test]
fn new_servers_reuse_the_project_id_and_conflicting_ids_are_refused() {
    let root = TempDir::new().unwrap();
    let existing = entry::to_passthrough_entry(
        Client::Claude,
        None,
        &Target {
            url: "https://other.example.com/mcp".into(),
            client_id: None,
            callback_url: None,
            callback_port: None,
            project_id: Some(ID.into()),
        },
        "hub",
    );
    write(
        &root,
        ".mcp.json",
        &json!({"mcpServers":{"other":existing}}).to_string(),
    );
    let new_server = |url: &str| Mode::Add {
        key: "acme".into(),
        target: Target {
            url: url.into(),
            client_id: None,
            callback_url: None,
            callback_port: None,
            project_id: None,
        },
    };
    let add = new_server("https://mcp.example.com/mcp");
    let planned = plan(&project(&root), &add, &both(), true).unwrap();
    assert_eq!(
        planned.json(false)["changes"][1]["login"],
        "codex mcp login acme"
    );
    planned.apply().unwrap();
    let acme = entry::passthrough_target(&claude_json(&root)["mcpServers"]["acme"]).unwrap();
    assert_eq!(acme.project_id.as_deref(), Some(ID));
    assert!(read(&root, ".codex/config.toml").contains(ID));

    // Adding the same key again is refused unless it is the same server.
    assert_eq!(
        plan(&project(&root), &add, &[Client::Claude], false)
            .unwrap()
            .changes,
        []
    );
    let other = new_server("https://changed.example.com/mcp");
    assert!(plan(&project(&root), &other, &[Client::Claude], true).is_err());

    write(
        &root,
        ".codex/config.toml",
        "[mcp_servers.third]\ncommand = \"hub\"\nargs = [\"mcp\", \"auth\", \"bridge\", \"--project-id\", \"0f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913\", \"--url\", \"https://third.example.com/mcp\"]\n",
    );
    let error = plan(&project(&root), &add, &[Client::Claude], true)
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("different project IDs"),
        "{error}"
    );
}

#[test]
fn a_new_project_gets_a_generated_id_and_user_scope_has_none() {
    let root = TempDir::new().unwrap();
    let add = Mode::Add {
        key: "acme".into(),
        target: Target {
            url: "https://mcp.example.com/mcp".into(),
            client_id: None,
            callback_url: None,
            callback_port: None,
            project_id: None,
        },
    };
    plan(&project(&root), &add, &[Client::Claude], true)
        .unwrap()
        .apply()
        .unwrap();
    let id = entry::passthrough_target(&claude_json(&root)["mcpServers"]["acme"])
        .unwrap()
        .project_id
        .unwrap();
    assert!(key::valid_project_id(&id));

    let home = TempDir::new().unwrap();
    let user = Location {
        scope: Scope::User,
        dir: home.path().to_path_buf(),
    };
    write(&home, ".claude.json", r#"{"numStartups":3}"#);
    plan(&user, &add, &[Client::Claude], true)
        .unwrap()
        .apply()
        .unwrap();
    let config: Value = serde_json::from_str(&read(&home, ".claude.json")).unwrap();
    assert_eq!(config["numStartups"], 3);
    let acme = &config["mcpServers"]["acme"];
    assert_eq!(
        acme["url"],
        "http://127.0.0.1:4850/u/https/mcp.example.com/mcp"
    );
    assert_eq!(entry::passthrough_target(acme).unwrap().project_id, None);
}

#[test]
fn the_user_claude_file_keeps_its_key_order_and_the_review_warns_about_claude_code() {
    let home = TempDir::new().unwrap();
    let user = Location {
        scope: Scope::User,
        dir: home.path().to_path_buf(),
    };
    // Unsorted on purpose: a rewrite in sorted order would move every key.
    write(
        &home,
        ".claude.json",
        r#"{"numStartups":3,"mcpServers":{"zeta":{"command":"zeta-mcp"},"acme":{"type":"http","url":"https://mcp.example.com/mcp"},"beta":{"command":"beta-mcp"}},"autoUpdates":false}"#,
    );
    let planned = plan(
        &user,
        &Mode::Move(vec!["acme".into()]),
        &[Client::Claude],
        true,
    )
    .unwrap();
    assert!(planned.review().contains("quit it before applying"));
    planned.apply().unwrap();
    let text = read(&home, ".claude.json");
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {text}"))
    };
    assert!(at("numStartups") < at("mcpServers") && at("mcpServers") < at("autoUpdates"));
    assert!(at("\"zeta\"") < at("\"acme\"") && at("\"acme\"") < at("\"beta\""));
    let acme = &serde_json::from_str::<Value>(&text).unwrap()["mcpServers"]["acme"];
    assert!(entry::passthrough_target(acme).is_some());
    // The entry's own keys keep their order with the helper added last.
    let entry = serde_json::to_string(acme).unwrap();
    assert!(entry.find("\"type\"") < entry.find("\"url\""), "{entry}");
    assert!(
        entry.find("\"url\"") < entry.find("\"headersHelper\""),
        "{entry}"
    );

    // A project's .mcp.json is not Claude Code's own state: no warning.
    let root = TempDir::new().unwrap();
    write(&root, ".mcp.json", CLAUDE);
    let shared = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &[Client::Claude],
        true,
    )
    .unwrap();
    assert!(!shared.review().contains("quit it before applying"));
}

#[cfg(unix)]
#[test]
fn a_linked_user_file_is_refused_and_a_linked_directory_is_written_through() {
    let mode = Mode::Move(vec!["acme".into()]);
    // A dotfile-managed file: refused before anything is written.
    let home = TempDir::new().unwrap();
    write(&home, "dotfiles/claude.json", CLAUDE);
    std::os::unix::fs::symlink(
        home.path().join("dotfiles/claude.json"),
        home.path().join(".claude.json"),
    )
    .unwrap();
    let user = Location {
        scope: Scope::User,
        dir: home.path().to_path_buf(),
    };
    let error = plan(&user, &mode, &[Client::Claude], true).err().unwrap();
    assert!(error.to_string().contains("symbolic link"), "{error}");
    assert!(
        home.path()
            .join(".claude.json")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(read(&home, "dotfiles/claude.json"), CLAUDE);
    // A file that becomes a link after planning is refused at write time.
    let raced = TempDir::new().unwrap();
    write(&raced, ".claude.json", CLAUDE);
    let racing = Location {
        scope: Scope::User,
        dir: raced.path().to_path_buf(),
    };
    let planned = plan(&racing, &mode, &[Client::Claude], true).unwrap();
    write(&raced, "dotfiles/claude.json", CLAUDE);
    fs::remove_file(raced.path().join(".claude.json")).unwrap();
    std::os::unix::fs::symlink(
        raced.path().join("dotfiles/claude.json"),
        raced.path().join(".claude.json"),
    )
    .unwrap();
    assert!(planned.apply().is_err());
    assert_eq!(read(&raced, "dotfiles/claude.json"), CLAUDE);
    // A linked directory holds the real file: setup writes inside it.
    let linked = TempDir::new().unwrap();
    write(&linked, "dotfiles/codex/config.toml", CODEX);
    std::os::unix::fs::symlink(
        linked.path().join("dotfiles/codex"),
        linked.path().join(".codex"),
    )
    .unwrap();
    let codex = Location {
        scope: Scope::User,
        dir: linked.path().to_path_buf(),
    };
    plan(&codex, &mode, &[Client::Codex], true)
        .unwrap()
        .apply()
        .unwrap();
    assert!(read(&linked, "dotfiles/codex/config.toml").contains("http_headers_helper"));
}

#[cfg(unix)]
#[test]
fn a_failed_write_restores_the_files_already_written() {
    use std::os::unix::fs::PermissionsExt;
    let root = TempDir::new().unwrap();
    write(&root, ".mcp.json", CLAUDE);
    write(&root, ".codex/config.toml", CODEX);
    let planned = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &both(),
        true,
    )
    .unwrap();
    // Claude's file is written first; Codex's folder refuses the staged file.
    let codex = root.path().join(".codex");
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o555)).unwrap();
    let result = planned.apply();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_err());
    assert_eq!(read(&root, ".mcp.json"), CLAUDE);
    assert_eq!(read(&root, ".codex/config.toml"), CODEX);
}

#[cfg(unix)]
#[test]
fn hub_is_found_on_path_as_listed_and_only_when_executable() {
    use std::os::unix::fs::PermissionsExt;
    let dirs = TempDir::new().unwrap();
    let plain = dirs.path().join("plain");
    let bin = dirs.path().join("bin");
    fs::create_dir_all(&plain).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::write(plain.join("hub"), "").unwrap();
    fs::write(bin.join("hub"), "").unwrap();
    fs::set_permissions(bin.join("hub"), fs::Permissions::from_mode(0o755)).unwrap();
    let search = std::env::join_paths([
        PathBuf::from("bin"),
        dirs.path().join("missing"),
        plain,
        bin.clone(),
    ])
    .unwrap();
    // The relative entry, the missing directory and the non-executable file are skipped.
    assert_eq!(hub_on_path(Some(&search)), Some(bin.join("hub")));
    assert_eq!(hub_on_path(None), None);

    // An MCP server's image stands for the installation it came from.
    let image = bin.join(".hub-mcp").join("a".repeat(64)).join("hub");
    assert_eq!(installation(&image), Some(bin.join("hub")));
    assert_eq!(installation(&bin.join("hub")), Some(bin.join("hub")));
    assert_eq!(installation(&bin.join("hub-1a2b")), None);
    fs::remove_file(bin.join("hub")).unwrap();
    assert_eq!(installation(&image), None);
}

#[test]
fn user_entries_run_the_installed_hub_and_project_entries_run_it_from_path() {
    let installed = Path::new("/opt/acme/bin/hub");
    let home = TempDir::new().unwrap();
    let user = Location {
        scope: Scope::User,
        dir: home.path().to_path_buf(),
    };
    write(&home, ".claude.json", CLAUDE);
    let mode = Mode::Move(vec!["acme".into()]);
    let helper = |plan: &Plan| plan.changes[0].after["headersHelper"].clone();
    let found = plan_with(&user, &mode, &[Client::Claude], true, Some(installed)).unwrap();
    assert_eq!(helper(&found), json!("/opt/acme/bin/hub mcp auth headers"));
    assert!(entry::passthrough_target(&found.changes[0].after).is_some());
    assert!(!found.review().contains("not on PATH"));

    let root = TempDir::new().unwrap();
    write(&root, ".mcp.json", CLAUDE);
    let shared = plan_with(
        &project(&root),
        &mode,
        &[Client::Claude],
        true,
        Some(installed),
    )
    .unwrap();
    assert_eq!(helper(&shared), json!("hub mcp auth headers"));

    // Without hub on PATH, entries name it plainly and the review says so.
    let missing = plan_with(&user, &mode, &[Client::Claude], true, None).unwrap();
    assert_eq!(helper(&missing), json!("hub mcp auth headers"));
    assert!(missing.review().contains("hub is not on PATH"));
    assert_eq!(missing.json(false)["hub_on_path"], false);
}

#[test]
fn the_review_names_each_agents_own_login_and_never_a_hub_login() {
    let root = TempDir::new().unwrap();
    write(&root, ".mcp.json", CLAUDE);
    write(&root, ".codex/config.toml", CODEX);
    let mut planned = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &both(),
        true,
    )
    .unwrap();
    planned.moved_port = Some(4900);
    let review = planned.review();
    let json = planned.json(false).to_string();
    let sign_in = planned.sign_in(Switch::ToHub);
    for shown in [&review, &json, &sign_in.to_string()] {
        assert!(!shown.contains("hub mcp auth login"), "{shown}");
    }
    assert!(review.contains("codex mcp login acme"), "{review}");
    assert!(review.contains("/mcp in Claude Code"), "{review}");
    assert!(review.contains("Setup does not log in"), "{review}");
    assert!(review.contains("port 4900"), "{review}");
    assert_eq!(sign_in["mode"], "one");
    assert_eq!(sign_in["steps"][1]["instruction"], "codex mcp login acme");
}

#[test]
fn planning_writes_nothing_and_a_changed_file_refuses_apply() {
    let root = TempDir::new().unwrap();
    write(&root, ".mcp.json", CLAUDE);
    let planned = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &[Client::Claude],
        true,
    )
    .unwrap();
    assert_eq!(read(&root, ".mcp.json"), CLAUDE);
    let review = planned.review();
    assert!(
        review.contains("acme") && review.contains("hub mcp auth headers"),
        "{review}"
    );
    assert_eq!(planned.json(false)["applied"], false);
    write(&root, ".mcp.json", r#"{"mcpServers":{}}"#);
    assert!(planned.apply().is_err());
    assert_eq!(read(&root, ".mcp.json"), r#"{"mcpServers":{}}"#);
}

#[test]
fn managed_entries_refuse_auth_setup_without_changing_files() {
    let root = TempDir::new().unwrap();
    write(&root, ".mcp.json", CLAUDE);
    let receipts = ".hub/local/agent-config/receipts.json";
    write(
        &root,
        receipts,
        r#"{"schema_version":1,"next_sequence":1,"entries":{".mcp.json|mcpServers|acme":{"destination":".mcp.json","format":"json","key":["mcpServers"],"alias":"acme","server":"acme","surfaces":["claude","copilot-cli"],"value":{},"identity":"","catalog":"","operation":""}}}"#,
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            root.path().join(receipts),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let lock = read(&root, receipts);
    let error = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &[Client::Claude],
        true,
    )
    .err()
    .unwrap();
    let message = error.to_string();
    assert!(
        message.contains("its definition was not found"),
        "{message}"
    );
    assert!(message.contains("--agent-config"), "{message}");
    assert_eq!(read(&root, ".mcp.json"), CLAUDE);
    assert_eq!(read(&root, receipts), lock);
}

#[test]
fn entries_that_cannot_move_are_refused_or_skipped() {
    let root = TempDir::new().unwrap();
    write(&root, ".mcp.json", CLAUDE);
    let local = plan(
        &project(&root),
        &Mode::Move(vec!["local".into()]),
        &[Client::Claude],
        true,
    );
    assert!(local.is_err());
    let missing = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &[Client::Codex],
        true,
    );
    assert!(missing.is_err());
    let skipped = plan(
        &project(&root),
        &Mode::Move(vec!["acme".into()]),
        &both(),
        false,
    )
    .unwrap();
    assert_eq!(skipped.changes.len(), 1);
}

#[test]
fn json_and_noninteractive_runs_refuse_to_write_without_yes() {
    let root = TempDir::new().unwrap();
    write(&root, ".mcp.json", CLAUDE);
    let args = AuthSetup {
        server: Some("acme".into()),
        name: None,
        agent: vec![Client::Claude],
        remove: false,
        dry_run: false,
        yes: false,
        selection: crate::integrations::mcp_options::AuthSelection {
            project: Some(root.path().to_path_buf()),
            scope: None,
            json: true,
        },
    };
    assert!(run(&args, None).is_err());
    assert_eq!(read(&root, ".mcp.json"), CLAUDE);
    run(
        &AuthSetup {
            dry_run: true,
            ..args.clone()
        },
        None,
    )
    .unwrap();
    assert_eq!(read(&root, ".mcp.json"), CLAUDE);
    run(&AuthSetup { yes: true, ..args }, None).unwrap();
    assert!(entry::passthrough_target(&claude_json(&root)["mcpServers"]["acme"]).is_some());
}
