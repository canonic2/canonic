#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::api::{
    Api, Error, Location, Response,
    terminal::{
        Attach, LocalStream, Role,
        control::{Console, Replay},
    },
};
use serde_json::{Value, json};
use std::{
    num::{NonZeroU16, NonZeroUsize},
    time::Duration,
};

#[path = "fixtures/service.rs"]
mod service;

const ROUTES: &[service::Route] = &[
    ("pty.list", "get", "/api/pty", "location", false, 200),
    ("pty.create", "post", "/api/pty", "location", true, 200),
    ("pty.get", "get", "/api/pty/{ptyID}", "location", false, 200),
    (
        "pty.update",
        "put",
        "/api/pty/{ptyID}",
        "location",
        true,
        200,
    ),
    (
        "pty.remove",
        "delete",
        "/api/pty/{ptyID}",
        "location",
        false,
        204,
    ),
    (
        "pty.connect.token",
        "post",
        "/api/pty/{ptyID}/connect-token",
        "location",
        false,
        200,
    ),
    (
        "pty.connect",
        "get",
        "/api/pty/{ptyID}/connect",
        "location[directory] cursor ticket",
        false,
        200,
    ),
    (
        "experimental.persistentPty.read",
        "get",
        "/api/experimental/session/{sessionID}/terminal/read",
        "lines",
        false,
        200,
    ),
    (
        "experimental.persistentPty.list",
        "get",
        "/api/experimental/session/{sessionID}/terminal",
        "",
        false,
        200,
    ),
    (
        "experimental.persistentPty.create",
        "post",
        "/api/experimental/session/{sessionID}/terminal",
        "",
        true,
        200,
    ),
    (
        "experimental.persistentPty.shutdown",
        "post",
        "/api/experimental/persistent-pty/shutdown",
        "",
        false,
        204,
    ),
    (
        "experimental.persistentPty.handoff",
        "post",
        "/api/experimental/persistent-pty/handoff",
        "",
        false,
        200,
    ),
    (
        "experimental.persistentPty.get",
        "get",
        "/api/experimental/persistent-pty/{ptyID}",
        "",
        false,
        200,
    ),
    (
        "experimental.persistentPty.update",
        "put",
        "/api/experimental/persistent-pty/{ptyID}",
        "",
        true,
        200,
    ),
    (
        "experimental.persistentPty.remove",
        "delete",
        "/api/experimental/persistent-pty/{ptyID}",
        "",
        false,
        204,
    ),
    (
        "experimental.persistentPty.snapshot",
        "get",
        "/api/experimental/persistent-pty/{ptyID}/snapshot",
        "",
        false,
        200,
    ),
    (
        "experimental.persistentPty.connectToken",
        "post",
        "/api/experimental/persistent-pty/{ptyID}/connect-token",
        "",
        false,
        200,
    ),
    (
        "experimental.persistentPty.connect",
        "get",
        "/api/experimental/persistent-pty/{ptyID}/connect",
        "attachment_id cursor role takeover input_protocol ticket",
        false,
        200,
    ),
    ("shell.list", "get", "/api/shell", "location", false, 200),
    ("shell.create", "post", "/api/shell", "location", true, 200),
    (
        "shell.get",
        "get",
        "/api/shell/{id}",
        "location",
        false,
        200,
    ),
    (
        "shell.remove",
        "delete",
        "/api/shell/{id}",
        "location",
        false,
        204,
    ),
    (
        "shell.output",
        "get",
        "/api/shell/{id}/output",
        "location cursor limit",
        false,
        200,
    ),
    ("config.shells", "get", "/api/config/shell", "", false, 200),
];

fn schema() -> Value {
    service::schema(ROUTES)
}

fn location<'a>(api: &'a Api<'a>) -> Location<'a> {
    api.location(None,|_|Ok(Response{status:200,body:Some(json!({
        "directory":"/demo","project":{"id":"project","directory":"/demo","canonical":"/demo"}
    }))})).expect("bound location")
}

fn reply(data: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"data":data})),
    }
}

fn local(data: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"location":{"directory":"/demo"},"data":data})),
    }
}

fn empty() -> Response {
    Response {
        status: 204,
        body: None,
    }
}

#[test]
fn local_replay_accounts_for_utf16_and_retention_before_exposing_history() {
    let limit = NonZeroUsize::new(64).unwrap();
    let mut stream = LocalStream::new(Some(10), limit).unwrap();
    assert_eq!(stream.text("🌒").unwrap(), None);
    assert_eq!(stream.text("雪").unwrap(), None);
    let replay = stream.metadata(b"\0{\"cursor\":17}").unwrap();
    assert_eq!(
        (replay.text.as_str(), replay.missing, replay.cursor),
        ("🌒雪", 4, 17)
    );
    assert_eq!(stream.text("🌒水").unwrap(), Some(20));
    assert!(stream.metadata(b"\0{\"cursor\":20}").is_err());
    assert!(stream.text("late").is_err());

    let mut end = LocalStream::new(Some(-1), limit).unwrap();
    let replay = end.metadata(b"\0{\"cursor\":120}").unwrap();
    assert_eq!((replay.missing, replay.cursor), (0, 120));
    assert!(
        LocalStream::new(Some(-1), limit)
            .unwrap()
            .text("old")
            .is_err()
    );
    assert!(LocalStream::new(Some(-2), limit).is_err());
    assert!(LocalStream::new(Some(i64::MAX), limit).is_err());
}

#[test]
fn malformed_local_markers_and_excess_bytes_retire_the_stream() {
    let limit = NonZeroUsize::new(32).unwrap();
    for frame in [
        "",
        "{}",
        "\0[1]",
        "\0{\"cursor\":-1}",
        "\0{\"cursor\":4}",
        "\0{\"cursor\":9007199254740992}",
    ] {
        let mut stream = LocalStream::new(Some(3), limit).unwrap();
        stream.text("🌒").unwrap();
        assert!(stream.metadata(frame.as_bytes()).is_err());
        assert!(stream.metadata(b"\0{\"cursor\":5}").is_err());
    }
    let mut stream = LocalStream::new(None, limit).unwrap();
    stream.text(&"a".repeat(30)).unwrap();
    assert!(stream.text("雪").is_err());
    assert!(stream.metadata(b"\0{\"cursor\":31}").is_err());
    let mut end = LocalStream::new(None, limit).unwrap();
    end.metadata(b"\0{\"cursor\":9007199254740991}").unwrap();
    assert!(end.text("x").is_err());
}

#[test]
fn local_terminal_remains_in_one_location_and_tickets_expire_or_retire_with_it() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = location(&api);
    let group = location.terminals();
    let data = json!({"id":"pty_a","title":"test"});
    let mut pty = group
        .create(json!({"command":"example","args":["one two"]}), |r| {
            assert_eq!(r.body.unwrap()["args"][0], "one two");
            Ok(local(&data))
        })
        .unwrap();
    assert_eq!(group.list(|_| Ok(local(&json!([data])))).unwrap().len(), 1);
    assert!(group.list(|_| Ok(local(&json!([data, data])))).is_err());
    assert!(group.get("pty_b", |_| Ok(local(&data))).is_err());
    pty.update(json!({"size":{"rows":24,"cols":80}}), |r| {
        assert_eq!(r.method, "PUT");
        Ok(local(&json!({"id":"pty_a","title":"ok"})))
    })
    .unwrap();
    assert_eq!(pty.info()["title"], "ok");
    assert!(pty.upgrade(Attach::Local { cursor: Some(-2) }).is_err());
    assert!(
        pty.upgrade(Attach::Local {
            cursor: Some(i64::MAX)
        })
        .is_err()
    );
    let connect = Attach::Local { cursor: Some(-1) };
    let issue = || {
        pty.ticket(connect, |r, h| {
            assert_eq!(h, ("x-opencode-ticket", "1"));
            assert_eq!(r.path, "/api/pty/pty_a/connect-token");
            Ok(local(&json!({"ticket":"private","expires_in":60})))
        })
        .unwrap()
    };
    let socket = issue().upgrade(Duration::from_secs).unwrap();
    assert!(socket.query.contains(&("cursor".into(), "-1".into())));
    assert!(socket.query.contains(&("ticket".into(), "private".into())));
    assert!(
        socket
            .query
            .contains(&("location[directory]".into(), "/demo".into()))
    );
    assert!(issue().upgrade(|_| Duration::ZERO).is_err());
    let ticket = issue();
    location.invalidate();
    assert!(ticket.upgrade(Duration::from_secs).is_err());
    assert!(pty.remove(|_| panic!()).is_err());
}

#[test]
fn sdk_terminal_controls_refuse_replaced_processes_and_unrelated_checkpoints() {
    use canonic_agent_kit::opencode::api::terminal::Record;
    let info = json!({"id":"pty_a","sessionID":"ses_a","pid":23,"title":"first","status":"running",
        "command":"sample","args":[],"cwd":"/project","size":{"cols":80,"rows":24}});
    assert!(Record::bind(None, info.clone()).is_err());
    assert!(Record::bind(Some("ses_b"), info.clone()).is_err());
    let mut record = Record::bind(Some("ses_a"), info.clone()).unwrap();
    assert_eq!(record.key(), json!({"ptyID":"pty_a"}));
    assert_eq!(
        record.edit(&info, json!({"title":null})).unwrap(),
        json!({"ptyID":"pty_a","title":null})
    );
    for patch in [
        json!({"size":{"rows":0,"cols":80}}),
        json!({"ptyID":"pty_a","title":"new"}),
        json!({"attachmentID":"abc"}),
    ] {
        assert!(record.edit(&info, patch).is_err());
    }
    let mut next = info.clone();
    next["title"] = json!("new");
    assert!(record.edit(&next, json!({"title":"override"})).is_err());
    let mut snapshot = json!({"info":next,"text":"ok","checkpoint":"AQI=","cursor":{"x":1,"y":0}});
    assert!(record.snapshot(snapshot.clone(), 1).is_err());
    snapshot["info"]["pid"] = json!(24);
    assert!(record.snapshot(snapshot.clone(), 16).is_err());
    assert_eq!(record.info(), &info);
    snapshot["info"] = next.clone();
    assert_eq!(record.snapshot(snapshot, 2).unwrap().checkpoint, [1, 2]);
    assert_eq!(record.info(), &next);
    next["sessionID"] = json!("ses_other");
    assert!(record.removal(&next).is_err());
}

#[test]
fn persistent_snapshots_require_matching_session_and_terminal_before_state_changes() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let terms = api.persistent_terminals("ses_a");
    let data = json!({"id":"pty_a","sessionID":"ses_a","title":"start"});
    assert!(
        api.persistent_terminals("ses_b")
            .get("pty_a", |_| Ok(reply(&data)))
            .is_err()
    );
    let mut pty = terms
        .create(json!({"title":"start","args":[],"env":{}}), |r| {
            assert_eq!(r.path, "/api/experimental/session/ses_a/terminal");
            Ok(reply(&data))
        })
        .unwrap();
    assert_eq!(pty.id(), "pty_a");
    assert_eq!(terms.list(|_| Ok(reply(&json!([data])))).unwrap().len(), 1);
    assert_eq!(
        terms
            .recent(NonZeroU16::new(100), |r| {
                assert_eq!(r.query, [("lines".into(), "100".into())]);
                Ok(reply(&Value::Null))
            })
            .unwrap(),
        None
    );
    let snapshot = |id: &str| {
        reply(&json!({
            "info":{"id":id,"sessionID":"ses_a","title":"restored"},
            "text":"line","checkpoint":"AAE=","cursor":{"x":1,"y":0}
        }))
    };
    assert!(pty.snapshot(2, |_| Ok(snapshot("pty_b"))).is_err());
    assert!(pty.snapshot(1, |_| Ok(snapshot("pty_a"))).is_err());
    assert_eq!(pty.info()["title"], "start");
    let view = pty.snapshot(2, |_| Ok(snapshot("pty_a"))).unwrap();
    assert_eq!(view.checkpoint, [0, 1]);
    assert_eq!(view.text, "line");
    assert_eq!(pty.info()["title"], "restored");
    let attach = Attach::Persistent {
        attachment: "tab",
        cursor: 42,
        role: Role::Controller { takeover: true },
        framed: true,
    };
    assert!(
        pty.upgrade(Attach::Persistent {
            attachment: "tab",
            cursor: u64::MAX,
            role: Role::Observer,
            framed: true,
        })
        .is_err()
    );
    assert!(pty.upgrade(Attach::Local { cursor: None }).is_err());
    let upgrade = pty
        .ticket(attach, |_, header| {
            assert_eq!(header, ("x-opencode-ticket", "1"));
            Ok(reply(&json!({"ticket":"example","expires_in":10})))
        })
        .unwrap()
        .upgrade(Duration::from_secs)
        .unwrap();
    for (name, value) in [
        ("attachment_id", "tab"),
        ("role", "controller"),
        ("takeover", "true"),
        ("cursor", "42"),
        ("input_protocol", "1"),
    ] {
        assert!(upgrade.query.contains(&(name.into(), value.into())));
    }
    pty.update(json!({"title":null,"attachmentID":"tab"}), |_| {
        Ok(reply(&data))
    })
    .unwrap();
    pty.remove(|r| {
        assert_eq!(r.method, "DELETE");
        Ok(empty())
    })
    .unwrap();
}
#[test]
fn stale_controllers_cannot_reclaim_input_and_replay_distinguishes_gaps_from_empty_reads() {
    let size = NonZeroUsize::new(4).unwrap();
    let mut console = Console::new(size, 10);
    let owner = Role::Controller { takeover: false };
    let tab = console.attach("tab", owner).unwrap();
    let view = console.attach("view", Role::Observer).unwrap();
    assert!(console.attach("busy", owner).is_err());
    assert!(console.control(&view, || Ok(())).is_err());
    assert_eq!(console.control(&tab, || Ok(7)).unwrap(), 7);
    let active = console
        .attach("next", Role::Controller { takeover: true })
        .unwrap();
    assert!(console.control(&tab, || Ok(())).is_err());
    assert_eq!(console.append(10, b"abcdef").unwrap(), 16);
    assert!(console.append(15, b"g").is_err());
    assert!(matches!(
        console.replay(&view, 10, size).unwrap(),
        Replay::Gap {
            oldest: 12,
            end: 16
        }
    ));
    assert!(
        matches!(console.replay(&tab,12,size).unwrap(),Replay::Bytes{data,next:16} if data==b"cdef")
    );
    assert_eq!(console.append(16, b"gh").unwrap(), 18);
    assert!(
        matches!(console.replay(&view,14,size).unwrap(),Replay::Bytes{data,next:18} if data==b"efgh")
    );
    console.detach(&active);
    let replacement = console.attach("next", owner).unwrap();
    console.detach(&active);
    assert!(console.control(&active, || Ok(())).is_err());
    assert!(console.control(&replacement, || Ok(())).is_ok());
    let mut foreign = Console::new(size, 10);
    let unrelated = foreign.attach("next", owner).unwrap();
    assert!(console.control(&unrelated, || Ok(())).is_err());
    console.finish();
    assert!(console.control(&replacement, || Ok(())).is_err());
    assert!(console.append(18, b"i").is_err());
    assert!(
        matches!(console.replay(&view,18,size).unwrap(),Replay::Bytes{data,next:18} if data.is_empty())
    );
}

#[test]
fn shell_pages_advance_by_bytes_and_refuse_impossible_cursors() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = location(&api);
    let menu = json!([{"name":"demo","path":"/demo/bin","acceptable":true}]);
    assert_eq!(
        api.shell_options(|_| Ok(Response {
            status: 200,
            body: Some(menu)
        }))
        .unwrap()[0]["name"],
        "demo"
    );
    let row = json!({"id":"sh_a","status":"running"});
    let shell = location
        .start_shell(json!({"command":"fixture"}), |r| {
            assert_eq!(r.method, "POST");
            Ok(local(&row))
        })
        .unwrap();
    assert_eq!(shell.id(), "sh_a");
    assert_eq!(
        location.shells(|_| Ok(local(&json!([row])))).unwrap().len(),
        1
    );
    assert!(location.shell("sh_other", |_| Ok(local(&row))).is_err());
    let page = |cursor| {
        shell.output(1, NonZeroUsize::new(3).unwrap(), |r| {
            assert_eq!(r.path, "/api/shell/sh_a/output");
            assert!(r.query.contains(&("cursor".into(), "1".into())));
            Ok(local(
                &json!({"cursor":cursor,"output":"雪","truncated":true,"size":8}),
            ))
        })
    };
    assert_eq!(page(4).unwrap().output, "雪");
    assert!(page(1).is_err());
    assert!(page(5).is_err());
    assert!(page(9).is_err());
    assert!(shell.remove(|_| Err(Error::Transport)).is_err());
}

#[test]
fn restart_checks_registration_and_expiry_without_overwriting_host_options() {
    use canonic_agent_kit::opencode::api::terminal::prepare_restart;
    let receipt = json!({"directory":"/demo/one","instanceID":"one","ticket":"private","expiresAt":100,"extra":true});
    let approve = |dir: &str, id: &str| dir == "/demo/one" && id == "one";
    let mut options = json!({"database":{"path":"database"},"pty":{"root":"/demo"}});
    let original = options.clone();
    for (key, wrong) in [
        ("directory", json!("/other")),
        ("instanceID", json!("two")),
        ("expiresAt", json!(99)),
        ("expiresAt", json!(99.5)),
        ("ticket", json!(" ")),
    ] {
        let mut invalid = receipt.clone();
        invalid[key] = wrong;
        assert!(prepare_restart(&mut options, invalid, 99, approve).is_err());
        assert_eq!(options, original);
    }
    prepare_restart(&mut options, receipt.clone(), 99, approve).unwrap();
    let expected =
        json!({"directory":"/demo/one","instanceID":"one","ticket":"private","expiresAt":100});
    assert!(
        options["pty"]["handoff"] == expected
            && options["pty"]["root"] == "/demo"
            && options["database"] == original["database"]
    );
    for mut settings in [
        options,
        Value::Null,
        json!({"pty":false}),
        json!({"pty":{"handoff":null}}),
    ] {
        let before = settings.clone();
        assert!(
            prepare_restart(&mut settings, receipt.clone(), 99, |_, _| panic!(
                "unexpected approval"
            ))
            .is_err()
        );
        assert_eq!(settings, before);
    }
    let mut fresh = json!({});
    prepare_restart(&mut fresh, receipt, 99, approve).unwrap();
    assert_eq!(fresh["pty"]["handoff"], expected);
}

#[test]
fn service_wide_handoff_and_shutdown_require_distinct_acknowledgements() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    assert!(api.terminal_handoff(|_| Ok(reply(&Value::Null))).is_err());
    let handoff = api
        .terminal_handoff(|r| {
            assert_eq!(r.path, "/api/experimental/persistent-pty/handoff");
            Ok(Response {
                status: 200,
                body: Some(json!({"handoff":{
                    "directory":"/demo","instanceID":"instance","expiresAt":20,"ticket":"private"
                }})),
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(handoff["instanceID"], "instance");
    assert!(api.shutdown_terminals(|_| Ok(reply(&Value::Null))).is_err());
    api.shutdown_terminals(|r| {
        assert_eq!(r.path, "/api/experimental/persistent-pty/shutdown");
        Ok(empty())
    })
    .unwrap();
}
