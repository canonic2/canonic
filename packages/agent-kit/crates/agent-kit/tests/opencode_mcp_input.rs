#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::{
    mcp::{Catalog, Questions},
    opencode::{
        api::mcp::{Server, Status},
        mcp::{Channel, Delivery, Error, Failure, Plan, Pool, Scope},
        tools::mcp::{self, Exposure, Origin},
    },
};
use canonic_mcp_kit::{
    Inbound, ModernOptions, ServerInfo, Session, SessionOptions, Tool,
    elicitation::{Answer, Request, Requests},
    rpc,
};
use serde_json::{Value, json};
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

#[derive(Default)]
struct Log {
    calls: Vec<Value>,
    reviews: Vec<String>,
    responses: Vec<Value>,
    effects: usize,
}

#[derive(Clone, Copy)]
enum Behavior {
    Normal,
    Invalid,
    Repeat,
    Dismiss,
    Extra,
    LateMismatch,
}

struct ServerChannel {
    session: Session,
    log: Rc<RefCell<Log>>,
    pending: Option<Value>,
    modern: bool,
    behavior: Behavior,
}

fn form() -> Request {
    Request::from_params(&json!({"mode":"form","message":"Choose",
        "requestedSchema":{"type":"object","properties":{"choice":{"type":"string","enum":["one","two"]}},
            "required":["choice"]}}),None).expect("valid choice")
}

impl ServerChannel {
    fn new(log: Rc<RefCell<Log>>, modern: bool, behavior: Behavior) -> Self {
        let tools = canonic_mcp_kit::Catalog::new(vec![Tool::new(
            "select",
            "Select",
            json!({"type":"object","properties":{"key":{"type":"integer"}}}),
        )])
        .expect("valid declaration");
        let options = SessionOptions {
            modern: Some(ModernOptions::new(ServerInfo::new("docs", "1"))),
            ..SessionOptions::default()
        };
        Self {
            session: Session::new(Arc::new(tools), options),
            log,
            pending: None,
            modern,
            behavior,
        }
    }

    fn interim(&mut self, id: &Value) -> Value {
        let external =
            Request::url("Sign in", "https://example.com/start", None).expect("HTTPS URL");
        let requests = Requests::new([("choice".into(), form()), ("external".into(), external)])
            .expect("bounded questions");
        let context = self.session.request_context(id).expect("modern call");
        let round = context
            .elicitation(requests, Some("opaque-state"))
            .expect("input round");
        let bytes = context
            .encode_interim(id, &round, 8192, &|| Ok(()))
            .expect("interim reply");
        assert!(self.session.finish(id));
        serde_json::from_slice(&bytes).expect("JSON result")
    }

    fn finish(&mut self, id: Value, response: Value) -> Value {
        assert!(self.session.finish(&id));
        let mut log = self.log.borrow_mut();
        if response["action"] == "accept" {
            log.effects += 1;
        }
        log.responses.push(response);
        rpc::success(id, json!({"content":[]}))
    }
}

impl Channel for ServerChannel {
    fn input_limit(&self) -> u8 {
        1
    }

    fn answer(
        &mut self,
        delivery: Delivery<'_>,
        questions: Questions<'_>,
    ) -> Result<Value, Failure> {
        assert!(delivery.timeout <= Duration::from_secs(30));
        assert_eq!(delivery.server, Some("docs"));
        self.log
            .borrow_mut()
            .reviews
            .push(delivery.directory.expect("caller").to_owned());
        let choice = match self.behavior {
            Behavior::Invalid => json!({"action":"accept","content":{"choice":"other"}}),
            Behavior::Dismiss => json!({"action":"cancel","content":{"private":"ignored"}}),
            _ => json!({"action":"accept","content":{"choice":"two"}}),
        };
        Ok(match questions {
            Questions::Legacy {
                method, question, ..
            } => {
                assert_eq!(method, "tools/call");
                assert_eq!(question.mode(), "form");
                choice
            }
            Questions::Modern { method, questions } => {
                assert_eq!(method, "tools/call");
                assert_eq!(
                    questions.as_value()["external"]["params"]["url"],
                    "https://example.com/start"
                );
                let mut answers = json!({"choice":choice,"external":{"action":"decline"}});
                if matches!(self.behavior, Behavior::Extra) {
                    answers["unknown"] = json!({"action":"accept"});
                }
                answers
            }
        })
    }

    fn exchange(&mut self, delivery: Delivery<'_>, frame: Value) -> Result<Option<Value>, Failure> {
        let raw = frame.clone();
        Ok(match self.session.receive_value(frame) {
            Inbound::Initialize { id, .. } => Some(
                self.session
                    .accept_initialize(id, &ServerInfo::new("docs", "1")),
            ),
            Inbound::Ignored => None,
            Inbound::Reply(reply) => Some(reply),
            Inbound::Tool { id, .. } => {
                assert_eq!(delivery.directory, Some("project-two"));
                self.log.borrow_mut().calls.push(raw.clone());
                if !self.modern {
                    self.pending = Some(id);
                    Some(
                        self.session
                            .request_elicitation(form())
                            .expect("legacy request")
                            .1,
                    )
                } else if raw["params"].get("inputResponses").is_none()
                    || matches!(self.behavior, Behavior::Repeat)
                {
                    Some(self.interim(&id))
                } else if matches!(self.behavior, Behavior::LateMismatch) {
                    assert!(self.session.finish(&id));
                    Some(json!({"jsonrpc":"2.0","id":id,"error":{
                        "code":rpc::HEADER_MISMATCH,"message":"changed during continuation"
                    }}))
                } else {
                    assert_eq!(raw["params"]["requestState"], "opaque-state");
                    assert_eq!(
                        raw["params"]["inputResponses"]["external"]["action"],
                        "decline"
                    );
                    Some(self.finish(id, raw["params"]["inputResponses"]["choice"].clone()))
                }
            }
            Inbound::Elicitation {
                answer: Answer::Response(answer),
                ..
            } => {
                let id = self.pending.take().expect("pending tool");
                Some(self.finish(id, answer.as_value()))
            }
            _ => panic!("unexpected message"),
        })
    }
}

fn exercise(modern: bool, behavior: Behavior) -> (Log, Result<(), Error>) {
    let settings = json!({"servers":{"docs":{
        "type":"remote","url":"https://example.com/mcp","timeout":{"execution":30000},
        "protocol":if modern {"2026-07-28"} else {"legacy"}
    }}});
    let plan = Plan::parse(&settings, "docs", |_| panic!()).expect("remote");
    let mut pool = Pool::new(
        json!({"name":"app","version":"1"}),
        json!({"elicitation":{"form":{},"url":{}}}),
    )
    .expect("capabilities");
    let log = Rc::new(RefCell::new(Log::default()));
    let mut acquire = |directory: &str| {
        let scope = Scope {
            principal: "one",
            account: None,
            revision: "1",
            directory,
            workspace: false,
        };
        pool.acquire(
            &plan,
            &scope,
            |_| true,
            |_| Ok(ServerChannel::new(log.clone(), modern, behavior)),
        )
        .expect("lease")
    };
    let first = acquire("project-one");
    let second = acquire("project-two");
    assert_eq!(first.shared_with(&second), modern);
    let result = second.with_client(|client| {
        client.refresh(Catalog::Tools).expect("tools");
        if matches!(behavior, Behavior::LateMismatch) {
            let error = client
                .call_with_refresh("select", &json!({"key":7}), |attempt, _, _| {
                    assert_eq!(attempt, canonic_agent_kit::mcp::ToolAttempt::Initial);
                    true
                })
                .expect_err("refusal");
            assert_eq!(error.code, "mcp_header_mismatch");
            assert!(client.catalog(Catalog::Tools).is_none());
            return Ok(Value::Null);
        }
        let server = Server {
            name: "docs".into(),
            status: Status::Connected,
            integration: None,
        };
        let mut tools = mcp::Catalog::new([]);
        tools
            .bind_session(&server, client, false, Some("ses_context"), |_| {
                Some(Exposure::Direct)
            })
            .expect("bind");
        let call = tools
            .prepare(
                Origin::Direct { execute: false },
                "docs_select",
                &json!({"key":7}),
                |_, _| true,
            )
            .expect("review");
        tools.invoke(call)
    });
    let status = result.map(|answer| {
        answer.expect("final tool output");
    });
    if status.is_err() {
        assert_eq!(
            second.with_client::<()>(|_| panic!("failed channel")),
            Err(Error::Closed)
        );
    }
    (log.take(), status)
}

#[test]
fn the_current_caller_answers_validated_questions_on_both_profiles() {
    for modern in [true, false] {
        let (log, status) = exercise(modern, Behavior::Normal);
        assert_eq!(status, Ok(()));
        assert_eq!(log.reviews, ["project-two"]);
        assert_eq!(log.effects, 1);
        assert_eq!(log.responses[0]["content"]["choice"], "two");
        assert_eq!(log.calls.len(), if modern { 2 } else { 1 });
        for call in &log.calls {
            assert_eq!(call["params"]["arguments"], json!({"key":7}));
            assert_eq!(
                call["params"]["_meta"]["ai.opencode/sessionID"],
                "ses_context"
            );
        }
        if modern {
            assert_ne!(log.calls[0]["id"], log.calls[1]["id"]);
        }
    }
}

#[test]
fn a_mismatch_after_answering_questions_never_restarts_the_operation() {
    let (log, status) = exercise(true, Behavior::LateMismatch);
    assert_eq!(status, Ok(()));
    assert_eq!(log.effects, 0);
    assert_eq!(log.reviews, ["project-two"]);
    assert_eq!(log.calls.len(), 2);
    assert!(log.calls[0]["params"].get("inputResponses").is_none());
    assert_eq!(log.calls[1]["params"]["requestState"], "opaque-state");
}

#[test]
fn dismissals_do_not_return_form_values_or_record_an_accepted_effect() {
    for modern in [true, false] {
        let (log, status) = exercise(modern, Behavior::Dismiss);
        assert_eq!(status, Ok(()));
        assert_eq!(log.effects, 0);
        assert_eq!(log.responses, [json!({"action":"cancel"})]);
    }
}

#[test]
fn invalid_extra_and_repeated_questions_stop_the_exchange_without_replay() {
    for (modern, behavior) in [
        (false, Behavior::Invalid),
        (true, Behavior::Invalid),
        (true, Behavior::Extra),
        (true, Behavior::Repeat),
    ] {
        let (log, status) = exercise(modern, behavior);
        assert_eq!(status, Err(Error::Delivery));
        assert_eq!(log.effects, 0);
        assert_eq!(log.reviews, ["project-two"]);
        assert_eq!(log.responses, [] as [Value; 0]);
        assert_eq!(
            log.calls.len(),
            if matches!(behavior, Behavior::Repeat) {
                2
            } else {
                1
            }
        );
    }
}
