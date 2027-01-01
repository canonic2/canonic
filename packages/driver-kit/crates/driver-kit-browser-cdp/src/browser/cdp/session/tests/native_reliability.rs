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

#[tokio::test]
async fn transport_loss_updates_status_before_queued_events_drain_or_next_request() {
    let (mut worker, mut peer, _root, _context, _page) = investigation::owned_page().await;
    let (session, _ordinary, _executions, _responses, _controls) =
        execution_concurrency::client(&worker);
    let transport = worker.connection.clone().unwrap();

    // Overflow the critical event queue without draining `worker.events`.
    for i in 0..=crate::browser::cdp::MAX_CRITICAL_EVENTS {
        super::send(
            &mut peer,
            json!({
                "method": "Target.targetDestroyed",
                "params": {"targetId": format!("foreign-{i}")},
            }),
        )
        .await;
    }
    assert_eq!(
        tokio::time::timeout_at(deadline(), transport.lost())
            .await
            .unwrap(),
        crate::browser::cdp::Loss::EventCapacity
    );

    // Status and submission reflect transport loss immediately, before the
    // supervisor drains queued events or a caller sends a failing request.
    let status = session.status();
    assert_eq!(status["phase"], "lost");
    assert_eq!(status["failure"], "BACKEND_LOST");
    assert_eq!(status["transportLoss"], "event_capacity");
    crate::schema::validate(&contract::schemas()["status"], &status).unwrap();

    let compact = session.compact_status(3);
    assert_eq!(compact["phase"], "lost");
    assert_eq!(compact["transportLoss"], "event_capacity");

    assert_eq!(
        session
            .submit(Uuid::new_v4(), Request::PageList {}, 5000)
            .unwrap_err()
            .code,
        "SESSION_NOT_READY"
    );

    // Worker-side observation drops the closed event stream so buffered events
    // cannot overwrite BACKEND_LOST with BACKEND_PROTOCOL, and tears down index.
    assert!(worker.observe_transport_loss().await);
    assert!(worker.events.is_none());
    assert!(worker.index.list(Kind::Page).is_empty());
    assert_eq!(session.status()["failure"], "BACKEND_LOST");
    assert_eq!(session.status()["transportLoss"], "event_capacity");
    worker.close(deadline()).await.unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn delayed_process_exit_refreshes_from_running_to_exit_code() {
    let (mut worker, mut peer, root, _ctx, _page) = investigation::owned_page().await;
    let (session, _ord, _exec, _resp, _ctrl) = execution_concurrency::client(&worker);
    let profile = Process::profile_path(root.path());
    std::fs::create_dir(&profile).unwrap();
    let (mut process, _pid) = Process::spawn_test_shell(profile, "sleep 0.15; exit 7");
    process.observe().await.unwrap();
    worker.process = Some(process);

    let transport = worker.connection.clone().unwrap();
    peer.close(None).await.unwrap();
    assert_eq!(
        tokio::time::timeout_at(deadline(), transport.lost())
            .await
            .unwrap(),
        crate::browser::cdp::Loss::Eof
    );
    assert!(worker.observe_transport_loss().await);
    assert_eq!(session.status()["processExit"], json!({"state": "running"}));
    assert!(worker.process_exit_pending());

    tokio::time::timeout(Duration::from_secs(2), async {
        while worker.process_exit_pending() {
            tokio::time::sleep(Duration::from_millis(20)).await;
            worker.refresh_process_exit();
        }
    })
    .await
    .unwrap();
    assert_eq!(
        session.status()["processExit"],
        json!({"state": "exited", "exitCode": 7})
    );
    crate::schema::validate(&contract::schemas()["status"], &session.status()).unwrap();
    worker.close(deadline()).await.unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn process_exit_is_reported_on_transport_eof_without_affecting_sibling_session() {
    for signaled in [false, true] {
        let (mut lost_worker, mut lost_peer, lost_root, _ctx1, _page1) =
            investigation::owned_page().await;
        let (lost_session, _ord1, _exec1, _resp1, _ctrl1) =
            execution_concurrency::client(&lost_worker);
        let (mut healthy_worker, mut healthy_peer, _healthy_root, _ctx2, page2) =
            investigation::owned_page().await;
        let (healthy_session, _ord2, mut healthy_execs, _resp2, _ctrl2) =
            execution_concurrency::client(&healthy_worker);

        let profile = Process::profile_path(lost_root.path());
        std::fs::create_dir(&profile).unwrap();
        let (mut process, pid) =
            Process::spawn_test_shell(profile, if signaled { "sleep 30" } else { "exit 42" });
        process.observe().await.unwrap();
        lost_worker.process = Some(process);

        if signaled {
            let pid = libc::pid_t::try_from(pid).unwrap();
            // SAFETY: Sends SIGKILL to this test's own unreaped direct child.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        }
        let transport = lost_worker.connection.clone().unwrap();
        lost_peer.close(None).await.unwrap();
        assert_eq!(
            tokio::time::timeout_at(deadline(), transport.lost())
                .await
                .unwrap(),
            crate::browser::cdp::Loss::Eof
        );
        assert!(lost_worker.observe_transport_loss().await);

        let lost_status = lost_session.status();
        assert_eq!(lost_status["phase"], "lost");
        assert_eq!(lost_status["failure"], "BACKEND_LOST");
        assert_eq!(lost_status["transportLoss"], "eof");
        if signaled {
            assert_eq!(
                lost_status["processExit"],
                json!({"state": "signaled", "signal": libc::SIGKILL, "signalName": "SIGKILL"})
            );
        } else {
            assert_eq!(
                lost_status["processExit"],
                json!({"state": "exited", "exitCode": 42})
            );
        }
        crate::schema::validate(&contract::schemas()["status"], &lost_status).unwrap();

        let compact = lost_session.compact_status(3);
        assert_eq!(compact["processExit"], lost_status["processExit"]);

        // Sibling session remains ready and serves commands cleanly.
        assert_eq!(healthy_session.status()["phase"], "ready");
        let eval = healthy_session
            .submit(Uuid::new_v4(), evaluate(page2, "7"), 5000)
            .unwrap();
        let cmd = healthy_execs.try_recv().unwrap();
        let run = tokio::spawn(async move {
            healthy_worker.perform(cmd).await;
            healthy_worker
        });
        let call = command(&mut healthy_peer, "Runtime.callFunctionOn").await;
        reply(
            &mut healthy_peer,
            &call,
            json!({"result": {"type": "object", "value": {"n": 7}}}),
        )
        .await;
        assert_eq!(
            successful(&healthy_session, eval).await["value"]["value"],
            7
        );
        let mut healthy_worker = run.await.unwrap();

        lost_worker.close(deadline()).await.unwrap();
        healthy_worker.close(deadline()).await.unwrap();
    }
}
