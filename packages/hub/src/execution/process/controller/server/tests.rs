use super::*;
use crate::execution::routing::gateway::{Relay, worker};
use std::{collections::BTreeMap, sync::Arc};

fn exchange(server: &mut Server, relay: &Arc<Relay>, action: Action) -> Reply {
    let root = server.root.clone();
    let receipt = server.receipt.clone();
    let client =
        std::thread::spawn(move || super::super::call(&root, &receipt, &receipt.owner, action));
    let until = Instant::now() + Duration::from_secs(5);
    while !client.is_finished() {
        assert!(!server.poll_gateway(relay));
        assert!(Instant::now() < until, "controller exchange did not settle");
        std::thread::sleep(Duration::from_millis(1));
    }
    client
        .join()
        .expect("controller client thread")
        .expect("controller reply")
}

#[test]
fn gateway_controller_exchanges_full_inventory_and_endpoint_checks_above_four_kib() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let birth = native::identity(std::process::id()).unwrap().unwrap();
    let receipt = Receipt {
        version: 1,
        socket: temp.path().join("g.sock"),
        generation: crate::workspaces::model::id().unwrap(),
        target: "gateway".into(),
        owner: Owner::new(crate::workspaces::model::id().unwrap()).unwrap(),
    };
    let mut server = Server::bind(
        temp.path().into(),
        temp.path().join("controller.json"),
        receipt,
        &birth,
        true,
    )
    .unwrap();
    let relay = Arc::new(Relay::default());
    let mut guards = BTreeMap::new();
    for index in 0..4096 {
        let host = format!(
            "route{index:04}.{}.{}.{}.localhost",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63)
        );
        relay
            .reserve(&host, &"w".repeat(32), &"g".repeat(32))
            .unwrap();
        guards.insert(host, birth.clone());
    }
    let command = Action::Gateway {
        command: serde_json::to_value(worker::Command::CheckEndpoints { guards }).unwrap(),
    };
    assert!(serde_json::to_vec(&command).unwrap().len() > 4096);
    let checked = exchange(&mut server, &relay, command);
    assert!(checked.accepted);
    assert_eq!(checked.resource.unwrap().unwrap(), serde_json::Value::Null);
    let status = exchange(&mut server, &relay, Action::Status);
    assert!(status.accepted);
    assert!(serde_json::to_vec(&status).unwrap().len() > 4096);
    let snapshot: worker::Snapshot =
        serde_json::from_value(status.resource.unwrap().unwrap()).unwrap();
    assert_eq!(snapshot, relay.snapshot().unwrap());
    assert_eq!(snapshot.routes.len(), 4096);
}

#[test]
fn a_client_that_gives_up_never_stops_the_guard_and_later_exchanges_still_answer() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let birth = native::identity(std::process::id()).unwrap().unwrap();
    let receipt = Receipt {
        version: 1,
        socket: temp.path().join("c.sock"),
        generation: crate::workspaces::model::id().unwrap(),
        target: "stack".into(),
        owner: Owner::new(crate::workspaces::model::id().unwrap()).unwrap(),
    };
    let mut server = Server::bind(
        temp.path().into(),
        temp.path().join("controller.json"),
        receipt.clone(),
        &birth,
        false,
    )
    .unwrap();
    // A caller whose exchange budget expired before the guard accepted it.
    drop(std::os::unix::net::UnixStream::connect(&receipt.socket).unwrap());
    // An abandoned connection is not a guard failure.
    assert!(!server.poll(false));
    let root = temp.path().to_path_buf();
    let client = std::thread::spawn(move || {
        super::super::call(&root, &receipt, &receipt.owner, Action::Status)
    });
    let until = Instant::now() + Duration::from_secs(5);
    while !client.is_finished() {
        assert!(!server.poll(false));
        assert!(Instant::now() < until, "controller exchange did not settle");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(client.join().unwrap().expect("status reply").accepted);
}

#[test]
fn gateway_controller_oversized_reply_preserves_identity_and_returns_protocol_error() {
    let birth = native::identity(std::process::id()).unwrap().unwrap();
    let reply = Reply {
        accepted: true,
        guard: birth,
        generation: "acme-generation".into(),
        manager: "acme-manager".into(),
        elapsed_ms: None,
        resource: Some(Ok(serde_json::Value::String(
            "x".repeat(super::super::REPLY_LIMIT),
        ))),
    };
    let bytes = super::super::encode_reply(reply).unwrap();
    let reply: Reply = serde_json::from_slice(&bytes).unwrap();
    assert!(reply.accepted);
    assert_eq!(reply.manager, "acme-manager");
    assert_eq!(reply.resource.unwrap().unwrap_err().code, "guard_protocol");
}
