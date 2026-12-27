//! The user decides once whether new checkouts run a project's hook commands,
//! in a terminal or in an MCP form. Nothing runs or is created before that.

use super::*;

const QUESTION: &str = "Run these commands in new checkouts?";
/// Keys for the terminal question, which starts on Cancel.
const CANCEL: &str = "\\r";
const SKIP: &str = "\\x1b[B\\r";
const RUN: &str = "\\x1b[B\\x1b[B\\r";

/// Gives the project one checkout hook, which leaves `marker` in the checkout.
fn configure(manager: &Manager, marker: &str) {
    declare(manager, &["/usr/bin/touch", marker]);
}

fn declare(manager: &Manager, command: &[&str]) {
    let recipe = json!({"version":2,"hooks":{"after_checkout":[
        {"id":"install","action":"command","command":command}
    ]}});
    fs::write(manager.project.join("hub.yml"), recipe.to_string()).unwrap();
}

fn fixture() -> Manager {
    let manager = Manager::new();
    configure(&manager, "first-marker");
    fs::write(manager.project.join(".gitignore"), "hub.local.yml\n.hub/\n").unwrap();
    git::initialize_using(&manager.project, || Command::new("git"));
    manager
}

/// Hub's JSON reply without a terminal, whether or not it succeeds.
fn reply(manager: &Manager, args: &[&str]) -> Value {
    let output = command(&manager.root).args(args).output().unwrap();
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Creates `name` without a terminal and waits for a checkout Hub accepted.
fn create(manager: &Manager, name: &str) -> Value {
    let reply = reply(manager, &["workspace", "create", name, "--from", "HEAD"]);
    git::settled(manager, reply)
}

fn in_terminal(manager: &Manager, keys: &str, args: &[&str]) -> (i32, String) {
    let home = manager.temp().join("terminal-home");
    fs::create_dir_all(&home).unwrap();
    crate::setup::confirm_path_in_terminal_with(
        &manager.project,
        &home,
        keys,
        args,
        QUESTION,
        |command| {
            command
                .env_remove("_HUB_SESSION_OWNER")
                .envs(scope_env(&manager.root));
        },
    )
}

fn checkout(manager: &Manager, name: &str) -> PathBuf {
    manager.project.with_file_name(format!("project-{name}"))
}

fn hook(created: &Value) -> &Value {
    &created["data"]["workspace"]["hooks"]["after_checkout"][0]
}

#[test]
fn a_terminal_approval_lasts_until_the_command_changes() {
    let manager = fixture();
    let refused = create(&manager, "refused");
    assert_eq!(
        refused["error"]["code"], "hook_approval_required",
        "{refused}"
    );
    let context = &refused["error"]["context"];
    assert_eq!(
        context["hooks"],
        json!([{"id":"install","command":["/usr/bin/touch","first-marker"]}])
    );
    assert_eq!(context["next"]["actor"], "user", "{refused}");
    assert!(!checkout(&manager, "refused").exists());
    let disabled = |manager: &Manager| {
        reply(manager, &["config", "check"])["data"]["disabled_command_hooks"].clone()
    };
    assert_eq!(disabled(&manager), 1);

    // Enter alone cancels the request and answers nothing.
    let (status, output) = in_terminal(
        &manager,
        CANCEL,
        &["workspace", "create", "cancelled", "--from", "HEAD"],
    );
    assert_eq!(status, 130, "{output}");
    assert!(output.contains("Nothing was changed."), "{output}");
    assert!(!checkout(&manager, "cancelled").exists());
    assert_eq!(
        create(&manager, "cancelled")["error"]["code"],
        "hook_approval_required"
    );

    // One answer covers every workspace of the request.
    let (status, output) = in_terminal(
        &manager,
        RUN,
        &["workspace", "create", "one", "two", "--from", "HEAD"],
    );
    assert_eq!(status, 0, "{output}");
    assert!(
        output.contains("install: /usr/bin/touch first-marker"),
        "{output}"
    );
    for name in ["one", "two"] {
        assert!(
            checkout(&manager, name).join("first-marker").exists(),
            "{name}"
        );
    }
    assert_eq!(disabled(&manager), 0);

    configure(&manager, "second-marker");
    let changed = create(&manager, "changed");
    assert_eq!(
        changed["error"]["context"]["hooks"][0]["command"],
        json!(["/usr/bin/touch", "second-marker"]),
        "{changed}"
    );
    assert!(!checkout(&manager, "changed").exists());
    // The first command keeps its answer, which needs no terminal.
    configure(&manager, "first-marker");
    let restored = create(&manager, "restored");
    assert_eq!(hook(&restored)["status"], "completed", "{restored}");
}

#[test]
fn declined_commands_are_skipped_visibly_until_the_user_approves_them() {
    let manager = fixture();
    assert_eq!(
        reply(&manager, &["hook", "approve"])["error"]["code"],
        "hook_approval_required"
    );
    let (status, output) = in_terminal(
        &manager,
        SKIP,
        &["workspace", "create", "declined", "--from", "HEAD"],
    );
    assert_eq!(status, 0, "{output}");
    assert!(
        output.contains("Skipped checkout hooks the user hasn't approved: install."),
        "{output}"
    );
    let quiet = create(&manager, "quiet");
    assert_eq!(quiet["data"]["preparation"]["outcome"], "ready", "{quiet}");
    assert_eq!(hook(&quiet)["status"], "skipped", "{quiet}");
    assert!(hook(&quiet)["reason"].is_string(), "{quiet}");
    let next = hook(&quiet)["next_action"]["command"].as_str().unwrap();
    assert!(next.ends_with(" hook approve"), "{quiet}");
    for name in ["declined", "quiet"] {
        assert!(!checkout(&manager, name).join("first-marker").exists());
    }

    let outcome =
        |manager: &Manager| reply(manager, &["hook", "approve"])["data"]["outcome"].clone();
    assert_eq!(outcome(&manager), "declined");
    let (status, output) = in_terminal(&manager, RUN, &["hook", "approve"]);
    assert_eq!(status, 0, "{output}");
    assert_eq!(outcome(&manager), "approved");
    let approved = create(&manager, "approved");
    assert_eq!(hook(&approved)["status"], "completed", "{approved}");
}

/// A blocked checkout repeats the command it recorded, so that is the one to
/// ask about after the project changes its hooks.
#[test]
fn preparing_again_asks_about_the_recorded_command() {
    let manager = fixture();
    let recorded = "test -e ../unblocked && touch first-marker";
    declare(&manager, &["/bin/sh", "-c", recorded]);
    let local = manager.project.join("hub.local.yml");
    fs::write(&local, "version: 2\nhooks: {allow_commands: true}\n").unwrap();
    let blocked = create(&manager, "blocked");
    assert_eq!(
        blocked["data"]["preparation"]["outcome"], "blocked",
        "{blocked}"
    );
    fs::remove_file(local).unwrap();
    configure(&manager, "second-marker");

    let prepare = |arguments: &[&str]| {
        let command = ["workspace", "prepare", "-w", "blocked"];
        reply(&manager, &[command.as_slice(), arguments].concat())
    };
    // A request that cannot continue the checkout is refused without asking.
    let operation = blocked["data"]["operation"]["id"].as_str().unwrap();
    let stale = prepare(&["--operation", operation, "--generation", &fresh_id()]);
    assert_eq!(stale["error"]["code"], "stale_operation", "{stale}");
    let revised = prepare(&["--from", "HEAD"]);
    assert_eq!(revised["error"]["code"], "preparation_blocked", "{revised}");

    let refused = prepare(&[]);
    let context = &refused["error"]["context"];
    assert_eq!(
        context["hooks"][0]["command"],
        json!(["/bin/sh", "-c", recorded]),
        "{refused}"
    );
    let workspace = blocked["data"]["workspace"]["id"].as_str().unwrap();
    let next = context["next"]["command"].as_str().unwrap();
    assert!(
        next.ends_with(&format!(" workspace prepare -w {workspace}")),
        "{refused}"
    );

    fs::write(manager.project.with_file_name("unblocked"), "").unwrap();
    let (status, output) = in_terminal(&manager, RUN, &["workspace", "prepare", "-w", workspace]);
    assert_eq!(status, 0, "{output}");
    assert!(output.contains(recorded), "{output}");
    assert!(
        checkout(&manager, "blocked").join("first-marker").exists(),
        "{output}"
    );
}

#[test]
fn an_mcp_host_asks_once_and_only_an_explicit_choice_counts() {
    let manager = fixture();
    let arguments = |name: &str| json!({"name":name,"from":"HEAD"});
    let mut plain = mcp::Client::start(&manager.root, &manager.project, json!({}));
    let refused = plain.call("workspace_create", arguments("asked"));
    assert_eq!(
        refused["error"]["code"], "hook_approval_required",
        "{refused}"
    );
    assert!(plain.close().success());

    let mut client = mcp::Client::start(
        &manager.root,
        &manager.project,
        json!({"elicitation":{"form":{}}}),
    );
    // A host can decline or cancel without showing the form.
    for action in ["decline", "cancel"] {
        let id = client.request("workspace_create", arguments("asked"));
        let form = client.recv();
        assert_eq!(form["method"], "elicitation/create", "{form}");
        let message = form["params"]["message"].as_str().unwrap();
        assert!(
            message.contains("install: /usr/bin/touch first-marker"),
            "{message}"
        );
        client.answer(&form, action);
        let refused = client.result(id);
        assert_eq!(
            refused["error"]["code"], "hook_approval_required",
            "{refused}"
        );
    }
    assert!(!checkout(&manager, "asked").exists());

    let id = client.request("workspace_create", arguments("asked"));
    let form = client.recv();
    client.send(&json!({"jsonrpc":"2.0","id":form["id"],
        "result":{"action":"accept","content":{"commands":"run"}}}));
    let created = git::settled(&manager, client.result(id));
    assert_eq!(hook(&created)["status"], "completed", "{created}");
    let repeated = client.call("workspace_create", arguments("repeated"));
    let repeated = git::settled(&manager, repeated);
    assert_eq!(hook(&repeated)["status"], "completed", "{repeated}");
    assert!(client.close().success());
}

#[test]
fn an_answer_covers_only_the_commands_its_form_showed() {
    let manager = fixture();
    let mut client = mcp::Client::launch_command(
        &manager.root,
        &manager.project,
        Command::new(env!("CARGO_BIN_EXE_hub")),
    );
    let call = json!({"name":"workspace_create","arguments":{"name":"modern","from":"HEAD"}});
    let asked = client.modern("tools/call", call.clone());
    configure(&manager, "second-marker");
    let answer = |asked: &Value, choice: &str| {
        let mut call = call.clone();
        call["requestState"] = asked["result"]["requestState"].clone();
        call["inputResponses"] =
            json!({"selection":{"action":"accept","content":{"commands":choice}}});
        call
    };
    let again = client.modern("tools/call", answer(&asked, "skip"));
    let message = again["result"]["inputRequests"]["selection"]["params"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("the changed command needs its own answer: {again}"));
    assert!(message.contains("second-marker"), "{message}");
    assert!(!checkout(&manager, "modern").exists());
    let created = client.modern("tools/call", answer(&again, "run"));
    let created = git::settled(&manager, created["result"]["structuredContent"].clone());
    assert_eq!(hook(&created)["status"], "completed", "{created}");
    assert!(
        checkout(&manager, "modern").join("second-marker").exists(),
        "{created}"
    );
    assert!(client.close().success());
}
