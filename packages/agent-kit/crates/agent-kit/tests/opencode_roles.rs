#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    commands::Plan,
    config::{Layer, Settings},
    definitions::{Catalog, Effect, FileKind, Resource},
    policy::Source,
    roles::{Model, Step},
};
use serde_json::{Value, json};

fn layer(source: Source, body: &Value) -> Layer {
    Layer::parse(source, &body.to_string()).expect("JSON layer")
}

#[test]
fn native_roles_choose_the_first_registered_primary_and_append_reintroduced_roles() {
    let first = layer(
        Source::Global,
        &json!({"default_agent":"explore","agents":{
            "build":{"disabled":true},"plan":{"disabled":true},
            "zulu":{"mode":"all"},"alpha":{"mode":"primary"}
        }}),
    );
    let removed = layer(
        Source::Project(1),
        &json!({"agents":{"general":{"disabled":true}}}),
    );
    let restored = layer(
        Source::Hidden(1),
        &json!({"agents":{"general":{"mode":"subagent"}}}),
    );
    let settings = Settings::with_opencode_roles([restored, first, removed], "stable", "").unwrap();
    assert_eq!(settings.primary(), Some("zulu"));
    let catalog = settings.catalog();
    let ids = catalog
        .ordered(settings.primary())
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "zulu",
            "explore",
            "compaction",
            "title",
            "summary",
            "alpha",
            "general"
        ]
    );
    assert_eq!(catalog.primary(Some("alpha")), Some("alpha"));
    assert_eq!(
        catalog
            .decision("general", "question", Resource::Literal("x"))
            .unwrap(),
        Some(Effect::Allow)
    );
    assert!(catalog.agent("general").unwrap().get("name").is_none());
}

#[test]
fn model_driven_tool_updates_do_not_reinterpret_published_flag_settings() {
    use canonic_agent_kit::opencode::config::{Release, flags::Flags};
    let entries = json!([{"type":"document","info":{"experimental":{"tool_updates":false,"side_threads":true}}}]);
    let flags = |release| Flags::from_entries_for(release, &entries).unwrap();
    assert!(!flags(Release::V2_6_7).tool_updates("dev", "all,tool_updates"));
    let published = flags(Release::V2_7_0);
    assert!(!published.tool_updates("stable", ""));
    assert!(published.tool_updates("stable", "tool_updates"));
    let next = flags(Release::Development);
    assert!(next.tool_updates("stable", "-tool_updates"));
    let mut expected = published.resolve("stable", "");
    expected.remove("tool_updates");
    assert_eq!(next.resolve("stable", "tool_updates"), expected);
}

#[test]
fn experimental_writes_keep_clears_separate_from_omission_and_effective_flags() {
    use canonic_agent_kit::opencode::config::Release;
    for release in [Release::V2_6_7, Release::V2_7_0, Release::Development] {
        for values in [
            json!({}),
            json!({"mcp_apps":false}),
            json!({"mcp_apps":null}),
        ] {
            assert_eq!(
                release.experimental_patch(&values).unwrap(),
                json!({"experimental":values})
            );
        }
        for invalid in [
            json!(null),
            json!({"todo":false}),
            json!({"mcp_apps":1}),
            json!({"unknown":true}),
        ] {
            assert!(release.experimental_patch(&invalid).is_err());
        }
    }
}

#[test]
fn release_specific_roles_and_flags_do_not_change_legacy_or_unconfigured_hosts() {
    use canonic_agent_kit::opencode::config::{
        Release,
        flags::{Flags, Origin},
    };
    let first = json!({"experimental":{"mcp_apps":true,"side_threads":true,"all_flags":true,"tool_updates":false}});
    let last = json!({"experimental":{"full_codemode":false,"all_flags":false}});
    let entries = json!([{"type":"document","info":first},{"type":"document","info":last}]);
    let old = Flags::from_entries(&entries).unwrap().resolve("stable", "");
    let current = Flags::from_entries_for(Release::V2_7_0, &entries)
        .unwrap()
        .resolve("stable", "");
    assert!(old.contains_key("subagent_join") && !old["mcp_apps"].enabled);
    assert!(current["side_threads"].enabled && current["mcp_apps"].enabled);
    assert_eq!(current["tool_updates"].origin, Origin::Config);
    assert!(!current["tool_updates"].enabled && !current["full_codemode"].enabled);
    for retired in [
        "no_project",
        "subagent_join",
        "compaction_jobs",
        "opencode_api",
        "litellm_gateways",
        "codemode_shell_timeout",
    ] {
        assert!(!current.contains_key(retired));
    }
    let layers = || {
        [
            layer(Source::Global, &first),
            layer(Source::Project(0), &last),
        ]
    };
    let native =
        Settings::with_opencode_roles_for(Release::V2_7_0, layers(), "stable", "-full_codemode")
            .unwrap();
    assert_eq!(native.flags().resolve("stable", ""), current);
    assert!(!native.flags().resolve("dev", "-side_threads")["side_threads"].enabled);
    let decision = |role: &str, action: &str| {
        native
            .catalog()
            .decision(role, action, Resource::Literal("*"))
            .expect("existing role")
    };
    assert_eq!(decision("explore", "execute"), Some(Effect::Allow));
    assert_eq!(decision("plan", "opencode_api"), Some(Effect::Deny));
    assert!(
        Settings::resolve(layers())
            .unwrap()
            .catalog()
            .agent("plan")
            .is_none()
    );
}

#[test]
fn native_presets_are_opt_in_and_host_flags_precede_project_grants() {
    let check = |settings: &Settings, role: &str, action: &str| {
        settings
            .catalog()
            .decision(role, action, Resource::Literal("*"))
            .expect("effective grant")
    };
    let configured = || {
        layer(
            Source::Project(1),
            &json!({"experimental":{"full_codemode":true}}),
        )
    };
    let old = Settings::with_builtin_roles([configured()]).unwrap();
    assert_eq!(check(&old, "general", "subagent"), Some(Effect::Deny));
    assert_eq!(check(&old, "explore", "execute"), Some(Effect::Deny));
    let native = Settings::with_opencode_roles([configured()], "stable", "").unwrap();
    assert_eq!(check(&native, "general", "subagent"), Some(Effect::Allow));
    assert_eq!(check(&native, "explore", "execute"), Some(Effect::Allow));
    let disabled =
        Settings::with_opencode_roles([configured()], "stable", "-full_codemode").unwrap();
    assert_eq!(check(&disabled, "explore", "execute"), Some(Effect::Deny));
    let project = layer(
        Source::Project(1),
        &json!({
            "permissions":[{"action":"subagent","resource":"*","effect":"deny"}],
            "agents":{"explore":{"permissions":[{"action":"execute","resource":"*","effect":"ask"}]}}
        }),
    );
    let guarded = Settings::with_opencode_roles([project], "stable", "full_codemode").unwrap();
    assert_eq!(check(&guarded, "general", "subagent"), Some(Effect::Deny));
    assert_eq!(check(&guarded, "explore", "execute"), Some(Effect::Ask));
    let catalog = guarded.catalog();
    let last = catalog
        .configured_rules_for("explore")
        .unwrap()
        .next_back()
        .unwrap();
    assert_eq!(
        (last.action.as_str(), last.effect),
        ("execute", Effect::Ask)
    );
    assert!(catalog.rules_for("missing").is_err());
    assert!(catalog.agents().all(|(_, v)| v.get("system").is_none()));
}

#[test]
fn attachment_grants_are_idempotent_and_do_not_override_configured_denials() {
    use canonic_agent_kit::opencode::definitions::{Rule, browser::reconcile};
    let project = layer(
        Source::Project(1),
        &json!({"permissions":[{"action":"browser","resource":"preview","effect":"deny"}]}),
    );
    let settings = Settings::with_opencode_roles([project], "stable", "").unwrap();
    let catalog = settings.catalog();
    for (action, resource) in [("browser", "read"), ("skill", "browser")] {
        assert_eq!(
            catalog
                .decision("build", action, Resource::Literal(resource))
                .unwrap(),
            Some(Effect::Deny)
        );
    }
    let mut session = vec![Rule {
        action: "browser".into(),
        resource: "other".into(),
        effect: Effect::Ask,
    }];
    session.push(Rule {
        action: "browser".into(),
        resource: "*".into(),
        effect: Effect::Allow,
    });
    let attached = reconcile(&session, true).unwrap();
    assert_eq!(attached.len(), 3);
    assert!(reconcile(&attached, true).is_none());
    assert!(
        catalog
            .browser_denied("build", &attached, "preview", false)
            .unwrap()
    );
    assert!(
        catalog
            .browser_denied("build", &attached, "PREVIEW", true)
            .unwrap()
    );
    assert!(
        !catalog
            .browser_denied("build", &attached, "other", false)
            .unwrap()
    );
    assert!(
        catalog
            .browser_denied("missing", &attached, "preview", false)
            .is_err()
    );
    let revoked = reconcile(&attached, false).unwrap();
    assert!(revoked == session[..1]);
    assert!(reconcile(&revoked, false).is_none());
}

#[test]
fn replacing_a_command_cannot_inherit_a_model_or_force_an_old_child_route() {
    let global = json!({"commands":{"team/review":{"agent":"general","model":"a/b","subagent":true,
        "description":"Old","template":"Old !\x60cmd\x60"}}});
    let project = Layer::markdown(
        Source::Hidden(0),
        FileKind::Command,
        "team/review.md",
        "  Review $1  ",
    )
    .unwrap();
    let settings = Settings::with_builtin_roles([project, layer(Source::Global, &global)]).unwrap();
    assert_eq!(
        settings.values()["commands"]["team/review"],
        json!({"template":"Review $1"})
    );
    let command = Plan::prepare(
        settings.catalog(),
        "team/review",
        "all files",
        "build",
        Some("local/m"),
    )
    .unwrap();
    assert_eq!(command.agent, "build");
    assert!(!command.background);
    assert_eq!(command.model.as_deref(), Some("local/m"));
    assert_eq!(
        command.render(|_| true, |_| panic!()).unwrap(),
        "Review all files"
    );
    let mut catalog = Catalog::default();
    catalog.layer(&global).unwrap();
    catalog
        .markdown(FileKind::Command, "team/review.md", "Check")
        .unwrap();
    let (definition, text) = catalog.command("team/review", "@README.md").unwrap();
    assert_eq!(definition, &json!({"template":"Check"}));
    assert_eq!(text, "Check\n\n@README.md");
}

#[test]
fn settings_only_markdown_inherits_the_host_prompt_and_honors_explicit_replacement() {
    let base = layer(
        Source::Global,
        &json!({"agents":{"helper":{"system":"From app"}}}),
    );
    for file in [
        "---\nmodel: local/fast\nvariant: low\n---\n",
        "---\r\nmodel: local/fast#low\r\nvariant: other\r\n---\r\n \r\n",
        "---\nmodel: local/fast#low\ntools:\n  write: false\n---",
    ] {
        let local =
            Layer::markdown(Source::Project(1), FileKind::Agent, "helper.md", file).unwrap();
        let settings = Settings::resolve([base.clone(), local]).unwrap();
        let role = settings.catalog().role("helper").unwrap();
        assert_eq!(role.system, Some("From app"));
        assert_eq!(role.model.unwrap().compact(), "local/fast#low");
    }
    let mut catalog = Catalog::default();
    for (file, expected) in [
        ("---\nsystem: From settings\n---\n", Some("From settings")),
        (
            "---\nsystem: ignored\n---\n  From file\n",
            Some("  From file\n"),
        ),
        ("---\nsystem: ''\n---\n", None),
    ] {
        catalog
            .markdown(FileKind::Agent, "helper.md", file)
            .unwrap();
        assert_eq!(catalog.role("helper").unwrap().system, expected);
    }
    catalog.markdown(FileKind::Agent, "blank.md", "").unwrap();
    assert!(catalog.agent("blank").unwrap().get("system").is_none());
    catalog
        .markdown(
            FileKind::Command,
            "task.md",
            "---\nmodel: local/fast\nvariant: low\n---\n  Run  ",
        )
        .unwrap();
    let (config, body) = catalog.command("task", "").unwrap();
    assert_eq!(config["model"], "local/fast#low");
    assert_eq!(body, "Run");
}

#[test]
fn disabled_roles_drop_old_permissions_and_metadata_before_reintroduction() {
    let first = layer(
        Source::Global,
        &json!({"agents":{"general":{"system":"old","steps":2,
        "permissions":[{"action":"shell","resource":"*","effect":"deny"}]}}}),
    );
    let disabled = layer(
        Source::Project(1),
        &json!({"agents":{"general":{"disabled":true},"plan":{"disabled":true}}}),
    );
    let new = Layer::markdown(
        Source::Hidden(1),
        FileKind::Agent,
        "team/helper.md",
        "---\nname: general\nmode: all\n---\nNew system",
    )
    .unwrap();
    let settings = Settings::with_builtin_roles([new, disabled, first]).unwrap();
    let catalog = settings.catalog();
    assert!(catalog.agent("plan").is_none());
    assert!(settings.values()["agents"].get("plan").is_none());
    assert_eq!(
        catalog.agent("general").unwrap(),
        &json!({"system":"New system","mode":"all"})
    );
    for action in ["shell", "question"] {
        assert_eq!(
            catalog
                .decision("general", action, Resource::Literal("*"))
                .unwrap(),
            Some(Effect::Allow)
        );
    }
    assert!(Layer::markdown(Source::Global, FileKind::Agent, "../secret.md", "").is_err());
}

#[test]
fn model_references_replace_the_previous_variant_while_request_maps_merge() {
    let global = layer(
        Source::Global,
        &json!({"agents":{"helper":{"mode":"subagent",
        "model":{"providerID":"old","model":"a","variant":"previous"},
        "request":{"body":{"keep":true},"headers":{"one":"value"}}}}}),
    );
    let project = layer(
        Source::Project(0),
        &json!({"agents":{"helper":{
        "model":{"providerID":"new","model":"group/model"},
        "request":{"body":{"added":1}}}},"commands":{"help":{"agent":"helper","template":"Help"}}}),
    );
    let settings = Settings::with_builtin_roles([global, project]).unwrap();
    let role = settings.catalog().role("helper").unwrap();
    assert_eq!(
        role.request,
        Some(&json!({"body":{"keep":true,"added":1},"headers":{"one":"value"}}))
    );
    assert_eq!(
        role.model.unwrap().reference(),
        json!({"providerID":"new","id":"group/model"})
    );
    let plan = Plan::prepare(settings.catalog(), "help", "", "build", Some("old/base")).unwrap();
    assert_eq!(plan.model.as_deref(), Some("new/group/model"));
    assert!(plan.background);
    assert_eq!(
        Model::parse(&json!("new/group/model#quick"))
            .unwrap()
            .reference(),
        json!({"providerID":"new","id":"group/model","variant":"quick"})
    );
    for invalid in ["no-provider", "a/", "/b", "a/b#", "a/b#one#two"] {
        assert!(Model::parse(&json!(invalid)).is_err());
    }
}

#[test]
fn only_an_admitted_user_turn_resets_the_last_text_only_step() {
    let mut roles = Catalog::default();
    roles.layer(&json!({"agents":{"review":{"steps":2,"system":"User choice"},"bad":{"steps":0},"plain":{}}})).unwrap();
    let role = roles.role("review").unwrap();
    assert_eq!(role.system, Some("User choice"));
    let mut budget = role.allowance();
    assert_eq!(budget.reserve().unwrap(), Step::Tools);
    assert_eq!(budget.reserve().unwrap(), Step::FinalText);
    assert!(budget.reserve().is_err());
    budget.user_input();
    assert_eq!(budget.reserve().unwrap(), Step::Tools);
    assert!(roles.role("bad").is_err());
    assert_eq!(roles.role("plain").unwrap().system, None);
}
