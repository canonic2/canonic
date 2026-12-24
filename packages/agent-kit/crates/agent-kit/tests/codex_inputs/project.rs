use super::{CodexInputs, Turn, Value, configured_thread, drive, json};
use canonic_agent_kit::{
    codex::approvals::Scope,
    dispatch::t3::approvals::{
        Context, Decision, Grant, Origin, Outcome, Server, Settings, Update,
    },
    storage,
};
use std::path::PathBuf;

struct Store {
    file: PathBuf,
    reads: usize,
    writes: Vec<Value>,
}

impl Store {
    fn new(root: &tempfile::TempDir) -> Self {
        Self {
            file: root
                .path()
                .canonicalize()
                .expect("private root")
                .join("settings.json"),
            reads: 0,
            writes: Vec::new(),
        }
    }
}

impl Settings for Store {
    fn read(&mut self, owner: &str) -> Option<Value> {
        self.reads += 1;
        if owner != "acme" {
            return None;
        }
        serde_json::from_str(&storage::read(&self.file).ok()??).ok()
    }

    fn update(&mut self, owner: &str, change: &Update) -> bool {
        self.writes.push(change.params());
        let Ok(Some(bytes)) = storage::read(&self.file) else {
            return false;
        };
        let Ok(mut value) = serde_json::from_str(&bytes) else {
            return false;
        };
        if owner != "acme" {
            return false;
        }
        match change.apply(&mut value) {
            Ok(true) => storage::write(&self.file, &value.to_string(), true, Some(&bytes)).is_ok(),
            Ok(false) => true,
            Err(_) => false,
        }
    }
}

fn context() -> Context<'static> {
    Context {
        owner: "acme",
        project_id: "project",
        instance_id: "coding",
        origin: Origin::Builtin {
            server: Server::Direct,
            tool: "delegate_task",
        },
    }
}

fn ask(thread: &str, id: i64) -> Value {
    json!({"id":id,"method":"mcpServer/elicitation/request","params":{
        "threadId":thread,"turnId":"turn","serverName":"t3-code-direct","mode":"form",
        "message":"Delegate?","requestedSchema":{"type":"object","properties":{}},
        "_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"delegate_task",
                 "persist":["session","always"]}
    }})
}

fn open(thread: &str) -> Turn {
    let (mut turn, _) = configured_thread(CodexInputs::default(), Some(&[Scope::Once]), thread);
    assert_eq!(drive(&mut turn, &ask(thread, 1)), [] as [Value; 0]);
    turn
}

fn once(id: i64) -> Value {
    json!({"id":id,"result":{"action":"accept","content":{}}})
}

fn saved() -> Value {
    json!({"projectId":"project","instanceId":"coding","server":"t3-code-direct","tool":"delegate_task"})
}

#[test]
fn project_settings_reload_on_a_new_thread_and_revocation_reaches_the_open_thread() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::new(&root);
    let mut other = saved();
    other["tool"] = json!("t3_thread_wait");
    let original = json!({"codexMcpToolApprovals":[other],"mcpServers":{"acme":{"enabled":true}}});
    storage::write(&store.file, &original.to_string(), true, None).unwrap();
    let mut first = open("one");
    let host = context();
    let replay = Decision::IfRemembered;
    assert!(
        host.review(&first)
            .unwrap()
            .settle(&mut first, host, replay, &mut store)
            .is_none()
    );
    let review = host.review(&first).unwrap();
    let grant = review.grant().clone();
    let duplicate = host.review(&first).unwrap();
    assert_eq!(
        review.settle(&mut first, host, Decision::Remember, &mut store),
        Some((once(1), Outcome::Saved))
    );
    assert!(
        duplicate
            .settle(&mut first, host, Decision::Remember, &mut store)
            .is_none()
    );
    assert_eq!(
        store.writes,
        [json!({"rememberCodexMcpToolApproval":saved()})]
    );
    assert_eq!(store.reads, 1);
    drop(first);
    let mut store = Store::new(&root);
    let mut next = open("two");
    for changed in [
        Context {
            owner: "another-user",
            ..host
        },
        Context {
            project_id: "other",
            ..host
        },
        Context {
            instance_id: "other",
            ..host
        },
    ] {
        assert!(
            changed
                .review(&next)
                .unwrap()
                .settle(&mut next, changed, replay, &mut store)
                .is_none()
        );
    }
    assert_eq!(
        host.review(&next)
            .unwrap()
            .settle(&mut next, host, replay, &mut store),
        Some((once(1), Outcome::Matched))
    );
    assert_eq!(store.writes, [] as [Value; 0]);
    drive(&mut next, &ask("two", 2));
    let waiting = host.review(&next).unwrap();
    let remove = Update::revoke(vec![grant]).unwrap();
    assert_eq!(
        remove.params(),
        json!({"revokeCodexMcpToolApprovals":[saved()]})
    );
    assert!(store.update("acme", &remove));
    assert!(
        waiting
            .settle(&mut next, host, replay, &mut store)
            .is_none()
    );
    assert!(next.pending_input().is_some());
    assert_eq!(store.reads, 5);
    assert_eq!(store.read("acme"), Some(original));
}

#[test]
fn project_approval_requires_a_live_bound_request_including_after_reconnection() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::new(&root);
    let mut turn = open("one");
    let host = context();
    for origin in [
        Origin::HostRequest,
        Origin::Other,
        Origin::Builtin {
            server: Server::Gateway,
            tool: "delegate_task",
        },
        Origin::Builtin {
            server: Server::Direct,
            tool: "delegate",
        },
    ] {
        let changed = Context { origin, ..host };
        assert!(changed.review(&turn).is_none());
        assert!(
            host.review(&turn)
                .unwrap()
                .settle(&mut turn, changed, Decision::Remember, &mut store)
                .is_none()
        );
    }
    for changed in [
        Context {
            owner: "another",
            ..host
        },
        Context {
            project_id: "another",
            ..host
        },
        Context {
            instance_id: "another",
            ..host
        },
    ] {
        assert!(
            host.review(&turn)
                .unwrap()
                .settle(&mut turn, changed, Decision::Remember, &mut store)
                .is_none()
        );
    }
    let mut replacement = open("one");
    assert_eq!(
        turn.pending_input().unwrap().key,
        replacement.pending_input().unwrap().key
    );
    assert!(
        host.review(&turn)
            .unwrap()
            .settle(&mut replacement, host, Decision::Remember, &mut store)
            .is_none()
    );
    assert!(replacement.pending_input().is_some());
    let stale = host.review(&turn).unwrap();
    drive(
        &mut turn,
        &json!({"method":"serverRequest/resolved","params":{"threadId":"one","requestId":1}}),
    );
    drive(&mut turn, &ask("one", 2));
    assert!(
        stale
            .settle(&mut turn, host, Decision::Remember, &mut store)
            .is_none()
    );
    assert_eq!(store.writes, [] as [Value; 0]);
    assert_eq!(store.reads, 0);
}

#[test]
fn missing_or_broken_settings_prompt_again_and_failed_persistence_grants_only_once() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::new(&root);
    let mut turn = open("one");
    let host = context();
    assert!(
        host.review(&turn)
            .unwrap()
            .settle(&mut turn, host, Decision::IfRemembered, &mut store)
            .is_none()
    );
    assert_eq!(
        host.review(&turn)
            .unwrap()
            .settle(&mut turn, host, Decision::Remember, &mut store),
        Some((once(1), Outcome::NotSaved))
    );
    drive(&mut turn, &ask("one", 2));
    let broken = json!({"codexMcpToolApprovals":[saved(),{}]});
    storage::write(&store.file, &broken.to_string(), true, None).unwrap();
    assert!(
        host.review(&turn)
            .unwrap()
            .settle(&mut turn, host, Decision::IfRemembered, &mut store)
            .is_none()
    );
    assert_eq!(
        host.review(&turn)
            .unwrap()
            .settle(&mut turn, host, Decision::Remember, &mut store),
        Some((once(2), Outcome::NotSaved))
    );
    assert_eq!(store.read("acme"), Some(broken));
}

#[test]
fn labels_ordinary_forms_foreign_turns_and_unoffered_choices_cannot_persist() {
    for (path, value) in [
        ("/params/threadId", json!("other")),
        ("/params/turnId", json!("other")),
        ("/params/serverName", json!("third-party")),
        ("/params/_meta/tool_name", Value::Null),
        ("/params/_meta/persist", json!(["session"])),
        ("/params/_meta/persist", json!([null, "always"])),
        (
            "/params/requestedSchema",
            json!({"type":"object","properties":{},"required":["missing"]}),
        ),
        (
            "/params/requestedSchema/properties",
            json!({"name":{"type":"string"}}),
        ),
    ] {
        let mut event = ask("one", 1);
        event["params"]["message"] = json!("Allow t3-code-direct tool delegate_task always?");
        *event.pointer_mut(path).unwrap() = value;
        let (mut turn, _) = configured_thread(CodexInputs::default(), Some(&[Scope::Once]), "one");
        drive(&mut turn, &event);
        assert!(context().review(&turn).is_none());
    }
    for scopes in [None, Some(&[Scope::Always][..])] {
        let (mut turn, _) = configured_thread(CodexInputs::default(), scopes, "one");
        drive(&mut turn, &ask("one", 1));
        assert!(context().review(&turn).is_none());
    }
}

#[test]
fn revocation_matches_whole_rows_and_malformed_settings_are_left_untouched() {
    let mut other = saved();
    other["server"] = json!("t3-code");
    let mut settings = json!({"codexMcpToolApprovals":[other, saved()]});
    let grants = Grant::read(&settings).unwrap();
    assert!(Update::revoke(Vec::new()).is_err());
    assert!(Update::revoke(vec![grants[1].clone(), grants[1].clone()]).is_err());
    let remove = Update::revoke(vec![grants[1].clone()]).unwrap();
    assert!(remove.apply(&mut settings).unwrap());
    assert!(!remove.apply(&mut settings).unwrap());
    assert_eq!(settings["codexMcpToolApprovals"], json!([other]));
    for rows in [
        json!(null),
        json!([saved(), saved()]),
        json!([["project", "coding", "t3-code-direct", "delegate_task"]]),
        json!([{"projectId":"project","instanceId":"coding","server":"t3-code","tool":" * "}]),
    ] {
        let mut broken = json!({"codexMcpToolApprovals":rows});
        assert!(remove.apply(&mut broken).is_err());
        assert_eq!(broken["codexMcpToolApprovals"], rows);
    }
}
