//! Chrome evaluation and browser lifetime regressions.
use super::*;
use crate::browser::{
    contract::Mode,
    evaluation::EvaluationValue,
    page::{Action, Condition, Load, Locator, Navigation},
};
use futures_util::FutureExt;

async fn settled(session: &Session, id: Uuid) -> Operation {
    let operation = session
        .wait(id, Instant::now() + Duration::from_secs(35))
        .await
        .unwrap();
    assert!(operation.settled, "{operation:?}");
    operation
}

async fn successful(session: &Session, id: Uuid) -> Value {
    let operation = settled(session, id).await;
    assert_eq!(operation.outcome, Outcome::Succeeded, "{operation:?}");
    operation.result.unwrap()
}

async fn send(session: &Session, request: Request) -> Value {
    successful(
        session,
        session.submit(Uuid::new_v4(), request, 30000).unwrap(),
    )
    .await
}

fn evaluate(scope: Reference, expression: &str) -> Request {
    Request::Evaluate {
        scope,
        expression: expression.into(),
        is_function: None,
        argument: EvaluationValue::default(),
        return_handle: false,
    }
}

fn reference(value: &Value, key: &str) -> Reference {
    serde_json::from_value(value[key].clone()).unwrap()
}

#[tokio::test]
async fn evaluation_deadline_discards_late_value_and_transport_loss_reports_dispatch() {
    let (mut worker, mut peer, _root, _context, page) = investigation::owned_page().await;
    let (session, _ordinary, mut executions, _responses, _controls) =
        execution_concurrency::client(&worker);
    let value = json!({"result":{"type":"object","value":{"n":42}}});
    let timed = session
        .submit(
            Uuid::new_v4(),
            Request::Batch {
                requests: vec![evaluate(page, "42")],
            },
            500,
        )
        .unwrap();
    let command_to_run = executions.try_recv().unwrap();
    let task = tokio::spawn(async move {
        worker.perform(command_to_run).await;
        worker
    });
    let late = command(&mut peer, "Runtime.callFunctionOn").await;
    let expired = settled(&session, timed).await;
    assert_eq!(expired.outcome, Outcome::Unknown);
    assert_eq!(expired.code.as_deref(), Some("EVALUATION_TIMEOUT"));
    assert_eq!(
        expired.result.unwrap()["partial"]["backendFailure"],
        json!({
            "source":"cdp-transport", "kind":"deadline", "method":"Runtime.callFunctionOn", "dispatch":"possibly_dispatched"
        })
    );
    assert_eq!(session.status()["phase"], "ready");
    let mut worker = task.await.unwrap();
    let transport = worker.connection.clone().unwrap();
    assert_eq!(transport.status().pending, 1);
    reply(&mut peer, &late, value.clone()).await;

    let interrupted = session
        .submit(
            Uuid::new_v4(),
            Request::Batch {
                requests: vec![evaluate(page, "42"), evaluate(page, "42")],
            },
            5000,
        )
        .unwrap();
    let command_to_run = executions.try_recv().unwrap();
    let task = tokio::spawn(async move { worker.perform(command_to_run).await });
    let completed = command(&mut peer, "Runtime.callFunctionOn").await;
    reply(&mut peer, &completed, value).await;
    command(&mut peer, "Runtime.callFunctionOn").await;
    assert_eq!(
        transport.status().pending,
        1,
        "Late reply released its admission slot"
    );
    assert_eq!(transport.status().retained_replies, 0);
    peer.close(None).await.unwrap();

    let lost = settled(&session, interrupted).await;
    assert_eq!(lost.outcome, Outcome::Unknown);
    assert_eq!(lost.code.as_deref(), Some("OUTCOME_UNKNOWN"));
    let receipt = lost.result.unwrap();
    assert_eq!(receipt["completedActions"], 1);
    assert_eq!(receipt["results"][0]["value"]["value"], 42);
    assert_eq!(
        receipt["partial"]["backendFailure"],
        json!({
            "source":"cdp-transport", "kind":"connection-lost", "method":"Runtime.callFunctionOn", "dispatch":"possibly_dispatched", "reason":"eof"
        })
    );
    assert_eq!(session.status()["phase"], "lost");
    assert_eq!(session.status()["failure"], "BACKEND_LOST");
    assert_eq!(session.status()["transportLoss"], "eof");
    task.await.unwrap();
}

#[tokio::test]
async fn saturated_value_evaluations_leave_room_for_sibling_commands_and_context_close() {
    use crate::browser::cdp::{CONTROL_RESERVE, Dispatch, Error as TransportError, MAX_PENDING};

    let (mut worker, mut peer, _root, context, page) = investigation::owned_page().await;
    let transport = worker.connection.clone().unwrap();
    let page_session = worker
        .index
        .route(page, Some(Kind::Page))
        .unwrap()
        .session_id;
    let ordinary_slots = MAX_PENDING - CONTROL_RESERVE;
    let evaluations = ordinary_slots - CONTROL_RESERVE;
    let params = json!({"functionDeclaration":"function(){return new Promise(()=>{})}","uniqueContextId":"world-acme","awaitPromise":true,"returnByValue":true});
    tokio::time::pause();
    let expires = Instant::now() + Duration::from_secs(1);
    let mut pending = Vec::new();
    for _ in 0..evaluations {
        let (transport, session, params) =
            (transport.clone(), page_session.clone(), params.clone());
        pending.push(tokio::spawn(async move {
            transport
                .call_sized(
                    Some(&session),
                    "Runtime.callFunctionOn",
                    params,
                    Lane::Ordinary,
                    expires,
                    CallOptions::ValueEvaluation,
                )
                .await
        }));
    }
    for _ in 0..evaluations {
        let request = command(&mut peer, "Runtime.callFunctionOn").await;
        assert_eq!(request["sessionId"], page_session);
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    for call in pending {
        assert!(matches!(
            call.await.unwrap(),
            Err(TransportError::Timeout {
                dispatch: Dispatch::PossiblyDispatched
            })
        ));
    }
    tokio::time::resume();
    assert_eq!(transport.status().pending, evaluations);
    assert!(matches!(
        transport
            .call_sized(
                Some(&page_session),
                "Runtime.callFunctionOn",
                params,
                Lane::Ordinary,
                deadline(),
                CallOptions::ValueEvaluation,
            )
            .await,
        Err(TransportError::Busy)
    ));

    let sibling = transport.clone();
    let reading = tokio::spawn(async move {
        sibling
            .call(
                Some("session-sibling"),
                "Runtime.getHeapUsage",
                json!({}),
                Lane::Ordinary,
                deadline(),
            )
            .await
    });
    let read = command(&mut peer, "Runtime.getHeapUsage").await;
    assert_eq!(read["sessionId"], "session-sibling");
    reply(
        &mut peer,
        &read,
        json!({"usedSize":1,"totalSize":2,"embedderHeapUsedSize":0,"backingStorageSize":0}),
    )
    .await;
    assert_eq!(reading.await.unwrap().unwrap()["usedSize"], 1);

    let id = Uuid::new_v4();
    worker
        .shared
        .state
        .lock()
        .unwrap()
        .begin(id, "fixture".into())
        .unwrap();
    let closing = tokio::spawn(async move {
        worker
            .execute_one(id, Request::ContextClose { context }, deadline())
            .await
    });
    let close = command(&mut peer, "Target.disposeBrowserContext").await;
    assert_eq!(close["params"]["browserContextId"], "context-acme");
    reply(&mut peer, &close, json!({})).await;
    assert_eq!(closing.await.unwrap().unwrap()["closed"], true);
    assert_eq!(transport.status().pending, 0);
    assert_eq!(transport.status().retired_calls, evaluations);
    transport.close(deadline()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires a selected private Chrome cache and native host access"]
async fn native_chrome_waits_and_evaluation_preserve_two_contexts() {
    std::env::var_os("TESTRUN_BROWSER_ROOT").expect("Select a private browser cache");
    let bundle = crate::browser::preparation::prepare_chrome(|_| {})
        .await
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let private = root.path().join("state");
    crate::artifacts::directory(&private).unwrap();
    let session = Session::launch_connection(
        bundle,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        LaunchOptions {
            media_fixtures: Default::default(),
            proxy: None,
            engine: Engine::Chrome,
            mode: Mode::Headless,
            context: ContextOptions::default(),
        },
        &private,
    )
    .unwrap();
    let exercise = async {
        let ready = successful(&session, session.startup()).await;
        let page = reference(&ready, "page");
        let context = send(
            &session,
            Request::ContextCreate {
                options: ContextOptions::default(),
            },
        )
        .await;
        let sibling = send(
            &session,
            Request::PageCreate {
                context: reference(&context, "context"),
                select: true,
            },
        )
        .await;
        let sibling = reference(&sibling, "page");
        send(
            &session,
            evaluate(sibling, "globalThis.fixtureState = 'signed in'"),
        )
        .await;
        let timer = session
            .submit(
                Uuid::new_v4(),
                evaluate(page, "new Promise(r => setTimeout(() => r('x'), 2500))"),
                15000,
            )
            .unwrap();
        let poll = session
            .wait(timer, Instant::now() + Duration::from_millis(10))
            .await
            .unwrap();
        assert!(!poll.settled);
        assert_eq!(successful(&session, timer).await["value"]["value"], "x");

        assert_submit_batch_completes_once(&session, page).await;

        let id = session
            .submit(
                Uuid::new_v4(),
                evaluate(page, "new Promise(() => { globalThis.started = true })"),
                500,
            )
            .unwrap();
        let expired = settled(&session, id).await;
        assert_eq!(
            expired.code.as_deref(),
            Some("EVALUATION_TIMEOUT"),
            "{expired:?}"
        );
        assert_eq!(expired.outcome, Outcome::Unknown);
        assert_eq!(
            expired.result.unwrap()["backendFailure"]["dispatch"],
            "possibly_dispatched"
        );
        assert_eq!(session.status()["phase"], "ready");
        assert_eq!(
            send(&session, evaluate(page, "started")).await["value"]["value"],
            true
        );
        assert_eq!(
            send(&session, evaluate(sibling, "fixtureState")).await["value"]["value"],
            "signed in"
        );
    };
    let result = std::panic::AssertUnwindSafe(exercise).catch_unwind().await;
    successful(&session, session.disconnect(30000).unwrap()).await;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

async fn assert_submit_batch_completes_once(session: &Session, page: Reference) {
    let html = concat!(
        "<form onsubmit='event.preventDefault();",
        "globalThis.submits=(globalThis.submits??0)+1; this.replaceChildren()'>",
        "<button>Save</button></form>",
    );
    send(
        session,
        Request::PageNavigate {
            page,
            navigation: Navigation::SetContent {
                html: html.into(),
                wait_until: Load::Load,
            },
        },
    )
    .await;
    let locator = Locator::Role {
        role: "button".into(),
        name: Some("Save".into()),
        exact: true,
        regex: false,
    };
    let requests = vec![
        Request::PageWait {
            page,
            frame: None,
            locator: Some(locator.clone()),
            condition: Condition::Enabled {},
        },
        Request::PageAction {
            page,
            frame: None,
            locator: locator.clone(),
            action: Action::Click {},
            force: false,
            postcondition: None,
        },
        Request::PageWait {
            page,
            frame: None,
            locator: Some(locator),
            condition: Condition::Detached {},
        },
        evaluate(page, "submits"),
    ];
    let batch = send(session, Request::Batch { requests }).await;
    assert_eq!(batch["results"][1]["dispatchCompleted"], true);
    assert_eq!(batch["results"][3]["value"]["value"], 1);
}
