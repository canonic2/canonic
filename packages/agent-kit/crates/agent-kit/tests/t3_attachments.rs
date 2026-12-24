//! Real private SQLite, MCP sessions and bounded local upload streams.
#![cfg(feature = "t3-attachments")]

use canonic_agent_kit::{
    Error, Result,
    dispatch::{
        t3::{
            attachments::{
                self as files, Actor, DISCARD, Message, PREPARE, Receipt, SEND, Target, Upload,
            },
            policy::Mode,
            remote::{
                Remote,
                access::{Access, Grant, Interaction, Modes, Scope},
            },
        },
        workflow::{
            Store,
            shared::{Entries, Shared},
        },
    },
    mcp::{Connection, Protocol, Wire},
    relay,
};
use canonic_mcp_kit::{
    Catalog, Inbound, ModernOptions, ServerInfo, Session, SessionOptions, ToolResult, rpc,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;

fn open(root: &tempfile::TempDir) -> Shared {
    Store::new(root.path().canonicalize().expect("private directory"))
        .expect("host")
        .shared()
        .expect("store")
}

fn grant(access: Access) -> Grant {
    Grant::new(
        access,
        Some("paired".into()),
        Instant::now() + Duration::from_secs(60),
    )
}
fn actor<'a>(scope: &'a Scope<'a>) -> Actor<'a> {
    Actor {
        scope,
        namespace: "client",
        thread: None,
    }
}
fn target() -> Target<'static> {
    Target {
        thread: "one",
        origin: Some("paired"),
        archived: false,
        native_child: false,
        modes: Modes {
            runtime: Mode::Auto,
            interaction: Interaction::Default,
        },
    }
}
fn meta() -> Value {
    json!({"name":"data.txt","mimeType":"text/plain","sizeBytes":4,"type":"file"})
}
fn submit(row: &Value) -> Value {
    json!({"threadId":"one","clientRequestId":"stable","message":"Review","attachments":[row]})
}

fn queue(db: &Entries<'_>, message: Message<'_>) -> Result<Receipt> {
    if db.get::<Value>("queue")?.is_some() {
        return Err(Error::invalid("duplicate queue entry"));
    }
    let mut row = json!({"id":message.id,"thread":message.thread,
        "message":message.text,"sender":message.sender});
    row["attachments"] = Value::Array(message.attachments);
    db.set("queue", &row)?;
    Ok(Receipt {
        run_id: "run-1".into(),
        status: "queued".into(),
    })
}

fn stage(store: &mut Shared, caller: Actor<'_>) -> Value {
    let ticket =
        files::prepare(store, caller, &json!({"upload":meta()}), None, 10).expect("prepared");
    files::receive(
        store,
        ticket["relativeUrl"].as_str().expect("route"),
        &b"test"[..],
        11,
    )
    .expect("upload");
    let mut row = meta();
    row["id"].clone_from(&ticket["attachmentId"]);
    row
}

struct Server {
    session: Session,
    store: Shared,
    origin: Url,
    grant: Grant,
}
impl Server {
    fn new(root: &tempfile::TempDir, origin: &Url) -> Self {
        let catalog = Catalog::new(files::tools().to_vec()).expect("catalog");
        let options = SessionOptions {
            modern: Some(ModernOptions::new(ServerInfo::new("server", "1"))),
            ..SessionOptions::default()
        };
        Self {
            session: Session::new(Arc::new(catalog), options),
            store: open(root),
            origin: origin.clone(),
            grant: grant(Access::Write(Mode::Auto)),
        }
    }
}

impl Wire for Server {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        let reply = match self.session.receive_value(frame) {
            Inbound::Initialize { id, .. } => self
                .session
                .accept_initialize(id, &ServerInfo::new("server", "1")),
            Inbound::Ignored => return Ok(None),
            Inbound::Reply(reply) => reply,
            Inbound::Tool { id, call } => {
                let scope = self
                    .grant
                    .scope(Instant::now(), None, None)
                    .expect("current grant");
                let caller = actor(&scope);
                let args = &call.arguments;
                let result = match call.name.as_str() {
                    PREPARE => {
                        files::prepare(&mut self.store, caller, args, Some(&self.origin), 10)
                    }
                    DISCARD => files::discard(&mut self.store, caller, args),
                    SEND => files::send(&mut self.store, caller, &target(), args, 20, queue),
                    _ => panic!("unexpected operation"),
                };
                assert!(self.session.finish(&id));
                let output = match result {
                    Ok(value) => ToolResult::structured(value, false),
                    Err(_) => ToolResult::structured(json!({"code":"invalid_request"}), true),
                };
                rpc::success(id, json!(output))
            }
            _ => panic!("unexpected frame"),
        };
        Ok(Some(reply))
    }
}

// Exercise the exact bytes on a single controlled loopback connection.
// This fixture only accepts the fixed request written below.
fn transfer(store: &mut Shared, listener: &TcpListener, url: &Url, bytes: &[u8]) -> Result<()> {
    let address = listener.local_addr().expect("bound");
    assert_eq!(url.port(), Some(address.port()));
    let mut peer = TcpStream::connect(address).expect("loopback");
    let (mut server, _) = listener.accept().expect("client");
    let limit = Some(Duration::from_secs(5));
    server.set_read_timeout(limit).expect("deadline");
    peer.set_read_timeout(limit).expect("deadline");
    write!(
        peer,
        "POST {} HTTP/1.1\r\nHost: {address}\r\nContent-Length: {}\r\n\r\n",
        url.path(),
        bytes.len()
    )
    .expect("request");
    peer.write_all(bytes).expect("payload");
    let mut request = BufReader::new(&server);
    let mut first = String::new();
    request.read_line(&mut first).expect("request line");
    let path = first
        .strip_prefix("POST ")
        .and_then(|s| s.strip_suffix(" HTTP/1.1\r\n"))
        .expect("route");
    let mut lines = request.by_ref().lines();
    assert_eq!(
        lines.next().expect("host").expect("field"),
        format!("Host: {address}")
    );
    assert_eq!(
        lines.next().expect("length").expect("field"),
        "Content-Length: 4"
    );
    assert_eq!(lines.next().expect("end").expect("field"), "");
    files::receive(store, path, request.take(4), 15)?;
    server
        .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
        .expect("response");
    let mut status = String::new();
    BufReader::new(peer).read_line(&mut status).expect("status");
    assert_eq!(status, "HTTP/1.1 204 No Content\r\n");
    Ok(())
}

#[test]
fn both_profiles_post_exact_bytes_and_recover_one_accepted_send_after_discard() {
    for profile in [Protocol::Initialize, Protocol::Discover] {
        let root = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let origin = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let connect = || {
            let channel = Connection::open(
                Server::new(&root, &origin),
                profile,
                &json!({"name":"app","version":"1"}),
                &json!({}),
            )
            .expect("channel");
            Remote::connect(channel).expect("remote")
        };
        let mut host = open(&root);
        let mut remote = connect();
        let upload = remote.prepare_upload(&origin, meta()).unwrap();
        let row = upload
            .post(b"test", 15, |url, bytes| {
                transfer(&mut host, &listener, url, bytes)
            })
            .unwrap();
        let receipt = remote.send_attachments("one", submit(&row)).unwrap();
        assert_eq!(receipt["status"], "queued");
        assert_eq!(receipt["runId"], "run-1");
        remote.discard_upload(&upload).unwrap();
        drop(remote);
        let mut restored = connect();
        assert_eq!(
            restored.send_attachments("one", submit(&row)).unwrap(),
            receipt
        );
        let mut changed = submit(&row);
        changed["message"] = json!("Other");
        assert!(restored.send_attachments("one", changed).is_err());
        assert!(restored.discard_upload(&upload).is_err());
        let entry = host
            .transaction(|tx| tx.get::<Value>("queue"))
            .unwrap()
            .unwrap();
        assert_eq!(entry["id"], receipt["messageId"]);
        let owned = entry["attachments"][0]["id"].as_str().unwrap();
        assert_ne!(Some(owned), row["id"].as_str());
        assert_eq!(files::read(&mut host, "one", owned).unwrap(), b"test");
        assert!(files::read(&mut host, "other", owned).is_err());
        files::release(&mut host, "one", owned).unwrap();
        assert!(files::read(&mut host, "one", owned).is_err());
    }
}

#[test]
fn the_same_ticket_cannot_replace_bytes_and_a_short_stream_can_retry() {
    let root = tempfile::tempdir().unwrap();
    let mut store = open(&root);
    let grant = grant(Access::Write(Mode::Auto));
    let scope = grant.scope(Instant::now(), None, None).unwrap();
    let receipt = files::prepare(
        &mut store,
        actor(&scope),
        &json!({"upload":meta()}),
        None,
        3,
    )
    .unwrap();
    let path = receipt["relativeUrl"].as_str().unwrap();
    for bytes in [b"one".as_slice(), b"three".as_slice()] {
        assert!(files::receive(&mut store, path, bytes, 4).is_err());
    }
    let mut unbounded = std::io::repeat(42).take(100);
    assert!(files::receive(&mut store, path, &mut unbounded, 4).is_err());
    assert_eq!(unbounded.limit(), 95);
    files::receive(&mut store, path, &b"test"[..], 5).unwrap();
    files::receive(&mut open(&root), path, &b"test"[..], 6).unwrap();
    assert!(files::receive(&mut store, path, &b"next"[..], 7).is_err());
    assert!(files::receive(&mut store, path, &b"test"[..], 600_003).is_err());
    assert_eq!(files::sweep(&mut store, 86_400_004, 4).unwrap(), 0);
    assert_eq!(files::sweep(&mut store, 86_400_005, 4).unwrap(), 1);
}

#[test]
fn admission_and_claims_roll_back_together_and_reject_foreign_references() {
    let root = tempfile::tempdir().unwrap();
    let mut store = open(&root);
    let grant = grant(Access::Write(Mode::Auto));
    let scope = grant.scope(Instant::now(), None, None).unwrap();
    let caller = actor(&scope);
    let pending = stage(&mut store, caller);
    let mut input = submit(&pending);
    let rejected = files::send(&mut store, caller, &target(), &input, 13, |db, msg| {
        queue(db, msg)?;
        Err(Error::invalid("simulated refusal"))
    });
    assert!(rejected.is_err());
    assert!(
        store
            .transaction(|db| db.get::<Value>("queue"))
            .unwrap()
            .is_none()
    );
    let foreign = Actor {
        namespace: "other",
        ..caller
    };
    let discard = json!({"attachmentId":pending["id"]});
    assert!(files::discard(&mut store, foreign, &discard).is_err());
    assert!(files::send(&mut store, foreign, &target(), &input, 14, queue).is_err());
    input["attachments"] = json!([pending, pending]);
    assert!(files::send(&mut store, caller, &target(), &input, 14, queue).is_err());
    input["attachments"][1]["id"] = json!("other");
    assert!(files::send(&mut store, caller, &target(), &input, 14, queue).is_err());
    let mut changed = submit(&pending);
    changed["attachments"][0]["name"] = json!("forged");
    assert!(files::send(&mut store, caller, &target(), &changed, 14, queue).is_err());
    files::send(&mut store, caller, &target(), &submit(&pending), 15, queue).unwrap();
    files::discard(&mut store, caller, &discard).unwrap();
    let row = store
        .transaction(|db| db.get::<Value>("queue"))
        .unwrap()
        .unwrap();
    let id = row["attachments"][0]["id"].as_str().unwrap();
    files::release(&mut store, "one", id).unwrap();
    let chunks = store
        .transaction(|db| db.entries::<String>("agent-kit/t3/attachments/v1/chunks/", 10, 1000))
        .unwrap();
    assert_eq!(chunks, Vec::<(String, String)>::new());
}

#[test]
fn read_only_links_foreign_targets_and_archived_threads_cannot_make_or_replay_a_send() {
    let root = tempfile::tempdir().unwrap();
    let mut store = open(&root);
    let blocked = grant(Access::ReadOnly);
    let denied = blocked.scope(Instant::now(), None, None).unwrap();
    assert!(
        files::prepare(
            &mut store,
            actor(&denied),
            &json!({"upload":meta()}),
            None,
            1
        )
        .is_err()
    );
    let allowed = grant(Access::Write(Mode::Auto));
    let scope = allowed.scope(Instant::now(), None, None).unwrap();
    let caller = actor(&scope);
    let row = stage(&mut store, caller);
    let args = submit(&row);
    files::send(&mut store, caller, &target(), &args, 20, queue).unwrap();
    for destination in [
        Target {
            origin: Some("other"),
            ..target()
        },
        Target {
            archived: true,
            ..target()
        },
        Target {
            native_child: true,
            ..target()
        },
        Target {
            thread: "other",
            ..target()
        },
        Target {
            modes: Modes {
                runtime: Mode::FullAccess,
                ..target().modes
            },
            ..target()
        },
    ] {
        assert!(files::send(&mut store, caller, &destination, &args, 21, queue).is_err());
    }
    assert!(files::send(&mut store, actor(&denied), &target(), &args, 22, queue).is_err());
    assert!(
        files::discard(
            &mut store,
            actor(&denied),
            &json!({"attachmentId":row["id"]})
        )
        .is_err()
    );
}

#[test]
fn existing_references_come_from_the_target_even_if_the_input_changes() {
    let root = tempfile::tempdir().unwrap();
    let mut store = open(&root);
    let allowed = grant(Access::Write(Mode::Auto));
    let scope = allowed.scope(Instant::now(), None, None).unwrap();
    let caller = Actor {
        thread: Some("one"),
        ..actor(&scope)
    };
    let pending = stage(&mut store, caller);
    let first = json!({"attachments":[pending]});
    files::send(&mut store, caller, &target(), &first, 12, queue).unwrap();
    let entry = store
        .transaction(|db| db.get::<Value>("queue"))
        .unwrap()
        .unwrap();
    assert_eq!(entry["sender"], "one");
    let mut sent = entry["attachments"][0].clone();
    assert!(sent["id"].as_str().unwrap().starts_with("one-"));
    assert!(sent["id"].as_str().unwrap().ends_with("-txt"));
    sent["name"] = json!("forged.txt");
    let other = Target {
        thread: "different",
        ..target()
    };
    let args = json!({"threadId":"different","attachments":[sent]});
    assert!(
        files::send(&mut store, caller, &other, &args, 13, |_, _| panic!(
            "foreign"
        ))
        .is_err()
    );
    let next = json!({"attachments":[sent]});
    files::send(&mut store, caller, &target(), &next, 13, |_, message| {
        assert_eq!(message.attachments[0], entry["attachments"][0]);
        Ok(Receipt {
            run_id: "run-2".into(),
            status: "running".into(),
        })
    })
    .unwrap();
}

#[test]
fn url_confusion_expiry_and_forged_tokens_do_not_release_bytes() {
    let root = tempfile::tempdir().unwrap();
    let mut store = open(&root);
    let allowed = grant(Access::Write(Mode::Auto));
    let scope = allowed.scope(Instant::now(), None, None).unwrap();
    let origin = Url::parse("https://example.com").unwrap();
    let args = json!({"upload":meta()});
    let receipt = files::prepare(&mut store, actor(&scope), &args, Some(&origin), 1).unwrap();
    let upload = Upload::bind(&origin, meta(), &receipt).unwrap();
    assert!(
        upload
            .post(b"test", 600_001, |_, _| panic!("expired"))
            .is_err()
    );
    assert!(upload.post(b"x", 2, |_, _| panic!("short")).is_err());
    let mut bad = receipt.clone();
    bad["uploadUrl"] = json!("https://other.example.com/path");
    assert!(Upload::bind(&origin, meta(), &bad).is_err());
    for path in [
        "//example.org/token",
        "/api/attachments/upload/..",
        "/api/attachments/upload/token%2Ffile",
        "/api/attachments/upload/token?secret",
    ] {
        let mut forged = receipt.clone();
        forged["relativeUrl"] = json!(path);
        forged.as_object_mut().unwrap().remove("uploadUrl");
        assert!(Upload::bind(&origin, meta(), &forged).is_err());
    }
    let path = receipt["relativeUrl"].as_str().unwrap();
    let forged = format!("{}.{}", path.split_once('.').unwrap().0, "0".repeat(64));
    let error = files::receive(&mut store, &forged, &b"test"[..], 5).unwrap_err();
    assert!(!error.to_string().contains(&forged));
    assert_eq!(files::sweep(&mut store, 600_001, 1).unwrap(), 1);
}

#[test]
fn metadata_limits_and_multichunk_bodies_are_checked_before_use() {
    let root = tempfile::tempdir().unwrap();
    let mut store = open(&root);
    let allowed = grant(Access::Write(Mode::Auto));
    let scope = allowed.scope(Instant::now(), None, None).unwrap();
    let caller = actor(&scope);
    for bad in [
        json!({"name":"x","mimeType":"image/svg+xml","sizeBytes":5}),
        json!({"name":"x","mimeType":"image/png","sizeBytes":10_485_761}),
        json!({"name":"x","mimeType":"binary","sizeBytes":52_428_801,"type":"file"}),
        json!({"name":"x","mimeType":"binary","sizeBytes":0,"type":"file"}),
        json!({"name":"x","mimeType":"image/jpeg","sizeBytes":3,"source":{"title":"private"}}),
    ] {
        assert!(files::prepare(&mut store, caller, &json!({"upload":bad}), None, 1).is_err());
    }
    let data = vec![42; 1_048_577];
    let image = json!({"name":"screenshot","mimeType":"image/png","sizeBytes":data.len()});
    let ticket = files::prepare(&mut store, caller, &json!({"upload":image}), None, 1).unwrap();
    let origin = Url::parse("https://example.com").unwrap();
    let upload = Upload::bind(&origin, image, &ticket).unwrap();
    let row = upload
        .post(&data, 3, |url, payload| {
            files::receive(&mut store, url.path(), payload, 3)
        })
        .unwrap();
    assert_eq!(row["type"], "image");
    files::send(&mut store, caller, &target(), &submit(&row), 4, queue).unwrap();
    let entry = store
        .transaction(|db| db.get::<Value>("queue"))
        .unwrap()
        .unwrap();
    assert_eq!(
        files::read(
            &mut store,
            "one",
            entry["attachments"][0]["id"].as_str().unwrap()
        )
        .unwrap(),
        data
    );
}
