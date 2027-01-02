#[cfg(feature = "drivers")]
#[test]
fn structured_arguments_are_surface_specific_and_literal() {
    use canonic_workflow_kit_runner::drivers::{Command, Surface};
    use serde_json::json;
    let args = json!({"element":{"role":"button","name":"/Save/","nth":1}});
    let Command::Click { element } = Surface::Device.decode("tap", args.clone()).expect("tap")
    else {
        panic!()
    };
    let element = element.element().expect("selector");
    assert!(element.mobile().is_ok());
    assert_eq!(element.nth(), Some(1));
    assert!(Surface::Browser.decode("tap", args).is_err());
    assert!(Surface::Device.decode("click", json!({})).is_err());
    assert!(
        Surface::Browser
            .decode("open", json!({"url":"about:blank","target":"scope-other"}))
            .is_err()
    );
    assert!(
        Surface::Device
            .decode("open", json!({"url":"about:blank"}))
            .is_err()
    );
    assert!(
        Surface::Browser
            .decode("reload", json!({"extra":true}))
            .is_err()
    );
}

#[cfg(feature = "drivers")]
#[test]
fn terminal_preflight_matches_the_wire_operations() {
    use canonic_workflow_kit_engine::Driver;
    use canonic_workflow_kit_runner::drivers::{supports, terminal_command};
    use serde_json::json;
    for &op in canonic_workflow_kit_runner::drivers::TERMINAL_OPERATIONS {
        let args = match op {
            "open" => json!({"argv":["acme"]}),
            "type" | "paste" | "click" | "expect" => json!({"text":"tea"}),
            "press" => json!({"keys":["Enter"]}),
            "resize" => json!({"cols":80,"rows":24}),
            "wait_exit" => json!({"code":0}),
            "screenshot" => json!({"name":"picked"}),
            _ => json!({}),
        };
        assert!(terminal_command(op, args, |_| true).is_ok(), "{op}");
    }
    assert!(!supports(Driver::Terminal, "reload"));
}
#[cfg(feature = "drivers")]
#[test]
fn terminal_arguments_obey_size_and_host_naming_limits() {
    use canonic_workflow_kit_runner::drivers::terminal_command;
    use serde_json::json;
    assert!(terminal_command("resize", json!({"rows":0,"cols":80}), |_| true).is_err());
    assert!(terminal_command("screenshot", json!({"name":"invalid"}), |_| false).is_err());
}

#[cfg(feature = "connections")]
#[test]
fn remote_exchanges_keep_structured_outputs_and_hide_diagnostics() {
    use canonic_workflow_kit_engine::{Completion, FailureKind};
    use canonic_workflow_kit_runner::connections::exchange;
    use serde_json::json;
    let result = exchange(
        json!({"ok":true, "method":"tools/call", "result":{"structuredContent":{"n":42}}}),
    );
    assert!(matches!(result, Completion::Success(v) if v == json!({"n":42})));
    let failure = exchange(json!({"ok":false,"errorClass":"transport","error":"private"}));
    assert!(
        matches!(failure, Completion::Failure(FailureKind::Unknown, msg) if !msg.contains("private"))
    );
}

#[cfg(feature = "connections")]
#[tokio::test]
async fn expired_and_unbound_requests_do_not_contact_a_service() {
    use canonic_connection_kit::{Connections, store::Memory};
    use canonic_workflow_kit_engine::{Completion, FailureKind};
    use canonic_workflow_kit_runner::connections::{http, mcp};
    use std::{sync::Arc, time::Duration};
    use tokio::time::Instant;
    let accounts = Arc::new(Connections::new(Arc::new(Memory::default())));
    let (_sender, cancel) = tokio::sync::watch::channel(false);
    let expired = http(
        accounts.clone(),
        "billing".into(),
        "POST",
        None,
        Instant::now(),
        cancel.clone(),
    )
    .await;
    assert!(matches!(
        expired,
        Completion::Failure(FailureKind::Transient, _)
    ));
    let later = Instant::now() + Duration::from_secs(10);
    let denied = http(
        accounts.clone(),
        "billing".into(),
        "POST",
        None,
        later,
        cancel,
    )
    .await;
    assert!(matches!(
        denied,
        Completion::Failure(FailureKind::Denied, _)
    ));
    let tool = mcp(&accounts, "billing", "list", serde_json::json!({}), later).await;
    assert!(matches!(tool, Completion::Failure(FailureKind::Denied, _)));
}

#[cfg(feature = "connections")]
#[tokio::test]
async fn cancellation_during_authorization_prevents_a_post() {
    use canonic_connection_kit::{
        Access, Account, Authentication, Connections, Method,
        store::{CredentialStore, Secret, StoreError},
    };
    use canonic_workflow_kit_engine::{Completion, FailureKind};
    use canonic_workflow_kit_runner::connections::http;
    use std::{net::TcpListener, sync::Arc, time::Duration};
    use tokio::{sync::watch, time::Instant};

    struct CancelOnRead(watch::Sender<bool>);
    impl CredentialStore for CancelOnRead {
        fn read(&self, _: &str) -> Result<Option<Secret>, StoreError> {
            self.0.send_replace(true);
            Ok(Some(Secret {
                access_token: "acme-test-key".into(),
                refresh_token: None,
                client_secret: None,
            }))
        }
        fn write(&self, _: &str, _: &Secret) -> Result<(), StoreError> {
            unreachable!()
        }
        fn delete(&self, _: &str) -> Result<(), StoreError> {
            unreachable!()
        }
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback");
    listener.set_nonblocking(true).expect("nonblocking");
    let endpoint = format!("http://{}/submit", listener.local_addr().expect("address"));
    let account = Account::new("acme", "test", &endpoint, Authentication::Bearer).expect("account");
    let (cancel, receiver) = watch::channel(false);
    let mut accounts = Connections::new(Arc::new(CancelOnRead(cancel.clone())));
    accounts
        .bind("billing", account, Access::Http([Method::Post].into()))
        .expect("binding");
    let reply = http(
        Arc::new(accounts),
        "billing".into(),
        "POST",
        None,
        Instant::now() + Duration::from_secs(5),
        receiver,
    )
    .await;
    assert!(*cancel.borrow());
    assert!(matches!(
        reply,
        Completion::Failure(FailureKind::Transient, _)
    ));
    assert_eq!(
        listener.accept().expect_err("no connection").kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[cfg(all(feature = "agents", unix))]
#[tokio::test]
async fn restricted_agent_receives_only_the_prompt_and_uses_a_fresh_session() {
    use canonic_agent_kit_sessions::{ClaudeCode, Connection};
    use canonic_workflow_kit_engine::{Completion, FailureKind};
    use canonic_workflow_kit_runner::agents::Question;
    use std::{fs, os::unix::fs::PermissionsExt, sync::Arc, time::Duration};
    use tokio::{sync::watch, time::Instant};

    let temp = tempfile::tempdir().expect("private fixture");
    let binary = temp.path().join("acme");
    fs::write(
        &binary,
        r#"#!/bin/sh
set -eu
while [ "$#" -gt 0 ]; do
    case "$1" in
        --tools) [ -z "$2" ] && empty=yes ;;
        --no-session-persistence) transient=yes ;;
        --system-prompt-file) [ "$(cat "$2")" = "Only answer" ] ;;
    esac
    shift
done
[ "$empty" = yes ] && [ "$transient" = yes ] || exit 2
read -r question
case "$question" in *"A question"*) ;; *) exit 3 ;; esac
printf '{"type":"result","subtype":"success","is_error":false,"result":"%s"}\n' "$$"
cat >/dev/null
"#,
    )
    .expect("fake agent");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).expect("executable");
    let cli = ClaudeCode::new(Connection::Bedrock, &binary).expect("test binding");
    let (stop, cancelled) = watch::channel(false);
    let cli = Arc::new(cli);
    let agent = canonic_workflow_kit_engine::agent::parse_agent("Only answer").expect("agent");
    let question = || {
        Question::new(
            cli.clone(),
            None,
            canonic_workflow_kit_engine::agent::Exchange::new(
                &agent,
                "A question",
                &serde_json::json!({}),
                None,
            ),
        )
    };
    let end = Instant::now() + Duration::from_secs(10);
    let Completion::Success(a) = question().answer(end, cancelled.clone()).await else {
        panic!("first answer")
    };
    let Completion::Success(b) = question().answer(end, cancelled.clone()).await else {
        panic!("second answer")
    };
    assert_ne!(a, b);
    stop.send_replace(true);
    assert!(matches!(
        question().answer(end, cancelled).await,
        Completion::Failure(FailureKind::Cancelled, _)
    ));
}
