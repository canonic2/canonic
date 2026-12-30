//! Inbound admission uses the reviewed catalog and the host's identity.
#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::api::{
    Api, Error,
    schema::router::{Input, Output, Reply, Router},
};
use serde_json::{Value, json};

fn catalog() -> Value {
    json!({"paths":{
        "/api/session/{sessionID}":{"post":{
            "operationId":"session.update",
            "parameters":[
                {"in":"path","name":"sessionID","required":true,"schema":{"type":"string","pattern":"^ses_"}},
                {"in":"query","name":"location","schema":{"type":"object","properties":{"directory":{"type":"string"}}}},
                {"in":"query","name":"mode","required":true,"schema":{"type":"string","enum":["update"]}}
            ],
            "requestBody":{"required":true,"content":{"application/json":{"schema":{
                "type":"object","required":["title"],"properties":{"title":{"type":"string"}},"additionalProperties":false
            }}}},
            "responses":{
                "200":{"content":{"application/json":{"schema":{"type":"string"}}}},
                "404":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/Missing"}}}}
            }
        }},
        "/api/session/ses_reserved":{"post":{"operationId":"admin","responses":{"204":{}}}},
        "/api/fs/read/*":{"get":{"operationId":"fs.read","responses":{
            "200":{"content":{"application/octet-stream":{"schema":{"type":"string","format":"binary"}}}}
        }}},
        "/api/upload":{"post":{"operationId":"upload",
            "requestBody":{"required":true,"content":{"application/octet-stream":{}}},
            "responses":{"204":{}}
        }},
        "/api/event":{"get":{"operationId":"event.subscribe","responses":{
            "200":{"content":{"text/event-stream":{}}}
        }}},
        "/api/socket":{"get":{"operationId":"socket","x-websocket":true,"responses":{
            "200":{"content":{"application/json":{"schema":{"type":"boolean"}}}},
            "403":{"content":{"application/json":{"schema":{"type":"null"}}}}
        }}},
        "/api/malformed":{"get":{"operationId":"malformed","responses":{
            "200":{"content":{"application/json":{"schema":true},"application/octet-stream":{}}}
        }}}
    },"components":{"schemas":{"Missing":{"type":"object","properties":{"_tag":{"const":"Missing"}},
        "required":["_tag"],"additionalProperties":false}}}})
}

#[test]
fn only_reviewed_requests_reach_a_handler_and_declared_errors_are_checked() -> Result<(), Error> {
    let spec = catalog();
    let api = Api::discover(&spec)?;
    let mut router = Router::new(&api);
    router.mount("session.update")?;
    assert!(router.mount("session.update").is_err());
    assert!(router.mount("unknown").is_err());
    assert!(router.mount("malformed").is_err());
    let pairs = [
        ("mode".into(), "update".into()),
        ("location[directory]".into(), "/work".into()),
    ];
    let body = json!({"title":"private title"});
    let path = "/api/session/ses_a";
    for other in [
        "/api/session/invalid",
        "/api/session/ses_reserved",
        "/api/session/ses_a%2Fs",
    ] {
        assert!(
            router
                .admit("POST", other, &pairs, Input::Json(&body), |_| panic!())
                .is_err()
        );
    }
    for wrong in [
        Input::Empty,
        Input::Bytes(&[]),
        Input::Json(&json!({"extra":true})),
    ] {
        assert!(
            router
                .admit("POST", path, &pairs, wrong, |_| panic!())
                .is_err()
        );
    }
    assert!(
        router
            .admit("POST", path, &[], Input::Json(&body), |_| panic!())
            .is_err()
    );
    assert!(matches!(
        router.admit("POST", path, &pairs, Input::Json(&body), |_| false),
        Err(Error::Operation)
    ));
    let admit = || {
        router.admit("POST", path, &pairs, Input::Json(&body), |incoming| {
            incoming.route.ids["sessionID"] == "ses_a" && incoming.query == pairs
        })
    };
    let reply = admit()?.handle(|request| {
        assert_eq!(request.route.operation, "session.update");
        let Input::Json(data) = request.body else {
            return Err(Error::Parameters);
        };
        Ok(Reply::<()> {
            status: 200,
            body: Output::Json(data["title"].clone()),
        })
    })?;
    assert!(matches!(reply.body,Output::Json(value) if value=="private title"));
    let missing = || Output::<()>::Json(json!({"_tag":"Missing"}));
    admit()?.finish(Reply {
        status: 404,
        body: missing(),
    })?;
    for (status, body) in [
        (
            404,
            Output::Json(json!({"_tag":"Missing","private":"trace"})),
        ),
        (500, missing()),
        (200, missing()),
        (200, Output::Empty),
    ] {
        assert!(matches!(
            admit()?.finish(Reply { status, body }),
            Err(Error::Response)
        ));
    }
    Ok(())
}

#[test]
fn raw_uploads_and_range_replies_keep_bytes_distinct_from_empty_entities() -> Result<(), Error> {
    let spec = catalog();
    let api = Api::discover(&spec)?;
    let mut router = Router::new(&api);
    router.mount("upload")?;
    router.mount("fs.read")?;
    assert!(
        router
            .admit("POST", "/api/upload", &[], Input::Empty, |_| true)
            .is_err()
    );
    let upload = router.admit("POST", "/api/upload", &[], Input::Bytes(&[]), |_| true)?;
    assert!(matches!(upload.request().body, Input::Bytes([])));
    upload.finish(Reply::<()> {
        status: 204,
        body: Output::Empty,
    })?;
    let read = || {
        router.admit(
            "GET",
            "/api/fs/read/src/a%20b",
            &[],
            Input::Empty,
            |request| request.route.ids["*"] == "src/a b",
        )
    };
    for status in [200, 206] {
        let reply = read()?.finish(Reply {
            status,
            body: Output::Bytes([0, 255, 1]),
        })?;
        assert!(matches!(reply.body, Output::Bytes([0, 255, 1])));
    }
    for status in [304, 416] {
        read()?.finish(Reply::<()> {
            status,
            body: Output::Empty,
        })?;
    }
    assert!(
        read()?
            .finish(Reply {
                status: 304,
                body: Output::Bytes([1])
            })
            .is_err()
    );
    assert!(
        router
            .admit(
                "GET",
                "/api/fs/read/../data",
                &[],
                Input::Empty,
                |_| panic!()
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn stream_and_upgrade_handles_cannot_be_substituted_for_json_or_each_other() -> Result<(), Error> {
    let spec = catalog();
    let api = Api::discover(&spec)?;
    let mut router = Router::new(&api);
    router.mount("event.subscribe")?;
    router.mount("socket")?;
    let stream = || router.admit("GET", "/api/event", &[], Input::Empty, |_| true);
    let websocket = || router.admit("GET", "/api/socket", &[], Input::WebSocket, |_| true);
    assert!(
        router
            .admit("GET", "/api/socket", &[], Input::Empty, |_| panic!())
            .is_err()
    );
    assert!(
        stream()?
            .finish(Reply {
                status: 200,
                body: Output::Bytes(())
            })
            .is_err()
    );
    stream()?.finish(Reply {
        status: 200,
        body: Output::Events(7),
    })?;
    assert!(
        websocket()?
            .finish(Reply::<()> {
                status: 200,
                body: Output::Json(json!(true))
            })
            .is_err()
    );
    assert!(
        websocket()?
            .finish(Reply {
                status: 101,
                body: Output::Events(7)
            })
            .is_err()
    );
    websocket()?.finish(Reply {
        status: 101,
        body: Output::WebSocket("approved"),
    })?;
    websocket()?.finish(Reply::<()> {
        status: 403,
        body: Output::Json(Value::Null),
    })?;
    Ok(())
}
