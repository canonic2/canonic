//! Exercise loss, retries and storage boundaries through the public adapters.
#![cfg(feature = "relay")]
use canonic_agent_kit::{
    dispatch::{
        Binding, Draft, Entry, Role, Thread,
        journal::Timeline,
        t3::{
            policy::{Capability, Summary},
            remote::{Remote, Transport},
        },
        workspace::{Changes, Snapshot},
    },
    pi::{self, Answer, Client, Event, Input},
    relay,
};
use serde_json::{Value, json};

#[path = "bridges/stream.rs"]
mod stream;

#[test]
fn pi_matches_out_of_order_responses_and_waits_through_retries() {
    let mut client = Client::default();
    let prompt = client.input(Input::Prompt, "first\nnext", &[]).unwrap();
    let wire = pi::line(&prompt).unwrap();
    let frame = wire.strip_suffix(b"\n").expect("newline-delimited record");
    assert!(!frame.contains(&b'\n'));
    assert_eq!(serde_json::from_slice::<Value>(frame).unwrap(), prompt);
    let state = client.command("get_state", json!({})).unwrap();
    client
        .receive(json!({"id":state["id"],"type":"response","command":"get_state","success":true}))
        .unwrap();
    let ack = json!({"type":"response","id":prompt["id"],"command":"prompt","success":true,"data":{"disposition":"started"}});
    client.receive(ack.clone()).unwrap();
    client.receive(json!({"type":"agent_end"})).unwrap();
    assert!(!client.idle());
    client.receive(json!({"type":"auto_retry_start"})).unwrap();
    assert!(matches!(
        client
            .receive(json!({"type":"agent_settled","aborted":false}))
            .unwrap(),
        Event::Settled { aborted: false, .. }
    ));
    assert!(client.idle());
    assert!(client.receive(ack).is_err());
}

#[test]
fn pi_host_dialog_answers_are_bound_to_their_child_and_choice() {
    let mut client = Client::default();
    let Event::Question { key, .. } = client
        .receive(
            json!({"type":"extension_ui_request","method":"select","id":"d","options":["only"]}),
        )
        .unwrap()
    else {
        panic!("missing question")
    };
    assert!(Client::default().answer(key, Answer::Cancel).is_err());
    assert!(client.answer(key, Answer::Value("other")).is_err());
    assert_eq!(
        client.answer(key, Answer::Value("only")).unwrap(),
        json!({"type":"extension_ui_response","id":"d","value":"only"})
    );
    assert!(client.answer(key, Answer::Cancel).is_err());
}

struct Host {
    launched: bool,
}
impl Transport for Host {
    fn request(&mut self, method: &str, params: Value) -> relay::Result<Value> {
        if method == "tools/list" {
            return if params.get("cursor").is_none() {
                Ok(
                    json!({"tools":[{"name":"t3_thread_launch","inputSchema":{}}],"nextCursor":"page2"}),
                )
            } else {
                assert_eq!(params["cursor"], "page2");
                Ok(json!({"tools":[{"name":"t3_thread_list","inputSchema":{}}]}))
            };
        }
        assert_eq!(method, "tools/call");
        assert_eq!(params["arguments"]["projectId"], "p");
        assert_eq!(params["arguments"]["clientRequestId"], "intent");
        if params["name"] == "t3_thread_launch" {
            assert_eq!(params["arguments"]["message"], "start");
            assert!(params["arguments"].get("scratch").is_none());
            assert!(!self.launched);
            self.launched = true;
            return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
        }
        assert!(self.launched);
        assert_eq!(params["name"], "t3_thread_list");
        Ok(json!({"content":[],"structuredContent":{"threads":[{"threadId":"one"}]}}))
    }
}

#[test]
fn remote_launch_reconciles_an_ambiguous_delivery_without_resubmission() {
    let mut host = Remote::connect(Host { launched: false }).unwrap();
    assert_eq!(host.tools().len(), 2);
    assert!(
        host.launch(
            "intent",
            Some("p"),
            json!({"title":"Acme","message":"start"})
        )
        .is_err()
    );
    assert!(host.launch("intent", Some("p"), json!({})).is_err());
    assert!(host.call("t3_thread_launch", json!({})).is_err());
    assert_eq!(
        host.reconcile("intent").unwrap()["structuredContent"]["threads"][0]["threadId"],
        "one"
    );
    assert!(host.retire("intent"));
    assert!(host.reconcile("intent").is_err());
}

struct Linked {
    can_lookup: bool,
    calls: usize,
}

impl Transport for Linked {
    fn request(&mut self, method: &str, params: Value) -> relay::Result<Value> {
        if method == "tools/list" {
            let schema = json!({"properties":{
                "environmentId":{"type":"string"}, "scratch":{"type":"boolean"},
                "message":{"type":"string"}, "title":{"type":"string"}
            }});
            let list = if self.can_lookup {
                schema.clone()
            } else {
                json!({})
            };
            return Ok(json!({"tools":[
                {"name":"t3_thread_launch","inputSchema":schema},
                {"name":"t3_thread_list","inputSchema":list}
            ]}));
        }
        assert!(self.can_lookup);
        assert_eq!(method, "tools/call");
        self.calls += 1;
        if self.calls == 1 {
            assert_eq!(params["name"], "t3_thread_launch");
            assert_eq!(
                params["arguments"],
                json!({
                    "clientRequestId":"intent","environmentId":"remote",
                    "scratch":true, "title":"Acme", "message":"private"
                })
            );
            return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
        }
        assert_eq!(params["name"], "t3_thread_list");
        assert_eq!(
            params["arguments"],
            json!({
                "clientRequestId":"intent","environmentId":"remote","allProjects":true
            })
        );
        let threads = if self.calls == 2 {
            json!([])
        } else {
            json!([{"threadId":"one"}])
        };
        Ok(json!({"content":[],"structuredContent":{"threads":threads}}))
    }
}

#[test]
fn remote_launch_keeps_the_linked_scratch_target_through_empty_lookups() {
    let connect = |can_lookup| {
        Remote::connect(Linked {
            can_lookup,
            calls: 0,
        })
        .unwrap()
    };
    let launch = || json!({"environmentId":"remote","title":"Acme","message":"private"});
    assert!(connect(false).launch("intent", None, launch()).is_err());
    assert!(
        connect(false)
            .call("t3_thread_list", json!({"environmentId":"remote"}))
            .is_err()
    );
    let mut host = connect(true);
    for args in [
        json!({"scratch":false}),
        json!({"workspaceStrategy":{"type":"root"}}),
        json!({"title":"Acme","prompt":"unexpected idle"}),
        json!({"title":"Acme","initialMessage":{"text":"unexpected idle"}}),
    ] {
        assert!(host.launch("intent", None, args).is_err());
    }
    assert!(
        host.launch("intent", Some("p"), json!({"scratch":true}))
            .is_err()
    );
    for id in [json!(" "), json!(null), json!({})] {
        assert!(
            host.launch("intent", None, json!({"environmentId":id}))
                .is_err()
        );
    }
    let policy = Summary::read(&json!({
        "organization":"Acme", "lockedSettings":[], "limits":{"linkedEnvironments":false}
    }))
    .expect("effective policy");
    host.set_linked_access(policy.permits(Capability::LinkedEnvironments));
    assert!(host.launch("intent", None, launch()).is_err());
    assert!(!host.retire("intent"), "no delivery to reconcile");
    host.set_linked_access(true);
    assert!(host.launch("intent", None, launch()).is_err());
    host.set_linked_access(false);
    assert!(host.reconcile("intent").is_err());
    assert!(
        host.call("t3_thread_list", json!({"environmentId":"remote"}))
            .is_err()
    );
    host.set_linked_access(true);
    assert_eq!(
        host.reconcile("intent").unwrap()["structuredContent"]["threads"],
        json!([])
    );
    assert!(host.launch("intent", Some("other"), json!({})).is_err());
    assert_eq!(
        host.reconcile("intent").unwrap()["structuredContent"]["threads"][0]["threadId"],
        "one"
    );
}

fn binding() -> Binding {
    Binding {
        agent: "a".into(),
        workspace: "p".into(),
        account: "private".into(),
        environment: "local".into(),
    }
}

fn begin(thread: &mut Thread<String>) -> u64 {
    thread.queue().push_back(Draft {
        text: "prompt".into(),
        attachments: vec![json!("attachment")],
    });
    let turn = thread.begin(binding(), false).expect("begin");
    assert!(turn.resume.is_none());
    turn.id
}

#[test]
fn durable_checkpoint_separates_interrupted_work_and_keeps_the_high_water_mark() {
    let mut thread = Thread::default();
    let first = begin(&mut thread);
    thread.finish(first, None, None).unwrap();
    let second = begin(&mut thread);
    thread
        .record(
            second,
            Entry {
                role: Role::Assistant,
                text: "partial".into(),
            },
        )
        .unwrap();
    let bytes = serde_json::to_string(&thread.snapshot()).unwrap();
    assert!(!bytes.contains("private") && !bytes.contains("attachment"));
    let (mut restored, partial) =
        Thread::<String>::recover(serde_json::from_str(&bytes).unwrap()).unwrap();
    assert_eq!(partial.unwrap().messages.last().unwrap().text, "partial");
    assert_eq!(restored.before(None, 1)[0].id, first);
    restored.rewind(0).unwrap();
    let (mut restarted, _) = Thread::recover(restored.snapshot()).unwrap();
    assert!(begin(&mut restarted) > second);
}

#[test]
fn replay_refuses_gaps_and_failed_persistence_does_not_advance_the_cursor() {
    let mut log = Timeline::default();
    let item = || Entry {
        role: Role::Activity,
        text: "working".into(),
    };
    assert!(
        log.append(1, item(), |_| Err(std::io::Error::other("fixture").into()))
            .is_err()
    );
    assert_eq!(log.append(1, item(), |_| Ok(())).unwrap(), 1);
    log.append(1, item(), |_| Ok(())).unwrap();
    let suffix = log.after(1).unwrap().to_vec();
    assert!(Timeline::replay(0, suffix.clone()).is_err());
    let retained = Timeline::replay(1, suffix).unwrap();
    assert!(retained.after(0).is_err());
    assert_eq!(retained.after(1).unwrap()[0].cursor, 2);
}

#[test]
fn selective_restore_rejects_drift_before_any_file_changes() {
    let before = Snapshot::from([("a".into(), 1), ("removed".into(), 1)]);
    let after = Snapshot::from([("a".into(), 2), ("added".into(), 2)]);
    let changes = Changes::between(&before, &after);
    assert_eq!(changes.paths().count(), 3);
    let mut current = after.clone();
    current.insert("a".into(), 3);
    assert!(
        changes
            .restore(&["removed", "a"], &current, |_| panic!("drift"))
            .is_err()
    );
    changes
        .restore(&["removed", "added"], &current, |batch| {
            assert_eq!(batch.len(), 2);
            assert_eq!(batch[0].expected, None);
            assert_eq!(batch[0].replacement, Some(&1));
            assert_eq!(batch[1].replacement, None);
            Ok(())
        })
        .unwrap();
}
