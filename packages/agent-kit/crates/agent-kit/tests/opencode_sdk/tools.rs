use super::*;
use canonic_agent_kit::opencode::sdk::tools::Reply;

async fn client(root: &Path, workspace: &str) -> Host {
    let entry = fixture("opencode-tools.mjs");
    let options = json!({"directory":root,"workspaceID":workspace});
    Host::open(
        node(root),
        &entry,
        Mode::EmbeddedWithOptions {
            plugins: &[],
            options: &options,
            transport: None,
        },
        3,
        limits(),
    )
    .await
    .expect("open isolated application tool host")
}

async fn invoke(host: &mut Host, key: &str) -> Ticket {
    let args = json!({"name":"lookup","key":key});
    host.start(
        Target::Native("session.invoke"),
        Input::Json(&args),
        &Headers::new(),
    )
    .await
    .expect("submit application tool call")
}

fn declaration() -> serde_json::Value {
    json!({
        "name":"lookup", "description":"Read an approved item",
        "input":{"type":"object","properties":{"key":{"type":"string"}},"required":["key"]}
    })
}

#[cfg(target_os = "macos")]
pub(super) async fn attach(host: &mut Host, project: &Path) {
    let mut tool = declaration();
    tool["options"] = json!({"codemode":false});
    host.attach_tools("application", project, None, &[tool])
        .await
        .expect("application tool registration");
}

#[cfg(target_os = "macos")]
pub(super) async fn respond(
    host: &mut Host,
    input: &serde_json::Value,
    session: &str,
    project: &Path,
) {
    let prompt = host
        .start(
            Target::Operation("session.prompt"),
            Input::Json(input),
            &Headers::new(),
        )
        .await
        .unwrap();
    let call = host.take_tool(5000).await.unwrap().expect("lookup request");
    let ctx = &call.context;
    assert!(ctx.directory == project.to_str().unwrap());
    assert!(ctx.workspace.is_none() && ctx.session == session);
    assert!(ctx.agent == "build" && ctx.name == "lookup");
    assert!(ctx.input == json!({"key":"one"}));
    assert!(host.tool_active(&call).await.unwrap());
    #[cfg(feature = "relay")]
    {
        use canonic_agent_kit::opencode::api::session::browse;
        let Output::Json(state) = offline_request(host, "session.active", Input::Omitted).await
        else {
            panic!("session activity")
        };
        let active = browse::active(state).unwrap();
        assert!(active.contains(session) && active.len() == 1);
    }
    let progress = json!({"title":"Reading example"});
    assert!(
        host.reply_tool(&call, Reply::Progress(&progress))
            .await
            .unwrap()
    );
    let output = json!({"content":"value from host"});
    assert!(
        host.reply_tool(&call, Reply::Complete(&output))
            .await
            .unwrap()
    );
    assert!(matches!(result(host, &prompt).await, Poll::Complete(_)));
}

#[test]
fn staged_calls_remain_bound_to_their_instance_and_cannot_be_replayed() {
    runtime().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut first = client(root, "a").await;
        let mut second = client(root, "b").await;
        let tools = [declaration()];
        for host in [&mut first, &mut second] {
            assert!(
                host.attach_tools("notes", root, Some("a"), &[declaration(), declaration()])
                    .await
                    .is_err()
            );
            host.attach_tools("notes", root, Some("a"), &tools)
                .await
                .unwrap();
            assert!(
                host.attach_tools("other", root, Some("a"), &tools)
                    .await
                    .is_err()
            );
        }
        let foreign = invoke(&mut second, "secret").await;
        assert!(result(&mut second, &foreign).await == Poll::Failed);
        assert!(second.take_tool(0).await.unwrap().is_none());
        let ticket = invoke(&mut first, "a").await;
        let call = first.take_tool(5000).await.unwrap().unwrap();
        assert!(first.take_tool(0).await.unwrap().is_none());
        let ctx = &call.context;
        assert_eq!(ctx.workspace.as_deref(), Some("a"));
        assert_eq!(ctx.directory, root.to_str().unwrap());
        assert_eq!(ctx.session, "ses_test");
        assert_eq!(ctx.agent, "build");
        assert_eq!(ctx.message, "msg_example");
        assert_eq!(ctx.call, "same");
        assert_eq!(ctx.name, "lookup");
        assert_eq!(ctx.input, json!({"key":"a"}));
        assert!(ctx.codemode);
        assert_eq!(ctx.automation.as_deref(), Some("automation"));
        assert!(second.reply_tool(&call, Reply::Reject).await.is_err());
        let progress = json!({"count":1});
        assert!(
            first
                .reply_tool(&call, Reply::Progress(&progress))
                .await
                .unwrap()
        );
        let reports = offline_call(&mut first, "session.reports", &json!({})).await;
        assert!(reports == Output::Json(json!([progress])));
        assert!(first.tool_active(&call).await.unwrap());
        let reply = json!({"content":"read"});
        assert!(
            first
                .reply_tool(&call, Reply::Complete(&reply))
                .await
                .unwrap()
        );
        assert!(result(&mut first, &ticket).await == Poll::Complete(Output::Json(reply)));
        let another = invoke(&mut first, "b").await;
        let other = first.take_tool(5000).await.unwrap().unwrap();
        assert!(!first.reply_tool(&call, Reply::Reject).await.unwrap());
        assert!(first.reply_tool(&other, Reply::Reject).await.unwrap());
        assert!(result(&mut first, &another).await == Poll::Failed);
        first.close().await.unwrap();
        second.close().await.unwrap();
    });
}

#[test]
fn sdk_stop_unload_and_ticket_cancellation_expire_the_original_tool() {
    runtime().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let mut host = client(dir.path(), "a").await;
        host.attach_tools("notes", dir.path(), Some("a"), &[declaration()])
            .await
            .unwrap();
        let ticket = invoke(&mut host, "a").await;
        let call = host.take_tool(5000).await.unwrap().unwrap();
        host.cancel(&ticket).await.unwrap();
        assert!(!host.tool_active(&call).await.unwrap());
        for action in ["session.stop", "session.unload"] {
            let ticket = invoke(&mut host, "b").await;
            let call = host.take_tool(5000).await.unwrap().unwrap();
            offline_call(&mut host, action, &json!({})).await;
            assert!(!host.tool_active(&call).await.unwrap());
            assert!(!host.reply_tool(&call, Reply::Reject).await.unwrap());
            assert!(result(&mut host, &ticket).await == Poll::Failed);
        }
        host.close().await.unwrap();
    });
}
