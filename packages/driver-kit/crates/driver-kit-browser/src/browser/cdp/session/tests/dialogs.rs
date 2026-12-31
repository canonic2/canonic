//! JavaScript dialogs wait for their answer and refuse work that would block behind them.
use super::investigation::owned_page;
use super::*;
use crate::browser::page::{Load, Navigation};

fn open_dialog(worker: &mut Worker, kind: &str) -> Reference {
    worker.apply(EventItem::Event(Event{method:"Page.javascriptDialogOpening".into(),session_id:Some("session-acme".into()),params:json!({"url":"https://example.com/acme","frameId":"frame-acme","message":"Leave with unsaved changes?","type":kind,"hasBrowserHandler":true})})).unwrap();
    *worker.interactions.dialogs.keys().next().unwrap()
}

async fn quiet(peer: &mut Peer) {
    assert!(
        tokio::time::timeout(Duration::from_millis(25), peer.next())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_unanswered_dialog_stays_pending_and_refuses_page_work_without_dispatch() {
    let (mut worker, mut peer, _root, _, page) = owned_page().await;
    let dialog = open_dialog(&mut worker, "beforeunload");
    worker.expire_callbacks().await;
    assert!(worker.interactions.dialogs.contains_key(&dialog));
    // Each page call refuses before dispatch, whether or not the scope is cached.
    let navigation = worker
        .navigate(
            Uuid::new_v4(),
            page,
            Navigation::Goto {
                url: "https://example.com/next".into(),
                wait_until: Load::Load,
            },
            deadline(),
        )
        .await
        .unwrap_err();
    assert_eq!(navigation.code, "DIALOG_PENDING");
    let partial = navigation.partial.unwrap();
    assert_eq!(partial["callback"], json!(dialog));
    assert_eq!(partial["nextAction"], "callback_resolve");
    assert_eq!(partial["dispatchCompleted"], false);
    let scope = worker
        .page_scope(Uuid::new_v4(), page, None, deadline())
        .await
        .err()
        .unwrap();
    assert_eq!(scope.code, "DIALOG_PENDING");
    quiet(&mut peer).await;
}

#[tokio::test]
async fn a_failed_answer_keeps_the_dialog_answerable_and_an_accepted_one_reports_the_choice() {
    let (mut worker, mut peer, _root, _, _page) = owned_page().await;
    let dialog = open_dialog(&mut worker, "prompt");
    let task = tokio::spawn(async move {
        let result = worker
            .resolve_callback(
                Uuid::new_v4(),
                dialog,
                contract::CallbackResponse::Dialog {
                    accept: false,
                    prompt_text: None,
                },
                deadline(),
            )
            .await;
        (worker, result)
    });
    let handle = command(&mut peer, "Page.handleJavaScriptDialog").await;
    send(&mut peer,json!({"id":handle["id"],"sessionId":"session-acme","error":{"code":-32000,"message":"Acme failure"}})).await;
    let (mut worker, result) = task.await.unwrap();
    assert_eq!(result.unwrap_err().code, "BROWSER_METHOD_FAILED");
    assert!(worker.interactions.dialogs.contains_key(&dialog));
    let task = tokio::spawn(async move {
        let result = worker
            .resolve_callback(
                Uuid::new_v4(),
                dialog,
                contract::CallbackResponse::Dialog {
                    accept: true,
                    prompt_text: Some("Acme answer".into()),
                },
                deadline(),
            )
            .await;
        (worker, result)
    });
    let handle = command(&mut peer, "Page.handleJavaScriptDialog").await;
    assert_eq!(
        handle["params"],
        json!({"accept":true,"promptText":"Acme answer"})
    );
    reply(&mut peer, &handle, json!({})).await;
    let (worker, result) = task.await.unwrap();
    let result = result.unwrap();
    assert_eq!(result["resolved"], true);
    assert_eq!(result["accept"], true);
    assert_eq!(result["promptText"], "Acme answer");
    assert!(worker.interactions.dialogs.is_empty());
}

#[tokio::test]
async fn a_dialog_in_one_page_leaves_calls_to_other_sessions_usable() {
    let (mut worker, mut peer, _root, _, _page) = owned_page().await;
    open_dialog(&mut worker, "confirm");
    let running = tokio::spawn(async move {
        let result = worker
            .call(
                Uuid::new_v4(),
                None,
                "Runtime.getHeapUsage",
                json!({}),
                deadline(),
            )
            .await;
        (worker, result)
    });
    let usage = command(&mut peer, "Runtime.getHeapUsage").await;
    reply(
        &mut peer,
        &usage,
        json!({"usedSize":1,"totalSize":2,"embedderHeapUsedSize":0,"backingStorageSize":0}),
    )
    .await;
    let (_worker, result) = running.await.unwrap();
    assert_eq!(result.unwrap()["usedSize"], 1);
}

#[tokio::test]
async fn a_click_the_dialog_holds_past_its_deadline_names_the_dialog_on_either_input_lane() {
    for cleanup in [false, true] {
        let (worker, mut peer, _root, _, _page) = owned_page().await;
        let mut worker = worker;
        // Chrome holds this click's reply until the dialog it opened is answered.
        let running = tokio::spawn(async move {
            let params = json!({"type":"mouseReleased","x":1,"y":1,"button":"left","clickCount":1});
            let until = Instant::now() + Duration::from_millis(300);
            let result = if cleanup {
                worker
                    .cleanup_call(
                        Some("session-acme"),
                        "Input.dispatchMouseEvent",
                        params,
                        until,
                    )
                    .await
            } else {
                worker
                    .call(
                        Uuid::new_v4(),
                        Some("session-acme"),
                        "Input.dispatchMouseEvent",
                        params,
                        until,
                    )
                    .await
            };
            (worker, result)
        });
        command(&mut peer, "Input.dispatchMouseEvent").await;
        send(&mut peer,json!({"method":"Page.javascriptDialogOpening","sessionId":"session-acme","params":{"url":"https://example.com/acme","frameId":"frame-acme","message":"Discard changes?","type":"confirm","hasBrowserHandler":true}})).await;
        let (worker, result) = running.await.unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.code, "DIALOG_PENDING", "cleanup lane: {cleanup}");
        let held = *worker.interactions.dialogs.keys().next().unwrap();
        let partial = error.partial.unwrap();
        assert_eq!(partial["callback"], json!(held));
        assert_eq!(partial["callerEffectsUnknown"], true);
        assert_eq!(partial["backendFailure"]["dispatch"], "possibly_dispatched");
    }
}
