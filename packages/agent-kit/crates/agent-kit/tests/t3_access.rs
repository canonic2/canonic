//! Late permission checks on an authenticated outside connection.
#![cfg(feature = "relay")]

#[cfg(feature = "t3-links")]
#[path = "t3_access/threads.rs"]
mod threads;

use canonic_agent_kit::{
    dispatch::t3::{
        policy::{Mode, Summary},
        remote::{
            Remote,
            access::{Access, Action, Denial, Grant, Guard, Interaction, Invocation, Modes},
        },
    },
    mcp::{Connection, Protocol, Wire},
    relay,
};
use canonic_mcp_kit::{
    Catalog, Inbound, ModernOptions, ServerInfo, Session, SessionOptions, Tool, rpc,
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
    time::{Duration, Instant},
};

fn modes(runtime: Mode) -> Modes {
    Modes {
        runtime,
        interaction: Interaction::Default,
    }
}

fn managed(limits: &Value) -> Summary {
    Summary::read(&json!({"organization":"Acme","lockedSettings":[],"limits":limits}))
        .expect("managed policy")
}

fn grant(access: Access, link: Option<&str>, now: Instant) -> Grant {
    Grant::new(
        access,
        link.map(str::to_owned),
        now + Duration::from_secs(30),
    )
}

#[test]
fn effective_access_is_the_intersection_of_the_request_link_and_server_limits() {
    let now = Instant::now();
    let read = grant(Access::ReadOnly, None, now);
    let broad = modes(Mode::FullAccess);
    let view = read.scope(now, None, Some(broad)).unwrap();
    assert_eq!(view.modes(), Err(Denial::ReadOnly));
    assert!(view.workflow().is_err());
    assert!(view.full().is_err());
    let peer = grant(Access::Write(Mode::Auto), Some("peer"), now);
    let policy = managed(&json!({"maxRuntimeMode":"auto-accept-edits"}));
    let edit = modes(Mode::AutoAcceptEdits);
    let scope = peer.scope(now, Some(&policy), Some(broad)).unwrap();
    assert_eq!(scope.modes(), Ok(edit));
    assert_eq!(scope.link(), Some("peer"));
    scope.workflow().unwrap();
    assert_eq!(scope.full(), Err(Denial::Runtime));
    assert_eq!(
        scope.control(broad, Some("peer"), Action::Stop),
        Err(Denial::Runtime)
    );
    assert_eq!(
        scope.control(edit, None, Action::Stop),
        Err(Denial::Unavailable)
    );
    let narrow = Modes {
        interaction: Interaction::Plan,
        ..broad
    };
    let plan = peer.scope(now, None, Some(narrow)).unwrap();
    assert_eq!(plan.modes().unwrap().runtime, Mode::Auto);
    assert_eq!(
        plan.control(edit, Some("peer"), Action::Stop),
        Err(Denial::Interaction)
    );
    assert_eq!(
        plan.control(broad, Some("peer"), Action::Stop),
        Err(Denial::Runtime)
    );
    let limited = peer.scope(now, Some(&policy), Some(narrow)).unwrap();
    assert_eq!(limited.workflow(), Err(Denial::Interaction));
    assert!(
        peer.scope(now + Duration::from_secs(30), None, None)
            .is_err()
    );
    for limits in [
        json!({"linkedEnvironments":false}),
        json!({"mcpGateway":false}),
        json!({"clients":["desktop"]}),
    ] {
        assert!(peer.scope(now, Some(&managed(&limits)), None).is_err());
    }
}

#[test]
fn a_child_can_inherit_lower_provider_modes_but_not_select_an_unranked_agent_mode() {
    let allowed = modes(Mode::Auto);
    let supported = [
        Mode::FullAccess,
        Mode::ApprovalRequired,
        Mode::AutoAcceptEdits,
    ];
    let child = allowed
        .child(None, Some(Interaction::Plan), &supported)
        .unwrap();
    assert_eq!(child.runtime, Mode::AutoAcceptEdits);
    assert_eq!(child.interaction, Interaction::Plan);
    assert_eq!(
        allowed.child(Some(Mode::Auto), None, &supported),
        Err(Denial::Unsupported)
    );
    assert_eq!(
        child.child(Some(Mode::FullAccess), None, &[]),
        Err(Denial::Runtime)
    );
    assert_eq!(
        child.child(None, Some(Interaction::Default), &[]),
        Err(Denial::Interaction)
    );
    assert_eq!(
        allowed
            .child(None, None, &[Mode::FullAccess])
            .unwrap()
            .runtime,
        Mode::ApprovalRequired
    );
    assert_eq!(allowed.child(None, None, &[]).unwrap(), allowed);
    let now = Instant::now();
    let caller = grant(Access::Write(Mode::Auto), None, now);
    let scope = caller.scope(now, None, None).unwrap();
    let current = json!("already-active");
    for (id, role) in [("_t3/session-mode", None), ("custom", Some("mode"))] {
        scope.option(id, role, &current, Some(&current)).unwrap();
        assert_eq!(
            scope.option(id, role, &json!("changed"), Some(&current)),
            Err(Denial::Runtime)
        );
    }
    scope
        .option("speed", Some("tier"), &json!("fast"), None)
        .unwrap();
    assert_eq!(
        scope.control(child, None, Action::Send { native_child: true }),
        Err(Denial::Child)
    );
    let owner = grant(Access::Write(Mode::FullAccess), None, now);
    owner
        .scope(now, None, None)
        .unwrap()
        .option("_t3/session-mode", None, &json!("chosen"), None)
        .unwrap();
}

#[cfg(feature = "t3-links")]
#[test]
fn request_limits_are_strict_but_rename_and_sender_hints_never_grant_access() {
    use canonic_agent_kit::dispatch::t3::remote::access::headers::{Hints, Sender, read, write};
    let now = Instant::now();
    let peer = grant(Access::Write(Mode::FullAccess), Some("real-link"), now);
    let local = grant(Access::Write(Mode::FullAccess), None, now);
    let hints = Hints {
        label: Some("🌱".repeat(110)),
        sender: Some(Sender {
            environment: "other/host".into(),
            thread: "thread".into(),
            title: "Review / café".into(),
        }),
        cursor: Some("last:3".into()),
    };
    let limit = Modes {
        runtime: Mode::AutoAcceptEdits,
        interaction: Interaction::Plan,
    };
    let fields = write(limit, &hints).unwrap();
    let raw = || fields.iter().map(|(key, value)| (*key, value.as_str()));
    let (scope, decoded) = read(&peer, now, None, raw()).unwrap();
    assert_eq!(scope.modes(), Ok(limit));
    assert_eq!(scope.link(), Some("real-link"));
    assert_eq!(decoded.cursor.as_deref(), Some("last:3"));
    assert_eq!(decoded.label.unwrap().chars().count(), 100);
    let sender = decoded.sender.unwrap();
    assert_eq!(sender.environment, "other/host");
    assert_eq!(sender.title, "Review / café");
    let (scope, ignored) = read(&local, now, None, raw()).unwrap();
    assert_eq!(scope.modes(), Ok(limit));
    assert!(ignored.label.is_none() && ignored.cursor.is_none() && ignored.sender.is_none());
    for value in [
        "auto",
        "unknown/default",
        "full-access/plan/more",
        "auto/",
        "auto/unknown",
    ] {
        assert!(matches!(
            read(&peer, now, None, [("T3-Mode-Limit", value)]),
            Err(Denial::Invalid)
        ));
    }
    assert!(
        read(
            &peer,
            now,
            None,
            raw().chain([("T3-Mode-Limit", "auto/default")])
        )
        .is_err()
    );
    let (_, bad) = read(
        &peer,
        now,
        None,
        [
            ("t3-sender-thread", "env/thread/%ff"),
            ("t3-link-label", "%xx"),
            ("t3-question-cursor", "bad\n"),
        ],
    )
    .unwrap();
    assert!(bad.label.is_none() && bad.sender.is_none() && bad.cursor.is_none());
}

struct Endpoint<'a> {
    server: Session,
    list: Option<Value>,
    accepted: &'a RefCell<Vec<String>>,
}

impl Wire for Endpoint<'_> {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        Ok(match self.server.receive_value(frame) {
            Inbound::Initialize { id, .. } => Some(
                self.server
                    .accept_initialize(id, &ServerInfo::new("acme", "1")),
            ),
            Inbound::Ignored => None,
            Inbound::Reply(reply) => Some(reply),
            Inbound::Tool { id, call } => {
                let response = if call.name == "t3_thread_list" {
                    self.list.take()
                } else {
                    None
                };
                self.accepted.borrow_mut().push(call.name);
                assert!(self.server.finish(&id));
                Some(rpc::success(
                    id,
                    json!({"content":[],"structuredContent":response.unwrap_or(call.arguments)}),
                ))
            }
            _ => panic!("unexpected operation"),
        })
    }
}

fn endpoint(accepted: &RefCell<Vec<String>>) -> Endpoint<'_> {
    let tools: Vec<_> = [
        "t3_thread_launch",
        "t3_thread_send",
        "t3_thread_list",
        "delegate_task",
    ]
    .into_iter()
    .map(|name| Tool::new(name, "Operation", json!({"type":"object"})))
    .collect();
    let options = SessionOptions {
        modern: Some(ModernOptions::new(ServerInfo::new("acme", "1"))),
        ..SessionOptions::default()
    };
    Endpoint {
        server: Session::new(
            Arc::new(Catalog::new(tools).expect("tool catalog")),
            options,
        ),
        list: None,
        accepted,
    }
}

#[test]
fn live_policy_is_rechecked_before_each_effect_and_reconciliation_on_both_mcp_profiles() {
    for protocol in [Protocol::Initialize, Protocol::Discover] {
        let accepted = RefCell::new(Vec::new());
        let channel = Connection::open(
            endpoint(&accepted),
            protocol,
            &json!({"name":"app","version":"1"}),
            &json!({}),
        )
        .unwrap();
        let caller = RefCell::new(grant(
            Access::Write(Mode::Auto),
            Some("peer"),
            Instant::now(),
        ));
        let target = Cell::new(modes(Mode::ApprovalRequired));
        let connection = Guard::new(channel, |invocation| {
            let client = caller.borrow();
            let scope = client.scope(Instant::now(), None, None)?;
            match invocation {
                Invocation::List => Ok(()),
                Invocation::Call {
                    name: "t3_thread_list",
                    arguments,
                } if arguments["projectId"] == "acme" => Ok(()),
                Invocation::Call {
                    name: "t3_thread_launch",
                    arguments,
                } if arguments["projectId"] == "acme" => {
                    let selected = serde_json::from_value(arguments["runtimeMode"].clone())
                        .map_err(|_| Denial::Invalid)?;
                    scope.modes()?.child(Some(selected), None, &[])?;
                    Ok(())
                }
                Invocation::Call {
                    name: "t3_thread_send",
                    arguments,
                } if arguments["threadId"] == "one" => scope.control(
                    target.get(),
                    Some("peer"),
                    Action::Send {
                        native_child: false,
                    },
                ),
                Invocation::Call { .. } => Err(Denial::Unavailable),
            }
        });
        let mut remote = Remote::connect(connection).unwrap();
        remote
            .launch("id", Some("acme"), json!({"runtimeMode":"auto"}))
            .unwrap();
        assert!(
            remote
                .launch("denied", Some("acme"), json!({"runtimeMode":"full-access"}))
                .is_err()
        );
        let send = || json!({"threadId":"one","message":"question"});
        remote.call("t3_thread_send", send()).unwrap();
        target.set(modes(Mode::FullAccess));
        assert!(remote.call("t3_thread_send", send()).is_err());
        assert!(remote.call("delegate_task", json!({})).is_err());
        let lookup = remote.reconcile("id").unwrap();
        assert_eq!(lookup["structuredContent"]["clientRequestId"], "id");
        caller.borrow_mut().revoke();
        assert!(remote.reconcile("id").is_err());
        assert_eq!(
            accepted.borrow().as_slice(),
            ["t3_thread_launch", "t3_thread_send", "t3_thread_list"]
        );
    }
}
