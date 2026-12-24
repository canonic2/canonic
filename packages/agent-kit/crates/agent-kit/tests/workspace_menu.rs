#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::{
    Binding,
    workspace::{
        catalog::{Catalog, Policy, Reply},
        menu::{Collision, Item, Skill, Source, instructions, is_uri, items, search_key, source},
    },
};
use std::time::Instant;

fn skill(name: &str) -> Skill<'_> {
    Skill {
        name,
        enabled: true,
        user_invocable: true,
    }
}

#[test]
fn visibility_precedes_normalization_and_keeps_the_native_index() {
    let skills = [
        Skill {
            enabled: false,
            ..skill("café")
        },
        Skill {
            user_invocable: false,
            ..skill("Café")
        },
        skill(" CAFÉ "),
        skill("Cafe\u{301}"),
        skill("index"),
        skill("   "),
    ];
    assert_eq!(
        items([], skills, true, Collision::Mirror),
        [Item::Skill(2), Item::Skill(4)]
    );
    assert_eq!(search_key("CAFE\u{301}"), "café");
    assert_eq!(search_key("J\u{30c}"), "ǰ");
    assert_eq!(skills[2].name, " CAFÉ ");
}

#[test]
fn command_mirrors_hide_with_skills_and_native_commands_can_take_precedence() {
    let commands = ["plan", "plan", "review", "Review", "test"];
    let skills = [
        skill(" PLAN "),
        skill("run"),
        Skill {
            user_invocable: false,
            ..skill("test")
        },
    ];
    for policy in [Collision::Native, Collision::Mirror] {
        assert_eq!(
            items(commands, skills, false, policy),
            [Item::Command(2), Item::Command(3), Item::Command(4)]
        );
    }
    assert_eq!(
        items(commands, skills, true, Collision::Mirror),
        [
            Item::Command(2),
            Item::Command(3),
            Item::Command(4),
            Item::Skill(0),
            Item::Skill(1)
        ]
    );
    assert_eq!(
        items(commands, skills, true, Collision::Native),
        [
            Item::Command(0),
            Item::Command(2),
            Item::Command(3),
            Item::Command(4),
            Item::Skill(1)
        ]
    );
}

#[test]
fn only_retained_names_survive_rediscovery_until_the_next_complete_listing() {
    let now = Instant::now();
    let binding = Binding {
        agent: "local".into(),
        account: "dev".into(),
        environment: "staging".into(),
        workspace: "acme".into(),
    };
    let mut catalog = Catalog::new(binding.clone(), "/work".into(), Policy::T3).unwrap();
    let first = catalog.refresh(now);
    assert!(catalog.finish(&first, Reply::Complete(vec![("deploy", "/private")]), now));
    assert!(catalog.retain_mentions(now, |rows| {
        rows.iter().map(|row| row.0.to_owned()).collect()
    }));
    assert_eq!(catalog.retained_mentions(now), &[] as &[String]);
    let next = catalog.refresh(now);
    assert!(catalog.current(now).is_none());
    assert_eq!(catalog.retained_mentions(now), ["deploy"]);
    assert!(!catalog.retain_mentions(now, |_| panic!("no listing")));
    assert!(catalog.finish(&next, Reply::OtherDirectory, now));
    assert_eq!(catalog.retained_mentions(now), ["deploy"]);
    let other = Catalog::<()>::new(binding, "/other".into(), Policy::T3).unwrap();
    assert_eq!(other.retained_mentions(now), &[] as &[String]);
    let last = catalog.refresh(now);
    assert!(catalog.finish(&last, Reply::Complete(Vec::new()), now));
    catalog.invalidate();
    assert_eq!(catalog.retained_mentions(now), &[] as &[String]);
}

#[test]
fn location_labels_include_plugins_on_both_path_styles_and_in_memory_references() {
    assert_eq!(
        source(r"C:\home\.agents\plugins\demo", Some("local")),
        Source::App
    );
    assert_eq!(source("/home/.codex/plugins/demo", None), Source::App);
    assert_eq!(
        source("/repo/.codex/plugins-old/demo", Some("REPO")),
        Source::Repository
    );
    assert_eq!(source("/repo/doc", Some(" workspace ")), Source::Project);
    assert_eq!(source("skill://name", Some("user")), Source::Personal);
    assert_eq!(source("acp://name", Some("system")), Source::System);
    assert_eq!(source("guide", None), Source::Other);
    for path in ["acp://name", "Skill://kit", "a+1.demo-x://example"] {
        assert!(is_uri(path));
    }
    for path in [r"C:\docs\guide", "/repo/doc", "x/y://file", "0://", "://"] {
        assert!(!is_uri(path));
    }
}

#[test]
fn previews_exclude_frontmatter_partial_files_and_empty_bodies() {
    assert_eq!(instructions(None, false), None);
    assert_eq!(instructions(Some("private"), true), None);
    for text in ["", "  ", "---\nkey: value", "---\nkey: v\n---\n"] {
        assert_eq!(instructions(Some(text), false), None);
    }
    let text = "\u{feff}---\r\nname: build\r\n---\r\n\r\nRun it.\r\n---\r\nDone.\r\n";
    assert_eq!(
        instructions(Some(text), false),
        Some("Run it.\r\n---\r\nDone.")
    );
    assert_eq!(
        instructions(Some("  No header\n"), false),
        Some("No header")
    );
}
