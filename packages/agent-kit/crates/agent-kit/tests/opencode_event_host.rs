//! Round-trip hosted notifications and log replay through independent readers.
#![cfg(all(feature = "opencode", feature = "relay", feature = "sessions"))]
use canonic_agent_kit::opencode::api::{
    Api, Error,
    events::{Delivery, Filter, Subscribers},
    schema::router::{Input, Output, Router, stream::Log},
    session::Journal,
};
use serde_json::{Value, json};
use std::ops::ControlFlow;

fn catalog() -> Value {
    let schema = json!({"schema":{"properties":{"data":{"$ref":"#/components/schemas/Encoded"}}}});
    json!({
        "paths":{
            "/api/event":{"get":{"operationId":"event.subscribe",
                "parameters":[{"in":"query","name":"types","schema":{"type":"string"}}],
                "responses":{"200":{"content":{"text/event-stream":schema}}}
            }},
            "/api/session/{sessionID}/log":{"get":{"operationId":"experimental.session.log",
                "parameters":[
                    {"in":"path","name":"sessionID","schema":{"type":"string"},"required":true},
                    {"in":"query","name":"after","schema":{"type":"string"}},
                    {"in":"query","name":"follow","schema":{"type":"string"}}
                ],
                "responses":{"200":{"content":{"text/event-stream":schema}}}
            }}
        },
        "components":{"schemas":{"Encoded":{"type":"string","contentMediaType":"application/json",
            "contentSchema":{"type":"object","properties":{"type":{"type":"string"}},"required":["type"]}
        }}}
    })
}

#[test]
fn filters_keep_the_marker_and_slow_consumers_lose_only_their_own_stream() -> Result<(), Error> {
    let spec = catalog();
    let api = Api::discover(&spec)?;
    let mut router = Router::new(&api);
    router.mount("event.subscribe")?;
    let pairs = [("types".into(), "config.updated".into())];
    let subscribe = || {
        router
            .admit("GET", "/api/event", &pairs, Input::Empty, |_| true)?
            .subscribe()
    };
    let Output::Events(mut first) = subscribe()?.body else {
        panic!()
    };
    let Output::Events(mut second) = subscribe()?.body else {
        panic!()
    };
    let marker = json!({"type":"server.connected","id":"evt_start","data":{"stream":"stream_a"}});
    let update =
        json!({"type":"config.updated","id":"evt_change","created":2,"data":["line\nbreak"]});
    let mut bytes = Vec::new();
    assert!(first.publish(&update, |_| panic!()).is_err());
    assert!(first.publish(&marker, |buf| {
        bytes.extend_from_slice(buf);
        true
    })?);
    assert!(first.publish(&marker, |_| panic!()).is_err());
    assert!(!first.publish(&json!({"type":"ignored"}), |_| panic!())?);
    assert!(first.publish(&update, |buf| {
        bytes.extend_from_slice(buf);
        true
    })?);
    assert!(matches!(
        second.publish(&marker, |_| false),
        Err(Error::Transport)
    ));
    assert!(second.publish(&marker, |_| panic!()).is_err());

    let mut items = Vec::new();
    let mut clients = Subscribers::default();
    let (_, source) = clients.subscribe(Filter::default(), |delivery| {
        if let Delivery::Event(event) = delivery {
            items.push(event.raw().clone());
        }
        ControlFlow::Continue(())
    });
    let mut source = source.ok_or(Error::Transport)?;
    for chunk in bytes.chunks(3) {
        assert!(source.feed(&mut clients, chunk)?);
    }
    source.disconnect(&mut clients);
    drop(clients);
    assert_eq!(items, [marker, update]);
    let overflow =
        json!({"type":"config.updated","id":"evt_over","created":3,"data":"x".repeat(1024*1024)});
    assert!(matches!(
        first.publish(&overflow, |_| panic!()),
        Err(Error::Transport)
    ));
    assert!(
        first
            .publish(&json!({"type":"config.updated"}), |_| panic!())
            .is_err()
    );
    Ok(())
}

fn log(router: &Router<'_>, after: &str, through: Option<u64>, follow: bool) -> Result<Log, Error> {
    let mut pairs = vec![("follow".into(), follow.to_string())];
    if !after.is_empty() {
        pairs.push(("after".into(), after.into()));
    }
    let call = router.admit(
        "GET",
        "/api/session/ses_a/log",
        &pairs,
        Input::Empty,
        |_| true,
    )?;
    let Output::Events(log) = call.session_log(through)?.body else {
        panic!()
    };
    Ok(log)
}

fn event(seq: u64) -> Value {
    json!({"type":"session.renamed","id":format!("evt_{seq}"),"created":1,
        "data":{"sessionID":"ses_a","title":"title"},
        "durable":{"aggregateID":"ses_a","seq":seq,"version":1}})
}

#[test]
fn replay_and_follow_require_consecutive_committed_events_and_a_single_barrier() -> Result<(), Error>
{
    let spec = catalog();
    let api = Api::discover(&spec)?;
    let mut router = Router::new(&api);
    router.mount("experimental.session.log")?;
    let mut stream = log(&router, "1", Some(2), true)?;
    assert_eq!(stream.after(), Some(1));
    assert!(stream.sync(|_| panic!()).is_err());
    assert!(stream.publish(&event(3), |_| panic!()).is_err());
    let mut foreign = event(2);
    foreign["data"]["sessionID"] = "ses_other".into();
    assert!(stream.publish(&foreign, |_| panic!()).is_err());
    let mut bytes = Vec::new();
    let mut send = |chunk: &[u8]| {
        bytes.extend_from_slice(chunk);
        true
    };
    stream.publish(&event(2), &mut send)?;
    assert!(stream.publish(&event(3), |_| panic!()).is_err());
    assert!(stream.sync(&mut send)?);
    assert!(stream.sync(|_| panic!()).is_err());
    stream.publish(&event(3), send)?;
    assert!(stream.publish(&event(3), |_| panic!()).is_err());
    let mut journal: Journal = serde_json::from_value(json!({
        "session":"ses_a","message":"msg_x","input":"user","after":1,"progress":"Unconfirmed"
    }))
    .expect("saved journal");
    let mut reader = journal.stream();
    for chunk in bytes.chunks(7) {
        reader.feed(chunk, |_, _, _| true)?;
    }
    reader.finish()?;
    assert_eq!(journal.after(), Some(3));
    Ok(())
}

#[test]
fn empty_finite_log_and_transport_failure_do_not_advance_the_cursor() -> Result<(), Error> {
    let spec = catalog();
    let api = Api::discover(&spec)?;
    let mut router = Router::new(&api);
    router.mount("experimental.session.log")?;
    for invalid in ["-1", "1.5", "4", "9007199254740992"] {
        assert!(log(&router, invalid, Some(3), true).is_err());
    }
    let mut empty = log(&router, "", None, false)?;
    assert!(!empty.sync(|_| true)?);
    assert!(empty.publish(&event(0), |_| panic!()).is_err());
    let mut failed = log(&router, "", Some(2), false)?;
    assert!(matches!(
        failed.publish(&event(1), |_| false),
        Err(Error::Transport)
    ));
    assert_eq!(failed.after(), None);
    assert!(failed.publish(&event(1), |_| panic!()).is_err());
    Ok(())
}
