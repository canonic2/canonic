use super::{Thread, begin, binding};
use canonic_agent_kit::{
    Error,
    dispatch::journal::stream::{Assistant, Kind, Node, NodeKind, Projection, Root, Status, Step},
};

fn step(name: &str, kind: Kind) -> Step {
    Step {
        attempt: 1,
        provider_turn: "root".into(),
        item: name.into(),
        kind,
        status: Status::Running,
    }
}

#[test]
fn stale_streams_cannot_stop_the_current_attempt_or_read_private_rows() {
    let mut thread = Thread::default();
    let id = begin(&mut thread);
    let saved = thread.snapshot().interrupted.unwrap();
    let mut bad = saved.clone();
    bad.messages[0].text = "a different thread".into();
    let mut old = saved.clone();
    old.id += 1;
    let mut another = binding();
    another.account = "other".into();
    let owner = binding();
    let root = Root {
        binding: &owner,
        provider_turn: "root",
        stored: &saved,
    };
    for source in [
        Root {
            binding: &another,
            ..root
        },
        Root {
            provider_turn: " ",
            ..root
        },
        Root {
            stored: &bad,
            ..root
        },
        Root {
            stored: &old,
            ..root
        },
    ] {
        assert!(thread.stream_failed(&source).is_err());
        thread.check_attempt(id).unwrap();
    }
    thread.finish(id, None, None).unwrap();
    assert!(thread.stream_failed(&root).is_err());
}

fn node(id: &str, kind: NodeKind) -> Node {
    Node {
        attempt: 1,
        provider_turn: "root".into(),
        id: id.into(),
        kind,
        status: Status::Running,
    }
}

#[test]
fn repeated_step_read_failure_reports_once_and_a_later_projection_can_recover() {
    for recover in [false, true] {
        let mut thread = Thread::default();
        let id = begin(&mut thread);
        let saved = thread.snapshot().interrupted.unwrap();
        let root = Root {
            binding: &binding(),
            provider_turn: "root",
            stored: &saved,
        };
        let mut warnings = 0;
        let mut failure = thread.stream_failed(&root).unwrap();
        let corrupt = Projection {
            steps: vec![
                step("same", Kind::SharedCompaction),
                step("same", Kind::Reasoning),
            ],
            ..Projection::default()
        };
        for query in [
            Err(Error::invalid("sensitive storage failure")),
            Ok(corrupt),
        ] {
            let result = failure.commit(
                query,
                || warnings += 1,
                |journal, changes| {
                    assert!(changes.is_none());
                    assert_eq!(journal.history.last().unwrap().id, id);
                    Err(Error::invalid("refused"))
                },
            );
            assert!(result.is_err());
        }
        let refreshed = if recover {
            Ok(Projection {
                steps: vec![step("retry", Kind::SharedCompaction)],
                nodes: vec![node("shared", NodeKind::Other { native: None })],
                messages: Vec::new(),
            })
        } else {
            Err(Error::invalid("still unavailable"))
        };
        failure
            .commit(
                refreshed,
                || warnings += 1,
                |_, changes| {
                    if recover {
                        let edits = changes.unwrap();
                        assert!(edits.steps[0].status == Status::Interrupted);
                        assert_eq!(edits.nodes.len(), 0);
                    } else {
                        assert!(changes.is_none());
                    }
                    Ok(())
                },
            )
            .unwrap();
        assert!(
            failure
                .commit(
                    Ok(Projection::default()),
                    || panic!("already settled"),
                    |_, _| panic!("duplicate write")
                )
                .is_err()
        );
        assert_eq!(warnings, 1);
        assert_eq!(thread.history()[0].id, id);
        assert!(begin(&mut thread) > id);
    }
}

#[test]
fn a_shared_node_or_foreign_message_is_never_ended_with_a_compaction() {
    let mut thread = Thread::default();
    begin(&mut thread);
    let saved = thread.snapshot().interrupted.unwrap();
    let root = Root {
        binding: &binding(),
        provider_turn: "root",
        stored: &saved,
    };
    let mut failure = thread.stream_failed(&root).unwrap();
    let compact = |id: &str| NodeKind::Other {
        native: Some(id.into()),
    };
    let rows = Projection {
        steps: vec![
            Step {
                status: Status::Pending,
                ..step(
                    "compaction",
                    Kind::Compaction {
                        node: "n".into(),
                        native: "own".into(),
                    },
                )
            },
            Step {
                status: Status::Waiting,
                ..step(
                    "reply",
                    Kind::Reply {
                        message: "m".into(),
                    },
                )
            },
        ],
        nodes: vec![
            node("n", compact("different")),
            node("shared", compact("own")),
            Node {
                provider_turn: "child".into(),
                ..node("other", NodeKind::Reasoning)
            },
            Node {
                status: Status::Failed,
                ..node("failed", NodeKind::Reply)
            },
            Node {
                status: Status::Pending,
                ..node("standalone", NodeKind::Reasoning)
            },
        ],
        messages: vec![
            Assistant {
                id: "m".into(),
                attempt: 2,
                streaming: true,
            },
            Assistant {
                id: "m".into(),
                attempt: 1,
                streaming: false,
            },
            Assistant {
                id: "other".into(),
                attempt: 1,
                streaming: true,
            },
        ],
    };
    failure
        .commit(
            Ok(rows),
            || panic!("valid read"),
            |_, changes| {
                let edits = changes.unwrap();
                assert_eq!(edits.steps.len(), 2);
                assert!(edits.steps.iter().all(|s| s.status == Status::Interrupted));
                assert_eq!(edits.messages.len(), 0);
                assert_eq!(edits.nodes.len(), 1);
                assert_eq!(edits.nodes[0].id, "standalone");
                assert!(edits.nodes[0].status == Status::Interrupted);
                Ok(())
            },
        )
        .unwrap();
}

#[test]
fn a_dropped_failure_needs_reconciliation_and_cannot_steer() {
    let mut thread = Thread::default();
    let turn = begin(&mut thread);
    let saved = thread.snapshot().interrupted.unwrap();
    let root = Root {
        binding: &binding(),
        provider_turn: "root",
        stored: &saved,
    };
    drop(thread.stream_failed(&root).unwrap());
    assert!(thread.check_attempt(turn).is_err());
    assert_eq!(thread.snapshot().interrupted.unwrap().id, turn);
}

#[cfg(feature = "workflow-sqlite")]
mod store {
    use super::{
        Assistant, Error, Kind, Node, NodeKind, Projection, Root, Status, Step, Thread, begin,
        binding, node, step,
    };
    use canonic_agent_kit::dispatch::{
        Entry, Role,
        journal::Snapshot,
        workflow::{
            Store,
            shared::{Entries, Shared},
        },
    };
    use serde_json::{Value, json};
    fn open(path: &tempfile::TempDir) -> Shared {
        Store::new(path.path().canonicalize().expect("root"))
            .expect("store")
            .shared()
            .expect("database")
    }

    fn seed(db: &mut Shared, saved: &Snapshot) {
        let rows = [
            step(
                "reply",
                Kind::Reply {
                    message: "m".into(),
                },
            ),
            step("thinking", Kind::Reasoning),
            step(
                "compact",
                Kind::Compaction {
                    node: "compact".into(),
                    native: "provider-id".into(),
                },
            ),
            step("tool", Kind::Other),
            Step {
                attempt: 2,
                ..step("later", Kind::SharedCompaction)
            },
            Step {
                provider_turn: "child".into(),
                ..step("child", Kind::Reasoning)
            },
            Step {
                status: Status::Completed,
                ..step("closed", Kind::Reasoning)
            },
        ];
        let nodes = [
            node("reply", NodeKind::Reply),
            node("thinking", NodeKind::Reasoning),
            node(
                "compact",
                NodeKind::Other {
                    native: Some("provider-id".into()),
                },
            ),
        ];
        db.transaction(|tx| {
            for row in &rows {
                tx.set(&format!("items/{}", row.item), &json!(row))?;
            }
            for row in &nodes {
                tx.set(&format!("nodes/{}", row.id), &json!(row))?;
            }
            tx.set("journal", &json!(saved))?;
            tx.set("run", &json!("running"))?;
            tx.set(
                "assistant/m",
                &json!(Assistant {
                    id: "m".into(),
                    attempt: 1,
                    streaming: true
                }),
            )?;
            tx.set("message/m", &json!("visible"))
        })
        .expect("seed");
    }

    fn read(tx: &Entries<'_>) -> canonic_agent_kit::Result<Projection> {
        Ok(Projection {
            steps: tx
                .entries::<Step>("items/", 10, 8192)?
                .into_iter()
                .map(|(_, v)| v)
                .collect(),
            nodes: tx
                .entries::<Node>("nodes/", 10, 8192)?
                .into_iter()
                .map(|(_, v)| v)
                .collect(),
            messages: tx
                .entries::<Assistant>("assistant/", 10, 8192)?
                .into_iter()
                .map(|(_, v)| v)
                .collect(),
        })
    }

    fn verify(dir: &tempfile::TempDir, thread: &Thread<String>) {
        let saved = open(dir)
            .transaction(|tx| {
                assert_eq!(tx.get::<String>("run")?.as_deref(), Some("failed"));
                assert_eq!(tx.get::<String>("message/m")?.as_deref(), Some("visible"));
                for (name, row) in tx.entries::<Value>("items/", 10, 8192)? {
                    let expected = match name.as_str() {
                        "items/reply" | "items/thinking" | "items/compact" => "interrupted",
                        "items/closed" => "completed",
                        _ => "running",
                    };
                    assert_eq!(row["status"], expected);
                }
                let rows = read(tx)?;
                assert_eq!(rows.nodes.len(), 3);
                assert!(rows.nodes.iter().all(|n| n.status == Status::Interrupted));
                assert!(!rows.messages[0].streaming);
                tx.get::<Snapshot>("journal")
            })
            .expect("committed state")
            .expect("committed state");
        let (restored, partial) = Thread::<String>::recover(saved).expect("committed state");
        assert!(partial.is_none());
        for view in [thread, &restored] {
            assert_eq!(view.history()[0].messages.len(), 2);
            assert_eq!(view.history()[0].messages[1].text, "visible");
        }
    }

    #[test]
    fn a_failed_stream_interrupts_its_own_nodes_and_only_the_stored_reply_survives() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = open(&dir);
        let mut thread = Thread::default();
        let id = begin(&mut thread);
        let reply = |text: &str| Entry {
            role: Role::Assistant,
            text: text.into(),
        };
        thread.record(id, reply("visible")).unwrap();
        seed(&mut db, &thread.snapshot());
        thread
            .record(id, reply("hidden unfinished paragraph"))
            .unwrap();
        let journal = db
            .transaction(|tx| tx.get::<Snapshot>("journal"))
            .unwrap()
            .unwrap();
        let root = Root {
            binding: &binding(),
            provider_turn: "root",
            stored: journal.interrupted.as_ref().unwrap(),
        };
        let mut failure = thread.stream_failed(&root).unwrap();
        for abort in [true, false] {
            let projection = db.transaction(read);
            let result = failure.commit(
                projection,
                || panic!("projection unavailable"),
                |journal, edits| {
                    db.transaction(|tx| {
                        assert_eq!(tx.get::<String>("run")?.as_deref(), Some("running"));
                        assert!(
                            tx.get::<Snapshot>("journal")?
                                .unwrap()
                                .interrupted
                                .is_some()
                        );
                        assert!(read(tx)?.messages[0].streaming);
                        let edits = edits.unwrap();
                        assert_eq!(edits.steps.len(), 3);
                        for item in &edits.steps {
                            let key = format!("items/{}", item.item);
                            assert!(tx.get::<Step>(&key)?.unwrap().status == Status::Running);
                            tx.set(&key, &json!(item))?;
                        }
                        for item in &edits.nodes {
                            tx.set(&format!("nodes/{}", item.id), &json!(item))?;
                        }
                        for item in &edits.messages {
                            tx.set(&format!("assistant/{}", item.id), &json!(item))?;
                        }
                        tx.set("journal", &json!(journal))?;
                        tx.set("run", &json!("failed"))?;
                        if abort {
                            return Err(Error::invalid("rollback"));
                        }
                        Ok(())
                    })
                },
            );
            assert_eq!(result.is_err(), abort);
        }
        drop(db);
        verify(&dir, &thread);
        assert!(begin(&mut thread) > id);
    }
}
