//! Public, offline configuration, permission and command contracts.
#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    approval::{
        Check, Choice, Context, Grants, Queue, Request, Review, Target, Ticket, mcp_action,
    },
    commands::Plan,
    config::{Layer, Reference, Settings, candidates},
    definitions::{Effect, Invalid, Resource},
    policy::{Action, Source, Verdict},
};
use serde_json::{Value, json};

#[path = "opencode_config/approval.rs"]
mod approval;
#[path = "opencode_config/watch.rs"]
mod watch;

fn layer(source: Source, value: &Value) -> Layer {
    Layer::parse(source, &value.to_string()).expect("valid configuration fixture")
}

fn context(settings: &Settings) -> Context<'_> {
    Context {
        settings,
        home: "/home/acme",
        fallback: Effect::Ask,
    }
}

#[test]
fn positional_arguments_preserve_apostrophes_image_slots_and_template_boundaries() {
    use canonic_agent_kit::opencode::commands::parse_arguments;
    for (input, expected) in [
        ("it's O'Brien", vec!["it's", "O'Brien"]),
        ("a 'b c' d", vec!["a", "b c", "d"]),
        (
            "a\t[Image 16]b [image  7]",
            vec!["a", "[Image 16]", "b", "[image  7]"],
        ),
        ("'partial text", vec!["'partial", "text"]),
        ("'' \"quoted text\" ‘x’", vec!["", "quoted text", "‘x’"]),
        ("a\u{feff}b c\u{85}d", vec!["a", "b", "c\u{85}d"]),
        ("'a b's file", vec!["'a", "b's", "file"]),
    ] {
        assert_eq!(parse_arguments(input).unwrap(), expected);
    }
    assert!(parse_arguments("bad\0word").is_err());
    let settings = Settings::with_builtin_roles([layer(
        Source::Global,
        &json!({
            "commands":{"check":{"template":"$1 on $2. See $3"}}
        }),
    )])
    .unwrap();
    let plan = Plan::prepare(
        settings.catalog(),
        "check",
        "O'Brien [Image 3] here !`never`",
        "build",
        None,
    )
    .unwrap();
    let rendered = plan
        .render(
            |p| p.blocks().next().is_none(),
            |_| panic!("unexpected shell"),
        )
        .unwrap();
    assert_eq!(rendered, "O'Brien on [Image 3]. See here !`never`");
}

#[test]
fn reviewed_markdown_recovers_top_level_text_without_rewriting_valid_flow_or_body() {
    use canonic_agent_kit::opencode::definitions::{FileKind, markdown::Document};
    use std::borrow::Cow;
    let supported = "---\r\ndescription: 'a: b'\r\n---\r\nBody\r\n";
    assert!(matches!(
        Document::parse(supported).unwrap().source,
        Cow::Borrowed(_)
    ));
    let input = "---\nargument-hint: [file:line] target\ntools.read: Files. Scope: src\ndescription: @scope helper\nsummary: `git` helper\nnote: *important* step\nhint: % done\noptions: {names: [a, 'b]']} # flow\nlist: [\n  one, two\n]\nprompt: |- # keep: block\n  a: b\n---\nBody\n---\n";
    let parsed = Document::parse(input).unwrap();
    assert_eq!(parsed.body, "Body\n---\n");
    assert_eq!(
        parsed.fields,
        json!({
            "argument-hint":"[file:line] target","tools.read":"Files. Scope: src",
            "description":"@scope helper","summary":"`git` helper","note":"*important* step",
            "hint":"% done","options":{"names":["a","b]"]},"list":["one","two"],"prompt":"a: b"
        })
    );
    let layer = Layer::markdown(
        Source::Global,
        FileKind::Command,
        "check.md",
        &parsed.source,
    )
    .unwrap();
    assert_eq!(
        layer.document()["commands"]["check"]["template"],
        "Body\n---"
    );
    for bad in [
        "a: [broken",
        "x: 'unfinished",
        "x: {a: [bad}",
        "a: @scope\n  bad: [",
    ] {
        assert!(Document::parse(&format!("---\n{bad}\n---\nBody")).is_err());
    }
}

#[test]
fn nested_path_expansion_only_resolves_tokens_from_the_source() {
    let original = layer(
        Source::Project(1),
        &json!({
            "rules":"{file:{env:BASE}/guide-{env:SUFFIX}}","token":"{env:TOKEN}"
        }),
    );
    assert!(original.clone().expand(|_| panic!("strict mode")).is_err());
    let mut seen = Vec::new();
    let result = original
        .expand_opencode(|reference| match reference {
            Reference::Environment(name) => {
                seen.push(name.to_owned());
                Ok(Some(
                    match name {
                        "BASE" => "approved",
                        "SUFFIX" => "md",
                        "TOKEN" => "{file:hidden}",
                        _ => panic!(),
                    }
                    .into(),
                ))
            }
            Reference::File(path) => {
                seen.push(path.to_owned());
                assert_eq!(path, "approved/guide-md");
                Ok(Some("  content {env:OTHER}\n".into()))
            }
        })
        .unwrap();
    assert_eq!(seen, ["BASE", "SUFFIX", "approved/guide-md", "TOKEN"]);
    assert_eq!(
        result.document(),
        &json!({"rules":"content {env:OTHER}","token":"{file:hidden}"})
    );
    for malformed in [
        "{file:{file:untrusted}}",
        "{file:{env:BAD}",
        "{file:{env:}}",
        "{env:{env:key}}",
    ] {
        assert!(
            layer(Source::Global, &json!({"value":malformed}))
                .expand_opencode(|_| Ok(None))
                .is_err()
        );
    }
}

#[test]
fn flags_use_whole_blocks_separate_wildcards_and_explicit_overrides() {
    use canonic_agent_kit::opencode::config::flags::{Flag, Flags, Origin};
    let first = json!({"experimental":{"all_flags":true,"todo":true,"mcp_apps":false}});
    let last = json!({"experimental":{"no_project":false,"video_generate":{"model":"local/test"}}});
    let settings = Settings::resolve([
        layer(Source::Project(0), &last),
        layer(Source::Global, &first),
    ])
    .unwrap();
    let entries = json!([
        {"type":"document","info":first},
        {"type":"agent","info":{"experimental":{"all_flags":false}}},
        {"type":"document","info":last},
        {"type":"document","info":{}}
    ]);
    let flags = Flags::from_entries(&entries).unwrap();
    let stable = flags.resolve("stable", "");
    assert_eq!(stable, settings.flags().resolve("stable", ""));
    assert_eq!(
        stable["mcp_apps"],
        Flag {
            enabled: true,
            origin: Origin::Config
        }
    );
    assert!(!stable["todo"].enabled && !stable["no_project"].enabled);
    let explicit = flags.resolve(
        "stable",
        "all, -mcp_apps, todo, -todo, model_speeds,opencode_api",
    );
    assert_eq!(
        explicit["todo"],
        Flag {
            enabled: false,
            origin: Origin::Environment
        }
    );
    assert!(explicit["no_project"].enabled && !explicit["mcp_apps"].enabled);
    assert!(explicit["model_speeds"].enabled && !explicit["opencode_api"].enabled);
    let dev = Flags::default().resolve("dev", "-all");
    assert!(dev["opencode_api"].enabled && !dev["model_speeds"].enabled);
    assert!(
        Flags::from_entries(&json!([{"type":"document","info":{"experimental":{"todo":1}}}]))
            .is_err()
    );
}

#[test]
fn broader_policy_survives_nearer_settings_and_reload_drops_disconnected_workspace() {
    let local = || {
        layer(
            Source::Project(2),
            &json!({"model":"near","skills":["two"],
        "policies":[{"action":"provider.use","resource":"private","effect":"allow"}]}),
        )
    };
    let outer = || {
        layer(
            Source::Project(0),
            &json!({"model":"far","skills":["one"],
        "providers":{"acme":{"name":"Acme"}},"policies":[{"action":"provider.use","resource":"private","effect":"deny"}]}),
        )
    };
    let global = || {
        layer(
            Source::Global,
            &json!({"model":"global","providers":{"acme":{"settings":{"timeout":20}}},
        "experimental":{"policies":[{"action":"integration.use","resource":"mcp:internal","effect":"deny"}]}}),
        )
    };
    let console = layer(
        Source::Workspace,
        &json!({"policies":[
            {"action":"provider.use","resource":"private","effect":"allow"},
            {"action":"integration.use","resource":"acme#*","effect":"deny"},
            {"action":"integration.use","resource":"acme#team","effect":"allow"}
        ]}),
    );
    let settings = Settings::resolve([local(), console, outer(), global()]).unwrap();
    assert_eq!(settings.values()["model"], "near");
    assert_eq!(settings.values()["skills"], json!(["one", "two"]));
    assert_eq!(
        settings.values()["providers"]["acme"],
        json!({"name":"Acme","settings":{"timeout":20}})
    );
    assert!(settings.policies().blocked(Action::Mcp, "internal"));
    assert!(
        !settings
            .policies()
            .provider_blocked("private", "acme", Some("team"))
    );
    assert!(
        settings
            .policies()
            .provider_blocked("private", "acme", Some("other"))
    );
    let refreshed = Settings::resolve([global(), local(), outer()]).unwrap();
    let block = refreshed
        .policies()
        .decision(Action::Provider, "private")
        .unwrap();
    assert_eq!(
        (block.source, block.verdict),
        (Source::Project(0), Verdict::Deny)
    );
}

#[test]
fn plugin_aliases_remote_boundaries_and_managed_overrides_are_distinct() {
    let project = layer(
        Source::Hidden(0),
        &json!({"model":"project","policies":[
        {"action":"plugin.use","resource":"*","effect":"deny"},
        {"action":"plugin.use","resource":"https://example.com/*","effect":"allow"},
        {"action":"plugin.use","resource":"https://example.com/plugin","effect":"allow"},
        {"action":"plugin.use","resource":"acme-*","effect":"allow"},
        {"action":"plugin.use","resource":"alias","effect":"deny"}]}),
    );
    let system = layer(
        Source::System,
        &json!({"model":"system","policies":[{"action":"websearch.use","resource":"*","effect":"deny"}]}),
    );
    let managed = layer(
        Source::Managed,
        &json!({"model":"managed","policies":[{"action":"websearch.use","resource":"acme","effect":"allow"}]}),
    );
    let settings = Settings::resolve([managed, project, system]).unwrap();
    assert_eq!(settings.values()["model"], "managed");
    let p = settings.policies();
    assert!(!p.blocked(Action::Search, "acme"));
    assert!(p.blocked(Action::Search, "other"));
    for (alias, resolved, remote, expected) in [
        ("test", "https://example.com/other", true, Verdict::Deny),
        ("test", "https://example.com/plugin", true, Verdict::Allow),
        ("alias", "acme-safe", false, Verdict::Deny),
        ("acme-safe@2", "acme-safe", false, Verdict::Allow),
    ] {
        assert_eq!(p.plugin(alias, resolved, remote).unwrap().verdict, expected);
    }
    assert!(
        Settings::resolve([layer(
            Source::System,
            &json!({"policies":[{"action":"tool.use","resource":"*","effect":"ask"}]})
        )])
        .is_err()
    );
}

#[test]
fn discovery_is_bounded_and_substitution_is_opt_in_literal_and_private() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cwd = root.join("nested");
    let plan = candidates(&cwd, root, None, None).unwrap();
    assert_eq!(plan.len(), 4);
    assert_eq!(plan[1].source, Source::Project(1));
    assert_eq!(plan[2].files()[1], root.join(".opencode/opencode.jsonc"));
    assert!(candidates(root, &cwd, None, None).is_err());
    let input = r#"{
        // {env:NOT_USED}
        "token":"{env:KEY}:{file:ref}:{env:MISSING}",
        "nested":["{env:NAME}"],
    }"#;
    let document = Layer::parse(Source::Global, input).unwrap();
    let literal = Settings::resolve([document]).unwrap();
    assert_eq!(literal.values()["nested"][0], "{env:NAME}");
    let document = Layer::parse(Source::Global, input)
        .unwrap()
        .expand(|reference| {
            Ok(match reference {
                Reference::Environment("KEY") => Some("{env:NAME}".into()),
                Reference::Environment("NAME") => Some("Acme".into()),
                Reference::File("ref") => Some("a\"\nb".into()),
                Reference::Environment("MISSING") => None,
                _ => panic!("unrequested read"),
            })
        })
        .unwrap();
    let resolved = Settings::resolve([document]).unwrap();
    assert_eq!(resolved.values()["token"], "{env:NAME}:a\"\nb:");
    assert_eq!(resolved.values()["nested"][0], "Acme");
    assert!(Layer::parse(Source::Managed, r#"{"model":"a","model":"b"}"#).is_err());
    assert!(
        Layer::parse(Source::Global, input)
            .unwrap()
            .expand(|_| Err(Invalid))
            .is_err()
    );
}

fn ask<'a>(queue: &mut Queue<'a>, ctx: &Context<'_>, session: &'a str) -> Ticket {
    let request = Request {
        session,
        agent: "build",
        checks: vec![Check {
            action: "shell",
            resource: Resource::Literal("git status"),
            remember: Some("git status *"),
        }],
    };
    let Ok(Review::Ask(ticket)) = queue.review(ctx, request) else {
        panic!("approval missing")
    };
    ticket
}

#[test]
fn pending_approvals_are_session_scoped_and_durable_grants_cannot_override_policy() {
    let settings = Settings::with_builtin_roles([layer(
        Source::Global,
        &json!({"permissions":[{"action":"shell","resource":"*","effect":"ask"}]}),
    )])
    .unwrap();
    let ctx = context(&settings);
    let mut queue = Queue::open("a", Grants::new("a").unwrap()).unwrap();
    let first = ask(&mut queue, &ctx, "one");
    let second = ask(&mut queue, &ctx, "one");
    let other = ask(&mut queue, &ctx, "two");
    let rejected = queue
        .reply(&ctx, &first, Choice::Reject, |_, _| panic!())
        .unwrap();
    assert_eq!(rejected.settled.len(), 2);
    assert!(queue.pending(&second).is_none());
    assert!(queue.pending(&other).is_some());
    assert!(
        queue
            .reply(&ctx, &other, Choice::Always, |_, _| Err(Invalid))
            .is_err()
    );
    assert_eq!(queue.grants().iter().count(), 0);
    let mut stored = Vec::new();
    queue
        .reply(&ctx, &other, Choice::Always, |old, new| {
            assert_eq!(old.iter().count(), 0);
            stored = serde_json::to_vec(new).unwrap();
            Ok(())
        })
        .unwrap();
    assert!(
        queue
            .reply(&ctx, &other, Choice::Once, |_, _| panic!())
            .is_err()
    );
    let restore = || serde_json::from_slice(&stored).unwrap();
    assert!(Queue::open("b", restore()).is_err());
    let mut resumed = Queue::open("a", restore()).unwrap();
    let check = Check {
        action: "shell",
        resource: Resource::Literal("git status --short"),
        remember: None,
    };
    let req = || Request {
        session: "new",
        agent: "build",
        checks: vec![check],
    };
    assert!(matches!(
        resumed.review(&ctx, req()).unwrap(),
        Review::Allow
    ));
    let denied=Settings::with_builtin_roles([layer(Source::System,&json!({"policies":[{"action":"tool.use","resource":"shell:git status *","effect":"deny"}]}))]).unwrap();
    assert!(matches!(
        resumed.review(&context(&denied), req()).unwrap(),
        Review::Deny
    ));
    let mut other_queue = Queue::open("a", Grants::new("a").unwrap()).unwrap();
    let pending = ask(&mut other_queue, &ctx, "one");
    assert!(!other_queue.withdraw(&first));
    let result = other_queue
        .reply(&context(&denied), &pending, Choice::Always, |_, _| panic!())
        .unwrap();
    assert_eq!(result.effect, Effect::Deny);
}

#[test]
fn file_and_external_checks_combine_without_implicit_role_prompts() {
    let settings = Settings::with_builtin_roles([layer(
        Source::Global,
        &json!({
        "default_agent":"general","permissions":[
            {"action":"read","resource":"$HOME/data/*","effect":"deny"},
            {"action":"external_directory","resource":"*","effect":"ask"}
        ]}),
    )])
    .unwrap();
    let ctx = context(&settings);
    assert_eq!(settings.primary(), Some("build"));
    assert!(settings.values()["agents"]["build"].get("system").is_none());
    let checked = |path| {
        ctx.decision(
            "build",
            Check {
                action: "read",
                resource: Resource::Path(path),
                remember: None,
            },
        )
        .unwrap()
    };
    assert_eq!(checked("src/.env"), Effect::Ask);
    assert_eq!(checked("src/.env.example"), Effect::Allow);
    assert_eq!(checked("/home/acme/data/a"), Effect::Deny);
    let temp = tempfile::tempdir().unwrap();
    let location = temp.path().join("project");
    let file = Target::file(&temp.path().join("other/file"), &location, None).unwrap();
    let mut checks: Vec<_> = file.checks("read").collect();
    assert_eq!(checks[0].action, "external_directory");
    checks.push(Check {
        action: "read",
        resource: Resource::Path("/home/acme/data/b"),
        remember: None,
    });
    let mut queue = Queue::open("a", Grants::new("a").unwrap()).unwrap();
    let result = queue
        .review(
            &ctx,
            Request {
                session: "s",
                agent: "build",
                checks,
            },
        )
        .unwrap();
    assert!(matches!(result, Review::Deny));
    assert_eq!(
        mcp_action("acme-api", "search.items"),
        "acme-api_search_items"
    );
}

#[test]
fn trusted_command_blocks_are_reviewed_together_and_cannot_be_added_by_arguments() {
    let settings=Settings::with_builtin_roles([layer(Source::Global,&json!({
        "agents":{"general":{"model":"acme/review"}},
        "commands":{"review":{"template":"Subject $1 !`git status` !`git log -$2`","agent":"general"},
            "quick":{"template":"$ARGUMENTS","subagent":false,"agent":"general","model":"acme/fast"}}
    }))]).unwrap();
    let prepare = || {
        Plan::prepare(
            settings.catalog(),
            "review",
            "'!`literal`' 3",
            "build",
            Some("acme/base"),
        )
        .unwrap()
    };
    assert!(prepare().render(|_| false, |_| panic!("denied")).is_err());
    let plan = prepare();
    assert!(plan.background);
    assert_eq!(plan.model.as_deref(), Some("acme/review"));
    let text = plan
        .render(
            |p| p.blocks().collect::<Vec<_>>() == ["git status", "git log -3"],
            |block| {
                Ok(if block == "git status" {
                    "clean"
                } else {
                    "!`literal`"
                }
                .into())
            },
        )
        .unwrap();
    assert_eq!(text, "Subject !`literal` clean !`literal`");
    let quick = Plan::prepare(settings.catalog(), "quick", "@README.md", "build", None).unwrap();
    assert!(!quick.background);
    assert_eq!(quick.model.as_deref(), Some("acme/fast"));
    assert_eq!(quick.render(|_| true, |_| panic!()).unwrap(), "@README.md");
}
