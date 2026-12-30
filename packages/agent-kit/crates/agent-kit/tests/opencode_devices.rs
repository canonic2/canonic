#![cfg(all(feature = "opencode", feature = "relay"))]

use canonic_agent_kit::opencode::api::{
    Api, Error, Response,
    machine::{RemotePath, Update, UpdateRequest, machine_message},
    media::{Attachment, Media},
};
use serde_json::{Value, json};

#[path = "fixtures/service.rs"]
mod service;
const ROUTES: &[service::Route] = &[
    (
        "rpc.call",
        "post",
        "/api/rpc/{rpcID}/{method}",
        "location",
        true,
        200,
    ),
    (
        "experimental.media.get",
        "get",
        "/api/experimental/media/{hash}",
        "",
        false,
        200,
    ),
    (
        "experimental.browser.tunnel",
        "get",
        "/api/experimental/browser/tunnel",
        "",
        false,
        200,
    ),
    (
        "experimental.machine.link",
        "get",
        "/api/experimental/machine/link",
        "",
        false,
        200,
    ),
    (
        "experimental.machine.list",
        "get",
        "/api/experimental/machine",
        "",
        false,
        200,
    ),
    (
        "experimental.machine.add",
        "post",
        "/api/experimental/machine",
        "",
        true,
        200,
    ),
    (
        "experimental.machine.remove",
        "delete",
        "/api/experimental/machine/{name}",
        "",
        false,
        204,
    ),
    (
        "experimental.machine.update",
        "post",
        "/api/experimental/machine/{name}/update",
        "",
        true,
        200,
    ),
    (
        "experimental.machine.file.ticket",
        "post",
        "/api/experimental/machine/file/ticket",
        "path",
        false,
        200,
    ),
    (
        "experimental.machine.file.read",
        "get",
        "/api/experimental/machine/file/read",
        "path ticket",
        false,
        200,
    ),
    (
        "experimental.machine.file.list",
        "get",
        "/api/experimental/machine/file/list",
        "path",
        false,
        200,
    ),
    (
        "debug.heapDump",
        "post",
        "/api/debug/heap-dump",
        "directory",
        false,
        200,
    ),
];
const HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn data(value: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"data":value})),
    }
}
fn done() -> Response {
    Response {
        status: 204,
        body: None,
    }
}

#[test]
fn invitations_review_requested_and_returned_destinations_independently() {
    use canonic_agent_kit::opencode::api::machine::{InviteRequest, inventory};
    for name in ["local", "x", "X1", "bad/name", "99", "a_1", &"w".repeat(64)] {
        assert!(InviteRequest::prepare(json!({"name":name,"reach":[]}), |_| panic!()).is_err());
    }
    let input = json!({"name":"test-2","reach":[{"type":"url","url":"https://example.invalid"}]});
    let request = || InviteRequest::prepare(input.clone(), |v| v == &input).unwrap();
    let receipt = json!({"name":"test-2","expires":10,"join":"private",
        "reach":[input["reach"][0],{"type":"iroh","relays":["https://relay.invalid"]}]});
    assert!(
        request()
            .confirm(receipt.clone())
            .unwrap()
            .accept(9, |_, reach| reach == &input["reach"])
            .is_err()
    );
    for (field, bad) in [
        ("name", json!("other")),
        ("join", json!("")),
        ("expires", Value::Null),
        ("reach", json!([{"type":"iroh","relays":"unknown"}])),
    ] {
        let mut reply = receipt.clone();
        reply[field] = bad;
        assert!(request().confirm(reply).is_err());
    }
    let mismatch = json!({"id":"test-2","status":{"type":"incompatible",
        "reason":{"type":"protocol-mismatch","worker":1,"server":2}}});
    assert_eq!(inventory(json!([mismatch])).unwrap()[0], mismatch);
    assert!(inventory(json!([mismatch, mismatch])).is_err());
    assert!(inventory(json!([{"id":"gpu","status":{"type":"online"}}])).is_err());
}

#[test]
fn invitation_and_update_review_the_target_and_reconnect_before_counting_success() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let payload = json!({"name":"gpu","reach":[],"replace":true});
    assert!(
        api.invite_machine(payload.clone(), |r| r["replace"] != true, |_| panic!())
            .is_err()
    );
    let invite = || {
        api.invite_machine(
            payload.clone(),
            |_| true,
            |_| {
                Ok(data(&json!({
                    "name":"gpu","reach":[{"type":"iroh"}],"join":"single-use","expires":12
                })))
            },
        )
    };
    assert!(invite().unwrap().accept(12, |_, _| true).is_err());
    let accepted = invite()
        .unwrap()
        .accept(11, |name, reach| {
            name == "gpu" && reach[0]["type"] == "iroh"
        })
        .unwrap();
    assert_eq!(accepted["join"], "single-use");
    assert!(
        api.update_machine("gpu", Some("2.6.7"), Update::Force, |_| Ok(data(
            &json!({"machine":"gpu","version":"2.6.6"})
        )))
        .is_err()
    );
    let receipt = api
        .update_machine("gpu", None, Update::Drain, |r| {
            assert_eq!(r.body, Some(json!({"mode":"drain"})));
            Ok(data(
                &json!({"machine":"gpu","version":"2.6.7","state":"draining"}),
            ))
        })
        .unwrap();
    let machines = api
        .machines(|_| {
            Ok(data(&json!([{"id":"gpu","status":{
        "type":"online","version":"2.6.7","os":"linux","arch":"arm64"}}])))
        })
        .unwrap();
    assert_eq!(machines[0]["status"]["version"], receipt["version"]);
    api.remove_machine("gpu", |r| {
        assert_eq!(r.path, "/api/experimental/machine/gpu");
        Ok(done())
    })
    .unwrap();
}

#[test]
fn a_draining_receipt_needs_the_same_worker_online_at_the_requested_version() {
    let prepare = || {
        UpdateRequest::prepare("gpu", Some("0.2.0"), Update::Drain, |v| {
            v == &json!({"name":"gpu","version":"0.2.0","mode":"drain"})
        })
        .unwrap()
    };
    let expected = json!({"machine":"gpu","version":"0.2.0","state":"draining","activeForwards":1});
    let receipt = prepare().confirm(expected.clone()).unwrap();
    assert_eq!(receipt.data(), &expected);
    for (field, value) in [
        ("machine", json!("other")),
        ("version", json!("0.1.0")),
        ("state", json!("finished")),
        ("activeForwards", json!(-1)),
        ("runningProcesses", json!("1")),
    ] {
        let mut bad = expected.clone();
        bad[field] = value;
        assert!(prepare().confirm(bad).is_err());
    }
    for pin in ["", "1.2", "3.02.1", "0.2.0-alpha", "1.2.3.4"] {
        assert!(UpdateRequest::prepare("gpu", Some(pin), Update::Drain, |_| panic!()).is_err());
    }
    assert!(UpdateRequest::prepare("gpu", None, Update::Force, |v| v["mode"] == "drain").is_err());
    let online = |id, version| json!({"id":id,"status":{"type":"online","version":version,"os":"linux","arch":"arm64"}});
    let worker = online("gpu", "0.2.0");
    assert!(
        !receipt
            .online(json!([online("gpu", "0.1.0"), online("other", "0.2.0")]))
            .unwrap()
    );
    assert!(
        !receipt
            .online(json!([{"id":"gpu","status":{"type":"offline"}}]))
            .unwrap()
    );
    assert!(receipt.online(json!([worker, worker])).is_err());
    assert!(receipt.online(json!([worker])).unwrap());
}

#[test]
fn file_grants_are_bound_to_the_precise_approved_path_across_multiple_reads() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let path = "gpu:~/a + b";
    let url = "/api/experimental/machine/file/read?path=gpu%3A%7E%2Fa+%2B+b&ticket=abc%2B";
    let grant = api
        .machine_ticket(path, |r| {
            assert_eq!(r.query[0].1, path);
            Ok(data(&json!({"url":url,"expires":100})))
        })
        .unwrap();
    for now in [1, 99] {
        let read = grant.read(now).unwrap();
        assert_eq!(
            read.query,
            [
                ("path".to_owned(), path.to_owned()),
                ("ticket".to_owned(), "abc+".to_owned())
            ]
        );
    }
    assert!(grant.read(100).is_err());
    for bad in [
        format!("https://elsewhere.example.com{url}"),
        url.replace("gpu", "other"),
        format!("{url}&path=other"),
        format!("{url}&ticket=another"),
        url.replace("abc", "%GG"),
    ] {
        assert!(
            api.machine_ticket(path, |_| Ok(data(&json!({"url":bad,"expires":100}))))
                .is_err()
        );
    }
    let grant = api
        .machine_ticket("win:C:/users/a", |_| {
            Ok(data(&json!({
                "url":"/api/experimental/machine/file/read?path=win:C:/users/a"
            })))
        })
        .unwrap();
    assert_eq!(grant.read(5).unwrap().query.len(), 1);
}

#[test]
fn home_relative_listing_requires_the_approved_absolute_parent() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let path = "wrk_1:~/output";
    let home = "wrk_1:/users/demo";
    let root = RemotePath::review(path, Some(home), |input, resolved| {
        input == path && resolved == "wrk_1:/users/demo/output"
    })
    .unwrap();
    let dir = json!({"type":"directory","path":"wrk_1:/users/demo/output/sub"});
    let file = json!({"type":"file","path":"wrk_1:/users/demo/output/file"});
    assert_eq!(root.input(), json!({"path":path}));
    let rows = root
        .list(&api, |request| {
            assert_eq!(request.query[0].1, path);
            Ok(data(&json!([dir, file])))
        })
        .unwrap();
    assert_eq!(rows, [dir.clone(), file.clone()]);
    for entries in [
        json!([file, file]),
        json!([{"type":"file","path":"wrk_1:~/output/trick"}]),
        json!([{"type":"file","path":"wrk_2:/users/demo/output/file"}]),
        json!([{"type":"alias","path":"wrk_1:/users/demo/output/file"}]),
    ] {
        assert!(root.entries(entries).is_err());
    }
    assert!(
        RemotePath::review(path, None, |_, _| true)
            .unwrap()
            .entries(json!([dir]))
            .is_err()
    );
    assert!(RemotePath::review(path, Some(home), |_, _| false).is_err());
    for wrong in [
        "wrk_1:~/else",
        "wrk_1:/a/../demo",
        "wrk_2:/users/demo",
        "/users/demo",
    ] {
        assert!(RemotePath::review(path, Some(wrong), |_, _| panic!("invalid home")).is_err());
    }
    for bad in ["local:/a", "wrk_:/a", "wrk_!:~/a", "x:/a", "name space:/a"] {
        assert!(RemotePath::review(bad, None, |_, _| panic!("invalid identity")).is_err());
    }
}

#[test]
fn sdk_read_grants_preserve_the_authorized_spelling_and_end_at_expiry() {
    let path = "gpu:~/a + b";
    let file = RemotePath::review(path, Some("gpu:C:/"), |_, expanded| {
        expanded == "gpu:C:/a + b"
    })
    .unwrap();
    let route = "/api/experimental/machine/file/read?path=gpu%3A%7E%2Fa+%2B+b";
    let grant = file
        .ticket(&json!({"url":format!("{route}&ticket=one%2B"),"expires":10}))
        .unwrap();
    assert_eq!(
        grant.input(9).unwrap(),
        json!({"path":path,"ticket":"one+"})
    );
    assert!(grant.input(10).is_err());
    let direct = file.ticket(&json!({"url":route})).unwrap();
    assert_eq!(direct.input(10).unwrap(), file.input());
    for bad in [
        json!({"url":route,"expires":null}),
        json!({"url":format!("{route}&ticket=t"),"expires":1_u64 << 53}),
        json!({"url":format!("{route}&ticket=t")}),
        json!({"url":route.replace("read","ticket")}),
        json!({"url":route.replace("%7E","C%3A")}),
    ] {
        assert!(file.ticket(&bad).is_err());
    }
}

#[test]
fn directory_listing_rejects_siblings_and_nested_paths() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    for path in ["gpu:file", "/file", "wrk_1:/a/../b", "gpu:~/../x"] {
        assert!(api.machine_read(path).is_err());
    }
    let list = |entry: &str| {
        api.machine_directory("wrk_1:/a", |_| {
            Ok(data(&json!([{"path":entry,"type":"file"}])))
        })
    };
    assert!(list("wrk_1:/a/b").is_ok());
    assert!(list("wrk_1:/aa/b").is_err());
    assert!(list("wrk_1:/a/b/child").is_err());
    assert!(list("wrk_2:/a/b").is_err());
}

#[test]
fn media_cache_hits_require_both_access_and_identity() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    assert!(api.media(&HASH.to_uppercase()).is_err());
    assert_eq!(
        api.media(HASH).unwrap().path,
        format!("/api/experimental/media/{HASH}")
    );
    assert!(Media::verify(HASH, b"abd".to_vec()).is_err());
    let media = Media::verify(HASH, b"abc".to_vec()).unwrap();
    assert!(media.serve(HASH, |_| false, &["*"]).is_err());
    let fresh = media.serve(HASH, |_| true, &[]).unwrap();
    assert_eq!(
        Media::asset_hash(&json!({"key":format!("sha256:{HASH}")})),
        Some(HASH)
    );
    assert!(Media::asset_hash(&json!({"key":format!("file:{HASH}")})).is_none());
    assert!(Media::asset_hash(&json!({"key":"sha256:abc"})).is_none());
    for prefix in ["W/", "w/"] {
        let tag = format!(" {prefix}{} ", fresh.etag);
        assert!(media.serve(HASH, |_| true, &[&tag]).unwrap().body.is_none());
        assert!(media.serve(HASH, |_| false, &[&tag]).is_err());
    }
    assert_eq!(fresh.body, Some(b"abc".as_slice()));
    assert!(
        media
            .serve(HASH, |_| true, &[&fresh.etag])
            .unwrap()
            .body
            .is_none()
    );
}

#[test]
fn binary_upgrades_separate_attachment_headers_from_machine_frames() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let grant = || Attachment::new("page-a", "short-lived".into(), 50);
    assert!(
        api.browser_upgrade::<()>("page-b", grant().unwrap(), 5, |_, _, _| panic!())
            .is_err()
    );
    assert!(
        api.browser_upgrade::<()>("page-a", grant().unwrap(), 50, |_, _, _| panic!())
            .is_err()
    );
    assert!(matches!(
        Attachment::new("page-a", "a\rb".into(), 5),
        Err(Error::Parameters)
    ));
    api.browser_upgrade("page-a", grant().unwrap(), 12, |request, header, value| {
        assert_eq!(header, "x-opencode-browser-ticket");
        assert_eq!(value, "short-lived");
        assert_eq!(request.query, Vec::<(String, String)>::new());
        assert_eq!(request.path, "/api/experimental/browser/tunnel");
        Ok(())
    })
    .unwrap();
    let request = api.machine_link().unwrap();
    assert_eq!(request.path, "/api/experimental/machine/link");
    assert_eq!(request.query, Vec::<(String, String)>::new());
    assert!(machine_message(&vec![0; 65_535]).is_ok());
    assert!(machine_message(&vec![0; 65_536]).is_err());
}

fn check_ticket_refusals(
    control: &canonic_agent_kit::opencode::api::media::browser::Browser<'_>,
    offer: &Value,
) {
    use std::time::Duration;
    let limit = Duration::from_secs(2);
    for (key, value) in [
        ("ticket", json!("a\nb")),
        ("path", json!("/different")),
        ("expiresIn", json!(0)),
        ("protocol", json!(2)),
    ] {
        let mut invalid = offer.clone();
        invalid[key] = value;
        let reply = Response {
            status: 200,
            body: Some(json!({"output":invalid})),
        };
        assert!(control.ticket(limit, |_| Ok(reply)).is_err());
    }
    assert!(control.ticket(Duration::ZERO, |_| panic!()).is_err());
    let refusal = Response {
        status: 400,
        body: Some(json!({"_tag":"RpcError","type":"unavailable","message":"disabled","data":{}})),
    };
    assert!(matches!(control.ticket(limit, |_| Ok(refusal)), Ok(None)));
}

#[test]
fn browser_upgrade_is_bound_to_a_single_reviewed_control_and_location() {
    use canonic_agent_kit::opencode::api::media::browser::End;
    use std::time::Duration;
    let schema = service::schema(ROUTES);
    let api = Api::discover(&schema).unwrap();
    let output = |body| Response {
        status: 200,
        body: Some(body),
    };
    let location = api
        .location(None, |_| {
            Ok(output(json!({"directory":"/example one",
        "project":{"id":"p","directory":"/example one","canonical":"/example one"}})))
        })
        .unwrap();
    let session = "ses_one";
    let id = "control1";
    assert!(location.browser(session, id, |_, _, _| false).is_err());
    assert!(
        location
            .browser(session, "line\nbreak", |_, _, _| panic!())
            .is_err()
    );
    let open = |name| {
        location
            .browser(session, name, |l, s, c| {
                l.directory() == "/example one" && s == session && c == name
            })
            .unwrap()
    };
    let (control, attach) = open(id);
    assert_eq!(attach.path, "/api/rpc/experimental.browser/attach");
    assert_eq!(
        attach.body,
        Some(json!({"input":{"sessionID":session,"connectionID":id,"version":4}}))
    );
    let limit = Duration::from_secs(2);
    let offer = json!({"ticket":"test","protocol":1,"expiresIn":30,"path":"/api/experimental/browser/tunnel"});
    let ticket = || {
        control
            .ticket(limit, |r| {
                assert_eq!(r.path, "/api/rpc/experimental.browser/tunnel.ticket");
                assert_eq!(r.query, attach.query);
                assert_eq!(
                    r.body,
                    Some(json!({"input":{"sessionID":session,"connectionID":id,"protocol":1}}))
                );
                Ok(output(json!({"output":offer})))
            })
            .unwrap()
            .unwrap()
    };
    check_ticket_refusals(&control, &offer);
    ticket()
        .connect(|request, headers| {
            assert_eq!(
                request.query,
                [("location[directory]".into(), "/example one".into())]
            );
            assert_eq!(request.path, offer["path"]);
            assert!(request.body.is_none());
            assert_eq!(
                headers,
                [
                    ("x-opencode-browser-session", session),
                    ("x-opencode-browser-connection", id),
                    ("x-opencode-browser-protocol", "1"),
                    ("x-opencode-browser-ticket", "test")
                ]
            );
            Ok(())
        })
        .unwrap();
    let late = ticket();
    assert_eq!(
        control
            .finish(Ok(output(json!({"output":"replaced"}))))
            .unwrap(),
        End::Replaced
    );
    assert!(late.connect::<()>(|_, _| panic!()).is_err());
    assert!(control.ticket(limit, |_| panic!()).is_err());
    let (new, _) = open("other");
    assert!(
        new.ticket(limit, |_| {
            location.invalidate();
            Ok(output(json!({"output":offer})))
        })
        .is_err()
    );
    assert!(new.finish(Err(Error::Transport)).is_err());
}

#[test]
fn diagnostic_receipt_binds_the_expected_process_and_only_exports_metrics() {
    use canonic_agent_kit::opencode::api::server::Diagnostic;
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let reply = Response {
        status: 200,
        body: Some(json!({"pid":32,"path":"/private",
        "memory":{"rss":30,"heapTotal":20,"heapUsed":10,"external":0,"arrayBuffers":"NaN"}})),
    };
    assert!(api.diagnostic_receipt(33, &reply).is_err());
    let metrics = api.diagnostic_receipt(32, &reply).unwrap();
    assert_eq!(metrics.pid, 32);
    assert_eq!(metrics.memory["rss"], 30);
    assert!(metrics.memory.get("path").is_none());
    let mut body = reply.body.unwrap();
    body["memory"]["extra"] = json!({"location":"/private"});
    assert_eq!(
        Diagnostic::from_sdk(32, &body).unwrap().memory,
        metrics.memory
    );
    assert!(Diagnostic::from_sdk(31, &body).is_err());
    body["pid"] = 0.into();
    assert!(Diagnostic::from_sdk(0, &body).is_err());
    body["pid"] = 32.into();
    body["memory"]["heapTotal"] = json!("other");
    assert!(Diagnostic::from_sdk(32, &body).is_err());
    body["memory"].as_object_mut().unwrap().remove("heapTotal");
    assert!(Diagnostic::from_sdk(32, &body).is_err());
}
