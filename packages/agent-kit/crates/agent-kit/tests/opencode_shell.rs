#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    approval::{Choice, Context, Grants, Queue, Request, Review},
    config::{Layer, Settings},
    definitions::{Effect, Resource},
    policy::Source,
    tools::shell::{Dialect, Input, Plan, Resolve, Scope, scan},
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

fn plan(source: &str, root: &Path) -> Plan {
    let scope = Scope {
        location: root,
        home: root,
        worktree: None,
    };
    Input::parse(json!({"command":source}))
        .expect("tool arguments")
        .prepare(&scope, Dialect::Bash, |path, _| Ok(path.into()))
        .expect("absolute fixture")
}

fn settings(rules: &Value) -> Settings {
    let text = json!({"permissions":rules}).to_string();
    let layer = Layer::parse(Source::Global, &text).expect("rules");
    Settings::with_builtin_roles([layer]).expect("build agent")
}

fn context(settings: &Settings) -> Context<'_> {
    Context {
        settings,
        home: "/home",
        fallback: Effect::Allow,
    }
}

fn review<'a>(queue: &mut Queue<'a>, settings: &Settings, plan: &'a Plan) -> Review {
    let request = Request {
        agent: "build",
        session: "s",
        checks: plan.checks(),
    };
    queue
        .review(&context(settings), request)
        .expect("valid plan")
}

#[test]
fn api_shell_proposals_stop_at_the_method_or_operation() {
    let root = tempfile::tempdir().unwrap();
    for (source, expected) in [
        ("opencode api get /api/info", Some("opencode api get *")),
        (
            "opencode api post /api/session",
            Some("opencode api post *"),
        ),
        (
            "opencode api session.list",
            Some("opencode api session.list *"),
        ),
        ("opencode api", None),
        ("opencode api 'x*'", None),
    ] {
        let request = plan(source, root.path());
        let checks = request.checks();
        let shell = checks.iter().find(|check| check.action == "shell").unwrap();
        assert_eq!(shell.remember, expected);
    }
}

#[test]
fn shell_operators_split_only_outside_quotes() {
    for dialect in [
        Dialect::Bash,
        Dialect::Zsh,
        Dialect::Posix,
        Dialect::PowerShell,
    ] {
        let list = scan(
            "echo 'hint | a; b' && git status --short | head -1\npwd",
            dialect,
        )
        .unwrap();
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].words, ["echo", "hint | a; b"]);
        assert_eq!(list[1].source, "git status --short");
        assert_eq!(list[3].words, ["pwd"]);
    }
    let list = scan(
        "Write-Output 'it''s ok'; Get-ChildItem",
        Dialect::PowerShell,
    )
    .unwrap();
    assert_eq!(list[0].words[1], "it's ok");
    assert_eq!(
        scan("echo a\\ b", Dialect::Bash).unwrap()[0].words[1],
        "a b"
    );
    for source in [
        "echo ok &&",
        "eval input",
        "echo 'unterminated",
        "echo $(date)",
        "$program arg",
        "tool > out",
        "cd dir; cat ./file",
        "cd dir && pwd || cat ./file",
        "cd dir && echo ok\ncat ./file",
    ] {
        assert!(scan(source, Dialect::Bash).is_none());
    }
}

#[test]
fn plans_use_resolved_directories_and_keep_the_program_and_script_separate() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    let external = root.path().join("extra");
    let scope = Scope {
        location: &work,
        worktree: None,
        home: root.path(),
    };
    let source = "cd ~/extra && cat ./notes";
    let mut paths = Vec::new();
    let input = Input::parse(json!({"command":source,"workdir":"docs"})).unwrap();
    let plan = input
        .prepare(&scope, Dialect::Bash, |path, kind| {
            paths.push(path.to_owned());
            if kind == Resolve::Argument {
                return Ok(external.clone());
            }
            Ok(path.into())
        })
        .unwrap();
    assert_eq!(paths[0], work.join("docs"));
    assert_eq!(paths[1], external);
    assert_eq!(paths[2], external.join("notes"));
    let checks = plan.checks();
    assert_eq!(checks[0].action, "external_directory");
    assert!(matches!(
        checks.last().unwrap().resource,
        Resource::Literal("cat ./notes")
    ));
    let mut command = std::process::Command::new("selected-shell");
    command.arg("-c");
    plan.configure(&mut command);
    assert_eq!(command.get_current_dir(), Some(work.join("docs").as_path()));
    assert_eq!(command.get_args().nth(1).unwrap(), source);
    assert_eq!(plan.timeout(), Some(Duration::from_secs(120)));
}

#[test]
fn every_subcommand_is_reviewed_and_saved_prefixes_are_project_scoped() {
    let root = tempfile::tempdir().unwrap();
    let first = plan("git status --short", root.path());
    let follow = plan("git status", root.path());
    let batch = plan("git status && git clean -n", root.path());
    let rules = settings(&json!([
        {"action":"shell","resource":"*","effect":"ask"},
        {"action":"shell","resource":"git clean *","effect":"deny"}
    ]));
    let mut queue = Queue::open("p", Grants::new("p").unwrap()).unwrap();
    let Review::Ask(ticket) = review(&mut queue, &rules, &first) else {
        panic!();
    };
    let request = queue.pending(&ticket).unwrap();
    assert_eq!(request.checks[0].remember, Some("git status *"));
    queue
        .reply(&context(&rules), &ticket, Choice::Always, |_, _| Ok(()))
        .unwrap();
    assert!(matches!(review(&mut queue, &rules, &follow), Review::Allow));
    assert!(matches!(review(&mut queue, &rules, &batch), Review::Deny));
}

#[test]
fn unparsed_commands_require_once_only_review_and_recheck_denials_on_reply() {
    let root = tempfile::tempdir().unwrap();
    let source = plan("git status && eval input", root.path());
    let allow = settings(&json!([{"action":"shell","resource":"*","effect":"allow"}]));
    let deny = settings(&json!([{"action":"shell","resource":"git clean *","effect":"deny"}]));
    let mut queue = Queue::open("p", Grants::new("p").unwrap()).unwrap();
    let Review::Ask(ticket) = review(&mut queue, &allow, &source) else {
        panic!();
    };
    let request = queue.pending(&ticket).unwrap();
    assert!(matches!(request.checks[0].resource, Resource::AnyDirectory));
    assert!(matches!(
        request.checks[1].resource,
        Resource::UnparsedCommand("git status && eval input")
    ));
    assert!(
        queue
            .reply(&context(&allow), &ticket, Choice::Always, |_, _| panic!())
            .is_err()
    );
    let settlement = queue
        .reply(&context(&deny), &ticket, Choice::Once, |_, _| panic!())
        .unwrap();
    assert_eq!(settlement.effect, Effect::Deny);
    assert!(matches!(review(&mut queue, &deny, &source), Review::Deny));
    let restricted =
        settings(&json!([{"action":"external_directory","resource":"/private/*","effect":"deny"}]));
    assert!(matches!(
        review(&mut queue, &restricted, &source),
        Review::Deny
    ));
}

#[test]
fn approved_literal_prefixes_never_authorize_dynamic_syntax() {
    let root = tempfile::tempdir().unwrap();
    let first = plan("git status", root.path());
    let dynamic = plan("git status $(date)", root.path());
    let ask = settings(&json!([{"action":"shell","resource":"*","effect":"ask"}]));
    let mut queue = Queue::open("p", Grants::new("p").unwrap()).unwrap();
    let Review::Ask(ticket) = review(&mut queue, &ask, &first) else {
        panic!();
    };
    queue
        .reply(&context(&ask), &ticket, Choice::Always, |_, _| Ok(()))
        .unwrap();
    let Review::Ask(ticket) = review(&mut queue, &ask, &dynamic) else {
        panic!();
    };
    let settlement = queue
        .reply(&context(&ask), &ticket, Choice::Once, |_, _| panic!())
        .unwrap();
    assert_eq!(settlement.effect, Effect::Allow);
}

#[cfg(feature = "relay")]
#[path = "fixtures/service.rs"]
mod service;

#[cfg(feature = "relay")]
#[test]
fn background_launch_preserves_host_scope_and_omits_an_unspecified_timeout() {
    use canonic_agent_kit::opencode::api::{Api, Response};
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let scope = Scope {
        location: path,
        home: path,
        worktree: None,
    };
    let source = "git status";
    let background = Input::parse(json!({"command":source,"background":true}))
        .unwrap()
        .prepare(&scope, Dialect::Posix, |path, _| Ok(path.into()))
        .unwrap();
    assert_eq!(background.timeout(), None);
    let doc = service::schema(&[("shell.create", "post", "/api/shell", "location", true, 200)]);
    let api = Api::discover(&doc).unwrap();
    let location=api.location(Some(path.to_str().unwrap()),|_|Ok(Response{
        status:200,body:Some(json!({"directory":path,"project":{"id":"p","directory":path,"canonical":path}}))
    })).unwrap();
    assert!(
        background
            .start(&location, |_| false, |_| panic!())
            .is_err()
    );
    let receipt = background
        .start(
            &location,
            |_| true,
            |request| {
                assert_eq!(request.body, Some(json!({"command":source,"cwd":path})));
                Ok(Response {
                    status: 200,
                    body: Some(json!({"location":{"directory":path},
            "data":{"id":"sh_demo","command":source,"cwd":path,"status":"running"}})),
                })
            },
        )
        .unwrap();
    assert_eq!(receipt.id(), "sh_demo");
}
