#![cfg(all(feature = "opencode", feature = "relay"))]

use canonic_agent_kit::opencode::{
    api::{
        Api, Error, Response,
        generate::{Audio, Handshake, Status, Task, image},
    },
    config::{Layer, Settings},
    policy::Source,
};
use serde_json::{Value, json};

fn schema() -> Value {
    let mut doc = json!({"paths":{"/location":{"get":{"operationId":"location.get"}}}});
    for (id, path) in [
        ("text", "/text"),
        ("textLegacy", "/legacy"),
        ("speech", "/speech"),
        ("image", "/image"),
        ("decisions", "/decisions"),
        ("transcription", "/transcription"),
        ("video.create", "/video"),
        ("video.get", "/video/{id}"),
        ("voice.models", "/voices"),
        ("voice.session", "/voice"),
        ("websearch.providers", "/providers"),
        ("websearch.query", "/search"),
        ("usage.limits", "/usage"),
    ] {
        let global = !id.starts_with("websearch") && id != "usage.limits";
        let op = if id.starts_with("websearch") {
            id.to_owned()
        } else if id.starts_with("voice.") || id == "usage.limits" {
            format!("experimental.{id}")
        } else {
            format!("experimental.generate.{id}")
        };
        let method = if matches!(
            id,
            "video.get" | "voice.models" | "websearch.providers" | "usage.limits"
        ) {
            "get"
        } else {
            "post"
        };
        let mut parameters = vec![];
        if !global {
            parameters.push(json!({"in":"query","name":"location","schema":{"type":"object"}}));
        }
        if id == "video.get" {
            parameters
                .push(json!({"in":"path","name":"id","required":true,"schema":{"type":"string"}}));
        }
        let mime = if id == "speech" {
            "application/octet-stream"
        } else {
            "application/json"
        };
        let mut route = json!({"operationId":op,"parameters":parameters,
            "responses":{"200":{"content":{(mime):{"schema":{"type":"object"}}}}}});
        if method == "post" {
            let mut input = json!({"type":"object"});
            if matches!(id, "text" | "textLegacy") {
                input["required"] = json!(["prompt"]);
                input["properties"] = json!({"prompt":{"type":"string"}});
            }
            route["requestBody"] =
                json!({"required":true,"content":{"application/json":{"schema":input}}});
        }
        doc["paths"][path] = json!({(method):route});
    }
    doc
}

fn result(data: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"data":data})),
    }
}

#[test]
fn generation_preserves_private_input_and_never_replays_an_ambiguous_write() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    assert!(
        api.generate(Task::Text, json!({"prompt":5}), |_| panic!())
            .is_err()
    );
    for (task, path) in [(Task::Text, "/text"), (Task::LegacyText, "/legacy")] {
        let body =
            json!({"prompt":"verbatim","model":{"id":"a","providerID":"p","variant":"slow"}});
        let reply = api
            .generate(task, body.clone(), |r| {
                assert_eq!(r.path, path);
                assert_eq!(r.body.as_ref(), Some(&body));
                assert_eq!(r.query, Vec::<(String, String)>::new());
                Ok(result(&json!({"text":"reply"})))
            })
            .unwrap();
        assert_eq!(reply["text"], "reply");
    }
    let mut writes = 0;
    assert!(
        api.generate(Task::Text, json!({"prompt":"write"}), |_| {
            writes += 1;
            Err(Error::Transport)
        })
        .is_err()
    );
    assert_eq!(writes, 1);
}

#[test]
fn question_names_order_and_typed_choice_values_are_correlated() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let first = json!({"type":"choice","name":"pick","instructions":"select",
        "choices":[{"value":"true"},{"value":false}]});
    let second = json!({"type":"predicate","name":"check","instructions":"review"});
    let body = json!({"model":{"id":"a","providerID":"p"},"questions":[first,second],"input":[]});
    let mut duplicate = body.clone();
    duplicate["questions"][1]["name"] = json!("pick");
    assert!(
        api.generate(Task::Decisions, duplicate, |_| panic!())
            .is_err()
    );
    let answers = json!({"answers":[
        {"name":"pick","type":"choice","choice":"true","probabilities":[],"confidence":0.8},
        {"name":"check","type":"error","reason":"unavailable"}]});
    let send = |v: &Value| api.generate(Task::Decisions, body.clone(), |_| Ok(result(v)));
    assert_eq!(send(&answers).unwrap(), answers);
    let mut wrong = answers.clone();
    wrong["answers"][0]["choice"] = json!(true);
    assert!(send(&wrong).is_err());
    wrong = answers.clone();
    wrong["answers"].as_array_mut().unwrap().reverse();
    assert!(send(&wrong).is_err());
    assert!(send(&json!({"answers":[]})).is_err());
}

#[test]
fn sdk_calls_keep_answers_tied_to_the_original_question_and_preserve_metadata() {
    let model = json!({"id":"sample","providerID":"offline"});
    let body = json!({"model":model,"input":[{"type":"text","text":"unchanged"}],"questions":[
        {"type":"score","name":"rank","instructions":"judge","levels":[{"label":"first"},{"label":"second"}]},
        {"type":"predicate","name":"check","instructions":"review"}
    ]});
    let request = || Task::Decisions.prepare(body.clone()).unwrap();
    assert_eq!(request().operation(), "experimental.generate.decisions");
    assert_eq!(request().input(), &body);
    let result = json!({"native":{"opaque":true},"tokens":{"input":20},"answers":[
        {"type":"score","name":"rank","score":0.75,"confidence":0.75,"probabilities":[
           {"value":0,"label":"first","probability":0.25},{"value":1,"label":"second","probability":0.75}]},
        {"type":"predicate","name":"check","probability":0.5}
    ]});
    assert_eq!(request().confirm(result.clone()).unwrap(), result);
    for (path, bad) in [
        ("/answers/0/probabilities/1/label", json!("third")),
        ("/answers/0/probabilities/0/probability", json!(1.2)),
        ("/answers/0/confidence", json!(-1)),
        ("/answers/1/probability", Value::Null),
    ] {
        let mut invalid = result.clone();
        *invalid.pointer_mut(path).unwrap() = bad;
        assert!(request().confirm(invalid).is_err());
    }
}

#[test]
fn media_rejects_malformed_results_without_requiring_an_http_document() {
    let model = json!({"id":"sample","providerID":"offline"});
    let request = |mime: &str| {
        Task::Transcription.prepare(json!({"model":model,"audio":{"data":"AQI=","mime":mime}}))
    };
    assert!(request("image/png").is_err());
    for data in [
        json!({"text":"","duration":-1}),
        json!({"text":"","words":{}}),
        json!({"text":"","segments":[{"text":"word","startSeconds":1.5,"endSeconds":1.0}]}),
    ] {
        assert!(request("audio/wav").unwrap().confirm(data).is_err());
    }
    let image = Task::Image
        .prepare(json!({"model":model,"prompt":"fixture"}))
        .unwrap();
    assert!(
        image
            .confirm(json!({"images":[{"type":"image","mime":"text/html","data":"AQI="}]}))
            .is_err()
    );
    let text = Task::Text.prepare(json!({"prompt":"fixture"})).unwrap();
    assert!(text.confirm(json!({"text":false})).is_err());
}

#[test]
fn media_obeys_decoded_byte_limits_and_checks_timing_and_payload_type() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let model = json!({"id":"a","providerID":"p"});
    let reply = api
        .generate(
            Task::Image,
            json!({"model":model,"prompt":"fixture"}),
            |_| {
                Ok(result(
                    &json!({"images":[{"type":"image","mime":"image/png","data":"AQI="}]}),
                ))
            },
        )
        .unwrap();
    assert_eq!(image(&reply, 0, 2).unwrap(), [1, 2]);
    assert!(image(&reply, 0, 1).is_err());
    let speech = |max, mime: &str| {
        api.speech(json!({"model":model,"text":"fixture"}), max, |_| {
            Ok(Audio {
                status: 200,
                content_type: mime.into(),
                bytes: vec![1, 2, 3],
            })
        })
    };
    assert_eq!(speech(3, "audio/pcm; rate=24000").unwrap().bytes, [1, 2, 3]);
    assert!(speech(2, "application/octet-stream").is_err());
    assert!(speech(4, "text/html").is_err());
    let transcribe = |end| {
        api.generate(Task::Transcription,
        json!({"model":model,"audio":{"data":"AQI=","mime":"audio/pcm"}}),|_|{
        Ok(result(&json!({"text":"word","words":[{"startSeconds":1,"endSeconds":end,"text":"word"}]})))
    })
    };
    assert!(transcribe(0).is_err());
    assert!(transcribe(2).is_ok());
}

#[test]
fn video_recovery_rejects_stale_results_and_cannot_reopen_a_completed_job() {
    use canonic_agent_kit::opencode::api::generate::VideoJob;
    let pending = json!({"id":"selected","status":"running"});
    let done = json!({"id":"selected","status":"completed","blobs":[{"id":"one"},{"id":"two"}]});
    assert!(VideoJob::started(done.clone()).is_err());
    assert!(VideoJob::resume("other", pending.clone()).is_err());
    let mut job = VideoJob::started(pending.clone()).unwrap();
    assert_eq!(job.poll_input(), Some(json!({"id":"selected"})));
    for value in [
        json!({"id":"other","status":"running"}),
        json!({"id":"selected","status":"error"}),
        json!({"id":"selected","status":"completed","blobs":[]}),
        json!({"id":"selected","status":"completed","blobs":[{"id":"one"},{"id":"one"}]}),
    ] {
        assert!(job.refresh(value).is_err());
        assert_eq!(*job.state(), pending);
    }
    assert_eq!(job.refresh(done.clone()).unwrap(), Status::Completed);
    assert!(job.refresh(pending).is_err());
    assert!(job.poll_input().is_none());
    assert_eq!(*job.state(), done);
    let resumed = VideoJob::resume("selected", done).unwrap();
    assert_eq!(resumed.status(), Status::Completed);
}

#[test]
fn polling_retains_job_identity_and_stops_at_the_first_terminal_state() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    assert!(api.video("bad/id", |_| panic!()).is_err());
    let mut job = api
        .start_video(
            json!({"model":{"id":"a","providerID":"p"},"prompt":"test"}),
            |_| Ok(result(&json!({"id":"one","status":"running"}))),
        )
        .unwrap();
    assert!(job.poll(|_| Err(Error::Transport)).is_err());
    assert!(
        job.poll(|_| Ok(result(&json!({"id":"two","status":"completed","blobs":[]}))))
            .is_err()
    );
    assert_eq!(job.status(), Status::Running);
    assert_eq!(
        job.poll(|r| {
            assert_eq!(r.path, "/video/one");
            Ok(result(
                &json!({"id":"one","status":"completed","blobs":[{"id":"video_blob"}]}),
            ))
        })
        .unwrap(),
        Status::Completed
    );
    assert_eq!(job.state()["blobs"][0]["id"], "video_blob");
    assert_eq!(job.poll(|_| panic!()).unwrap(), Status::Completed);
    let resumed = api
        .video("two", |_| {
            Ok(result(&json!({
                "id":"two","status":"error","reason":"expired","error":"private"
            })))
        })
        .unwrap();
    assert_eq!(resumed.status(), Status::Failed);
    assert_eq!(resumed.id(), "two");
}

#[test]
fn voice_negotiation_rejects_unavailable_transports_and_mismatched_private_responses() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let list = api
        .voices(|_| {
            Ok(result(&json!({"models":[
                {"model":"live","transports":["websocket","webrtc"],"available":true},
                {"model":"hidden","transports":["websocket"],"available":false}
            ]})))
        })
        .unwrap();
    let ws = json!({"type":"websocket"});
    let rtc = json!({"type":"webrtc","sdp":"offer"});
    assert!(list.begin("hidden", &ws, None, |_| panic!()).is_err());
    assert!(
        list.begin("live", &json!({"type":"other"}), None, |_| panic!())
            .is_err()
    );
    let answer = json!({"transport":{"type":"webrtc","sdp":"answer"}});
    assert!(
        list.begin("live", &ws, None, |_| Ok(result(&answer)))
            .is_err()
    );
    assert!(
        matches!(list.begin("live",&rtc,None,|_|Ok(result(&answer))).unwrap(),Handshake::WebRtc{sdp} if sdp=="answer")
    );
    let socket = |expiry: &Value| {
        list.begin("live",&ws,Some(&json!({"audio":true})),|r|{
        assert_eq!(r.body.unwrap()["session"]["audio"],true);
        Ok(result(&json!({"transport":{"type":"websocket","url":"wss://example.com","token":"private","expiresAt":expiry}})))
    })
    };
    assert!(socket(&json!("NaN")).is_err());
    assert!(
        matches!(socket(&json!(100)).unwrap(),Handshake::WebSocket{token,..} if token=="private")
    );
}

#[test]
fn a_keyless_socket_is_explicit_and_cannot_consume_or_leak_an_authenticated_ticket() {
    use canonic_agent_kit::opencode::api::generate::VoiceOffer;
    let catalog =
        json!({"models":[{"model":"example","available":true,"transports":["websocket"]}]});
    let socket = json!({"type":"websocket"});
    let offer = || VoiceOffer::keyless(&catalog, "example", None).unwrap();
    let required = || VoiceOffer::prepare(&catalog, "example", &socket, None).unwrap();
    let reply = |url: &str, token: &str| json!({"transport":{"type":"websocket","url":url,"token":token,"expiresAt":25}});
    let endpoint = "wss://example.invalid/v1/realtime?model=sample";
    let anonymous = reply(endpoint, "");
    let signed = reply(endpoint, "fixture");
    assert!(required().confirm(&anonymous).is_err());
    assert!(required().confirm(&reply(endpoint, " ")).is_err());
    assert!(offer().confirm(&signed).is_err());
    let ticket = || required().confirm(&signed).unwrap();
    assert!(ticket().socket(25.0, |_| panic!()).is_err());
    assert!(ticket().socket(f64::NAN, |_| panic!()).is_err());
    assert!(ticket().socket(24.0, |_| false).is_err());
    for url in [
        "wss://user@example.invalid",
        "https://example.invalid",
        "ws://example.invalid/#fragment",
    ] {
        let value = required().confirm(&reply(url, "fixture")).unwrap();
        assert!(value.socket(1.0, |_| panic!()).is_err());
    }
    let (_, token) = offer()
        .confirm(&anonymous)
        .unwrap()
        .socket(24.5, |url| url == endpoint)
        .unwrap();
    assert!(token.is_none());
    let (_, token) = ticket().socket(24.5, |url| url == endpoint).unwrap();
    assert!(matches!(token.as_deref(), Some("fixture")));
    let document = schema();
    let api = Api::discover(&document).unwrap();
    let voices = api.voices(|_| Ok(result(&catalog))).unwrap();
    let session = voices
        .keyless("example", None, |request| {
            assert_eq!(request.body.as_ref(), Some(offer().input()));
            Ok(result(&anonymous))
        })
        .unwrap();
    assert!(session.socket(1.0, |url| url == endpoint).is_ok());
}

#[test]
fn search_rechecks_policy_and_usage_must_match_the_bound_workspace() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = api
        .location(None, |_| {
            Ok(Response {
                status: 200,
                body: Some(json!({
                    "directory":"/demo","project":{"id":"a","directory":"/demo","canonical":"/demo"}
                })),
            })
        })
        .unwrap();
    let scoped = |data: &Value| Response {
        status: 200,
        body: Some(json!({"data":data,"location":{"directory":"/demo"}})),
    };
    let search = scope
        .search_providers(|_| Ok(scoped(&json!([{"id":"vendor","name":"direct"}]))))
        .unwrap();
    let settings = Settings::resolve([]).unwrap();
    let layer = Layer::parse(
        Source::Managed,
        r#"{"policies":[{"action":"websearch.use","resource":"vendor","effect":"deny"}]}"#,
    )
    .unwrap();
    let restricted = Settings::resolve([layer]).unwrap();
    assert_eq!(search.visible(restricted.policies()).count(), 0);
    assert!(
        search
            .query("vendor", "term", restricted.policies(), |_| panic!())
            .is_err()
    );
    let query = |id: &str| {
        search.query("vendor", "term", settings.policies(), |r| {
            assert_eq!(r.query, [("location[directory]".into(), "/demo".into())]);
            assert_eq!(r.body.unwrap()["providerID"], "vendor");
            Ok(scoped(
                &json!({"providerID":id,"results":[{"url":"https://example.com","time":{}}]}),
            ))
        })
    };
    assert!(query("other").is_err());
    assert_eq!(
        query("vendor").unwrap()["results"][0]["url"],
        "https://example.com"
    );
    let limits = json!({"workspace":{"id":"a","usageURL":"https://example.com"},"budgets":[]});
    assert!(scope.usage_limits("b", |_| Ok(scoped(&limits))).is_err());
    assert!(
        scope
            .usage_limits("a", |_| Ok(scoped(&Value::Null)))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        scope
            .usage_limits("a", |_| Ok(scoped(&limits)))
            .unwrap()
            .unwrap(),
        limits
    );
    scope.invalidate();
    assert!(
        search
            .query("vendor", "term", settings.policies(), |_| panic!())
            .is_err()
    );
}
