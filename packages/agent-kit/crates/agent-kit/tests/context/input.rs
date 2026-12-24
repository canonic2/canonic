use canonic_agent_kit::{
    acp::{Update, UpdateKind},
    dispatch::{
        Draft,
        context::input::{Commands, Part, Prepared, Standalone, quote_skills},
    },
    pi::{Client, Event},
};
use serde_json::{Value, json};

fn draft(text: &str) -> Draft {
    Draft {
        text: text.into(),
        attachments: Vec::new(),
    }
}

fn commands() -> Commands {
    Commands::pi(&json!({"commands":[
        {"name":"git/hello","source":"extension"},
        {"name":"inline","source":"extension"},
        {"name":"saved","source":"prompt"}
    ]}))
    .expect("live list")
}

#[test]
fn a_grouped_command_defers_files_and_history_until_the_next_real_message() {
    let update = Update {
        session: "current".into(),
        kind: UpdateKind::Commands,
        data: json!({"availableCommands":[{"name":"git/hello","description":"Hello"}]}),
    };
    assert!(Commands::acp("old", &update).is_err());
    let live = Commands::acp("current", &update).expect("active session");
    let cached = Commands::new(["git/hello"]).expect("menu");
    let history = "Earlier: $deploy\n";
    let message = draft("/git/hello  WORLD\n");
    for pending in [Some(history), Some(""), None] {
        let selected = Prepared::draft(
            pending,
            &message,
            Some(Standalone {
                cached: &cached,
                live: &live,
            }),
            |_| panic!("bare"),
        )
        .expect("selection");
        assert_eq!(selected.text(), message.text);
        assert!(selected.is_command());
        assert_eq!(selected.history(), "");
        assert_eq!(selected.deferred(), pending.is_some());
        let next = Prepared::draft(
            pending.filter(|_| selected.deferred()),
            &draft("next"),
            None,
            |text| Ok(text.into()),
        )
        .expect("next");
        assert!(!next.deferred());
        assert_eq!(next.history(), pending.unwrap_or_default());
        assert_eq!(next.message(), "next");
    }
}

#[test]
fn stale_or_unadvertised_commands_paths_and_joined_messages_keep_context() {
    let current = commands();
    let stale = Commands::new(["etc/hosts", "git/old"]).expect("cache");
    let both = || {
        Some(Standalone {
            cached: &current,
            live: &current,
        })
    };
    let changed = || {
        Some(Standalone {
            cached: &stale,
            live: &current,
        })
    };
    for (text, menus, attach) in [
        ("/git/hello x", changed(), false),
        ("/git/old x", changed(), false),
        ("/etc/hosts looks wrong", changed(), false),
        ("/git/hello x", both(), true),
        ("/git/hello x", None, false),
        ("/ git/hello x", both(), false),
        ("//git/hello x", both(), false),
        ("/git/hello-long", both(), false),
    ] {
        let mut message = draft(text);
        if attach {
            message.attachments.push(json!({"id":"new"}));
        }
        let fallback = Prepared::draft(Some("past\n"), &message, menus, |s| Ok(s.into()))
            .expect("full prompt");
        assert_eq!(fallback.text(), format!("past\n{text}"));
        assert!(!fallback.is_command() && !fallback.deferred());
    }
}

#[test]
fn citation_comments_can_select_skills_without_expanding_quotes_or_prices() {
    let parts = [
        Part::Literal("Quoted $ship for $3/$15. "),
        Part::Typed("Use $review. "),
        Part::Literal("Reply about $cleanup. "),
        Part::Typed("Try $ship."),
    ];
    let mut calls = Vec::new();
    let prompt = Prepared::render(None, &parts, |typed| {
        calls.push(typed.to_owned());
        Ok(typed.replace("$review", "A").replace("$ship", "B"))
    })
    .unwrap();
    assert_eq!(calls, ["Use $review. ", "Try $ship."]);
    assert_eq!(
        prompt.text(),
        "Quoted $ship for $3/$15. Use A. Reply about $cleanup. Try B."
    );
}

#[test]
fn only_typed_spans_reach_skill_lookup_and_native_quote_protection_is_explicit() {
    let history = "🗂️ $deploy the release\n";
    let quoted = "ℹ️ $deploy, $test-x and $5 or $unknown. ";
    let protected = quote_skills(quoted, |name| matches!(name, "deploy" | "test-x"));
    assert_eq!(
        protected,
        "ℹ️ $\u{2060}deploy, $\u{2060}test-x and $5 or $unknown. "
    );
    assert_eq!(
        quote_skills(&protected, |name| matches!(name, "deploy" | "test-x")),
        protected
    );
    let mut lookups = Vec::new();
    let prompt = Prepared::render(
        Some(history),
        &[Part::Literal(&protected), Part::Typed("$review it")],
        |text| {
            lookups.push(text.to_owned());
            Ok(text.replace("$review", "reviewed"))
        },
    )
    .expect("compose");
    assert_eq!(lookups, ["$review it"]);
    assert_eq!(prompt.history(), history);
    assert_eq!(prompt.message(), format!("{protected}reviewed it"));
    let plain =
        Prepared::render(None, &[Part::Literal(quoted)], |_| panic!("literal")).expect("verbatim");
    assert_eq!(plain.text(), quoted);
}

fn acknowledge(client: &mut Client, request: &Value) {
    let reply = json!({"type":"response","id":request["id"],"command":"prompt","success":true,"data":{"disposition":"handled"}});
    assert!(matches!(client.receive(reply), Ok(Event::Response(_))));
}

#[test]
fn pi_inline_hint_counts_utf16_is_correlated_and_never_reaches_another_prompt() {
    let input =
        Prepared::draft(Some("🚲\n"), &draft("🧪"), None, |s| Ok(s.into())).expect("prepare");
    let menu = commands();
    let mut client = Client::default();
    let frames = client
        .inline_prompt(&input, &[], &menu, "inline")
        .expect("pair");
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["message"], "/inline 3 5");
    assert_eq!(frames[1]["message"], "🚲\n🧪");
    assert_ne!(frames[0]["id"], frames[1]["id"]);
    assert!(client.inline_prompt(&input, &[], &menu, "inline").is_err());
    acknowledge(&mut client, &frames[1]);
    assert!(!client.idle());
    acknowledge(&mut client, &frames[0]);
    assert!(client.idle());
    let next = Prepared::draft(None, &draft("$review"), None, |s| Ok(s.into())).expect("next");
    let frames = client
        .inline_prompt(&next, &[], &menu, "inline")
        .expect("no hint");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["message"], "$review");
}

#[test]
fn invalid_images_and_missing_or_ambiguous_extensions_leave_no_pending_commands() {
    let input =
        Prepared::draft(Some("past"), &draft("new"), None, |s| Ok(s.into())).expect("input");
    let mut client = Client::default();
    let menu = commands();
    let duplicate = Commands::pi(&json!({"commands":[{"name":"inline","source":"extension"},{"name":"inline","source":"prompt"}]})).expect("ambiguous");
    for (advertised, marker) in [(&menu, "saved"), (&menu, "missing"), (&duplicate, "inline")] {
        assert!(
            client
                .inline_prompt(&input, &[], advertised, marker)
                .is_err()
        );
        assert!(client.idle());
    }
    assert!(
        client
            .inline_prompt(&input, &[json!({"type":"unknown"})], &menu, "inline")
            .is_err()
    );
    assert!(client.idle());
    assert!(Commands::pi(&json!({"commands":[{"name":"bad name"}]})).is_err());
    assert!(Commands::new(["/git/hello"]).is_err());
}
