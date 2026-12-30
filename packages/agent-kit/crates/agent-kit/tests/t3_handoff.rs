//! A move exports the selected conversation to one authorized destination.
#![cfg(feature = "relay")]

#[path = "t3_handoff/budget.rs"]
mod budget;

use canonic_agent_kit::{
    dispatch::{
        Binding, Draft, Entry, Record, Role, Thread,
        t3::{
            handoff::{Conversation, Import, Reports, Source},
            remote::{Remote, Transport},
        },
    },
    relay,
};
use serde_json::{Value, json};

const AT: &str = "2026-12-27T12:00:00.000Z";
// First 16 SHA-256 bytes of "desktop\ntopic\nmove-1", without a final LF.
const EXPECTED: &str = "thread:import:df104d3df5e4f86abd7df90f94ec6df2";

fn entry(role: Role, text: &str) -> Entry {
    Entry {
        role,
        text: text.into(),
    }
}

fn turn(id: u64, text: &str) -> Record {
    Record {
        id,
        checkpoint: Some("private snapshot".into()),
        messages: vec![entry(Role::User, text), entry(Role::Assistant, "reply")],
    }
}

fn start(thread: &mut Thread<String>, text: &str) -> u64 {
    thread.queue().push_back(Draft {
        text: text.into(),
        attachments: vec![json!("private attachment")],
    });
    let binding = Binding {
        agent: "local".into(),
        account: "account".into(),
        workspace: "repo".into(),
        environment: "desktop".into(),
    };
    thread.begin(binding, false).expect("start").id
}

fn visible(thread: &Thread<String>) -> Conversation {
    Conversation::from_thread(thread, Reports::default(), |_, _| Ok(Some(AT.into())))
        .expect("visible history")
}

fn texts(history: &Conversation) -> Vec<&str> {
    history
        .messages()
        .iter()
        .map(|message| message.text.as_str())
        .collect()
}

#[test]
fn fork_keeps_its_inherited_prefix_after_both_branches_rewind() {
    let mut parent =
        Thread::<String>::import(vec![turn(1, "shared"), turn(2, "inherited")]).expect("import");
    let mut child = parent.fork(2).expect("fork");
    parent.rewind(1).expect("parent edit");
    let id = start(&mut child, "new");
    assert!(Conversation::from_thread(&child, Reports::default(), |_, _| Ok(None)).is_err());
    for (role, text) in [
        (Role::Activity, "plan"),
        (Role::Summary, "digest"),
        (Role::Assistant, "partial"),
        (Role::Assistant, "answer"),
    ] {
        child.record(id, entry(role, text)).expect("record");
    }
    child
        .finish(id, Some("native".into()), Some("local".into()))
        .expect("settled");
    let lost = start(&mut child, "rolled back");
    child.finish(lost, None, None).expect("settled");
    child.rewind(id).expect("fork edit");
    child.queue().push_back(Draft {
        text: "unsent".into(),
        ..Default::default()
    });
    let moved = Conversation::from_thread(&child, Reports::default(), |location, message| {
        assert!(matches!(message.role, Role::User | Role::Assistant));
        Ok((location.turn != id || location.index != 3).then(|| AT.into()))
    })
    .expect("review");
    assert_eq!(texts(&visible(&parent)), ["shared", "reply"]);
    assert_eq!(
        texts(&moved),
        ["shared", "reply", "inherited", "reply", "new", "answer"]
    );
    assert_eq!(
        serde_json::to_value(&moved.messages()[4]).expect("wire message"),
        json!({"role":"user","createdAt":AT,"text":"new"})
    );
    assert_eq!(child.queue().len(), 1);
}

fn row(position: i64, kind: &str, text: &str) -> Value {
    json!({"position":position,"item":{"type":kind,"text":text,"streaming":false,"updatedAt":AT}})
}

#[test]
fn plans_streams_and_private_items_do_not_consume_the_message_window() {
    let mut latest = vec![
        row(3, "user_message", "request"),
        row(4, "assistant_message", "final"),
    ];
    latest[1]["item"]["startedAt"] = json!("2026-12-27T11:59:59Z");
    latest.extend((5..2000).map(|n| row(n, "proposed_plan", "private plan")));
    latest.push(row(2000, "assistant_message", "partial"));
    latest.last_mut().expect("last")["item"]["streaming"] = json!(true);
    latest.push(row(2001, "user_message", "   "));
    latest.push(row(2002, "user_message", "private"));
    let mut reads = Vec::new();
    let moved = Conversation::from_pages(2, Reports::default(), |before| {
        reads.push(before);
        Ok(match before {
            None => json!({"items":latest,"hasEarlier":true}),
            Some(3) => json!({"items":[row(1,"user_message","old"),row(2,"assistant_message","inherited")],"hasEarlier":false}),
            _ => panic!("bad cursor"),
        })
    }, |item| {
        assert_ne!(item["type"], "proposed_plan");
        assert_ne!(item["streaming"], true);
        Ok(item["text"] != "private")
    }).expect("both pages");
    assert_eq!(reads, [None, Some(3)]);
    assert_eq!(texts(&moved), ["old", "inherited", "request", "final"]);
    assert_eq!(moved.messages()[2].created_at, AT);
    assert_eq!(moved.messages()[3].created_at, "2026-12-27T11:59:59Z");
    assert!(!moved.limited());
}

#[test]
fn a_partial_or_ambiguous_read_cannot_be_mistaken_for_a_completed_move() {
    let user = row(1, "user_message", "sensitive");
    for page in [
        json!({"items":[],"hasEarlier":true}),
        json!({"items":[user,user],"hasEarlier":false}),
        json!({"items":[user],"hasEarlier":true}),
        json!({"items":[user]}),
        json!({"items":[{"position":2,"item":{"type":"assistant_message","text":"partial","updatedAt":AT}}],"hasEarlier":false}),
    ] {
        assert!(
            Conversation::from_pages(2, Reports::default(), |_| Ok(page.clone()), |_| Ok(true))
                .is_err()
        );
    }
    assert!(
        Conversation::from_pages(
            1,
            Reports::default(),
            |_| Ok(json!({"items":[user],"hasEarlier":true})),
            |_| Ok(true)
        )
        .is_err()
    );
    let result = Conversation::from_pages(
        2,
        Reports::default(),
        |_| Ok(json!({"items":[user],"hasEarlier":false})),
        |_| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()),
    );
    assert!(result.is_err());
}

#[test]
fn reports_preserve_the_last_exchange_and_cost_real_encoded_bytes() {
    let mut last = turn(2, "recent");
    last.messages.push(entry(Role::Assistant, "more"));
    let history = Thread::<String>::import(vec![turn(1, "first"), last]).expect("history");
    let large = "界".repeat(4_010);
    let reports = Reports {
        sections: &["inventory", "latest report", &large],
        created_at: AT,
    };
    let moved =
        Conversation::from_thread(&history, reports, |_, _| Ok(Some(AT.into()))).expect("reports");
    assert_eq!(
        texts(&moved),
        [
            "first",
            "reply",
            &large,
            "inventory\n\nlatest report",
            "recent",
            "reply",
            "more"
        ]
    );
    let escaped = "\0".repeat(200_000);
    let history = Thread::import((1..=5).map(|id| turn(id, &escaped)).collect()).expect("history");
    let moved = visible(&history);
    assert!(moved.limited());
    assert_eq!(moved.messages().len(), 7);
    assert!(serde_json::to_vec(moved.messages()).expect("encoded").len() <= 4 * 1024 * 1024);
}

#[test]
fn message_and_utf16_limits_include_reports_and_preserve_complete_scalars() {
    let text = format!("{}🌍suffix", "x".repeat(199_999));
    let mut turns: Vec<_> = (1..=1_001).map(|id| turn(id, "short")).collect();
    turns.push(turn(1_002, &text));
    let history = Thread::<String>::import(turns).expect("history");
    let reports = Reports {
        sections: &["host report"],
        created_at: AT,
    };
    let result =
        Conversation::from_thread(&history, reports, |_, _| Ok(Some(AT.into()))).expect("bounded");
    assert_eq!(result.messages().len(), 2_000);
    assert_eq!(result.messages()[1_997].text, "host report");
    assert_eq!(result.messages()[1_998].text, "x".repeat(199_999));
    assert!(result.limited());
    let too_large = Reports {
        sections: &[&text],
        created_at: AT,
    };
    assert!(Conversation::from_thread(&history, too_large, |_, _| Ok(None)).is_err());
}

fn source() -> Source<'static> {
    Source {
        environment: "desktop",
        thread: "topic",
        handoff: "move-1",
    }
}

fn options() -> Value {
    json!({"title":"Review","modelSelection":{"provider":"codex","model":"chosen"}})
}

fn prepare(options: Value) -> relay::Result<Import> {
    let thread = Thread::import(vec![turn(1, "question")])?;
    Import::project(source(), "laptop", "project", &visible(&thread), options)
}

#[test]
fn only_the_exact_receiver_project_and_thread_can_confirm_a_move() {
    let import = prepare(options()).expect("prepare");
    assert_eq!(import.thread(), EXPECTED);
    let result = json!({"threadId":EXPECTED,"projectId":"project","created":true,"runId":null});
    assert!(import.confirm("laptop", &result).expect("created").created);
    assert!(import.confirm("other", &result).is_err());
    for field in ["threadId", "projectId", "runId", "created"] {
        let mut bad = result.clone();
        bad[field] = json!("other");
        assert!(import.confirm("laptop", &bad).is_err());
    }
    let bad = Source {
        environment: "desktop\ntopic",
        ..source()
    };
    assert!(bad.imported_thread().is_err());
    for key in [
        "projectId",
        "source",
        "messages",
        "environmentId",
        "scratch",
    ] {
        let mut args = options();
        args[key] = json!("other");
        assert!(prepare(args).is_err());
    }
    let mut args = options();
    args["bundle"] = json!({});
    args["worktreePath"] = json!("/repo");
    assert!(prepare(args).is_err());
}

struct Peer {
    calls: usize,
    prompt: bool,
}

impl Transport for Peer {
    fn request(&mut self, method: &str, params: Value) -> relay::Result<Value> {
        if method == "tools/list" {
            let mut fields =
                json!({"projectId":{},"title":{},"modelSelection":{},"source":{},"messages":{}});
            if self.prompt {
                fields["continuationPrompt"] = json!({});
            }
            return Ok(
                json!({"tools":[{"name":"t3_thread_import","inputSchema":{"type":"object","properties":fields}}]}),
            );
        }
        self.calls += 1;
        assert_eq!(method, "tools/call");
        assert_eq!(params["name"], "t3_thread_import");
        let args = &params["arguments"];
        assert!(args.get("environmentId").is_none());
        assert_eq!(
            args["source"],
            json!({"environmentId":"desktop","threadId":"topic","handoffId":"move-1"})
        );
        assert_eq!(
            args["messages"][0],
            json!({"role":"user","text":"question","createdAt":AT})
        );
        assert_eq!(
            args.get("continuationPrompt"),
            self.prompt.then(|| json!("host choice")).as_ref()
        );
        if self.calls == 1 {
            return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
        }
        Ok(
            json!({"content":[],"structuredContent":{"threadId":EXPECTED,"projectId":"project","created":false,
            "runId":self.prompt.then_some("original")}}),
        )
    }
}

#[test]
fn a_lost_reply_preserves_the_move_identity_and_never_adds_a_prompt() {
    for prompt in [false, true] {
        let mut args = options();
        if prompt {
            args["continuationPrompt"] = json!("host choice");
        }
        let import = prepare(args).expect("prepare");
        let mut host = Remote::connect(Peer { calls: 0, prompt }).expect("catalog");
        assert!(host.import("other", &import).is_err());
        host.set_linked_access(false);
        assert!(host.import("laptop", &import).is_err());
        host.set_linked_access(true);
        assert!(host.import("laptop", &import).is_err());
        let saved = import.snapshot();
        drop(import);
        let restored = Import::restore("laptop", saved).expect("private store");
        let receipt = host
            .import("laptop", &restored)
            .expect("same authorized move");
        assert!(!receipt.created);
        assert_eq!(receipt.run_id.as_deref(), prompt.then_some("original"));
    }
    let mut args = options();
    args["continuationPrompt"] = json!("host choice");
    let import = prepare(args).expect("prepare");
    let mut older = Remote::connect(Peer {
        calls: 0,
        prompt: false,
    })
    .expect("catalog");
    assert!(older.import("laptop", &import).is_err());
}

#[test]
fn saved_disclosure_rejects_corruption_instead_of_reselecting_or_shortening() {
    let import = prepare(options()).expect("prepare");
    let saved = import.snapshot();
    assert!(Import::restore("desktop", saved.clone()).is_err());
    assert!(Import::restore("third", saved.clone()).is_err());
    let mut future = saved.clone();
    future["version"] = json!(2);
    assert_eq!(
        Import::restore("laptop", future)
            .err()
            .expect("unsupported")
            .code,
        "t3_handoff_version"
    );
    for (field, value) in [
        ("role", json!("system")),
        ("text", json!("x".repeat(200_001))),
        ("createdAt", Value::Null),
        ("checkpoint", json!("private")),
    ] {
        let mut bad = saved.clone();
        bad["arguments"]["messages"][0][field] = value;
        assert!(Import::restore("laptop", bad).is_err());
    }
    let mut large = saved.clone();
    large["arguments"]["messages"] =
        Value::Array(vec![saved["arguments"]["messages"][0].clone(); 2_001]);
    assert!(Import::restore("laptop", large).is_err());
}
