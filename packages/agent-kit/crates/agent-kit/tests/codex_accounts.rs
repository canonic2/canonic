#![cfg(feature = "relay")]
#[path = "codex_accounts/goals.rs"]
mod goals;
#[path = "codex_accounts/history.rs"]
mod history;
#[cfg(feature = "codex-mcp")]
#[path = "codex_accounts/mcp.rs"]
mod mcp;
#[path = "codex_accounts/threads.rs"]
mod threads;
#[path = "codex_accounts/workspace.rs"]
mod workspace;

use canonic_agent_kit::{
    codex::accounts::{Brand, Challenge, Client, Event, Login, Method, Operation, Reply},
    relay,
};
use serde_json::{Value, json};

fn response(request: &Value, result: Value) -> Value {
    let mut frame = json!({"id":request["id"]});
    frame["result"] = result;
    frame
}

fn reply(client: &mut Client, request: &Value, result: Value) -> Reply {
    let Event::Reply { id, result, .. } = client.receive(response(request, result)).expect("reply")
    else {
        panic!("unhandled request");
    };
    assert_eq!(request["id"], id);
    result
}

fn completed(id: Option<&str>, success: bool) -> Value {
    json!({"method":"account/login/completed","params":{"loginId":id,"success":success,"error":"private"}})
}

fn device(id: &str) -> Value {
    json!({"type":"chatgptDeviceCode","loginId":id,
        "verificationUrl":"https://example.com/login","userCode":"ABCD-1234"})
}

#[test]
fn handshake_is_explicit_and_unrelated_messages_survive() {
    let mut client = Client::new().unwrap();
    let host = relay::Client {
        name: "editor",
        version: "12",
    };
    assert!(client.read(false).is_err());
    let request = client
        .initialize(
            &host,
            Some("Editor"),
            Some(json!({"experimentalApi":false})),
        )
        .unwrap();
    assert_eq!(
        request["params"],
        json!({"clientInfo":{"name":"editor","version":"12","title":"Editor"},
        "capabilities":{"experimentalApi":false}})
    );
    assert!(client.initialized().is_err());
    assert!(client.initialize(&host, None, None).is_err());
    assert!(
        matches!(reply(&mut client,&request,json!({"userAgent":"test"})), Reply::Server(data) if data["userAgent"] == "test")
    );
    assert!(client.limits().is_err());
    assert_eq!(
        client.initialized().unwrap(),
        json!({"method":"initialized"})
    );
    assert!(client.initialized().is_err());
    let status = client.read(false).unwrap();
    assert_eq!(status["params"], json!({"refreshToken":false}));
    let other = Client::attached().unwrap().read(false).unwrap();
    for frame in [
        response(&other, json!({})),
        json!({"method":"custom","params":{}}),
        json!({"id":status["id"],"method":"other","params":{}}),
    ] {
        assert!(
            matches!(client.receive(frame.clone()).unwrap(),Event::Other(original) if original == frame)
        );
    }
    let data = json!({"account":null,"requiresOpenaiAuth":false});
    let Reply::Account(account) = reply(&mut client, &status, data.clone()) else {
        panic!()
    };
    assert!(!account.requires_openai_auth());
    assert_eq!(account.kind(), None);
    assert!(client.receive(response(&status, data)).is_err());
}

#[test]
fn newer_reads_and_account_changes_supersede_older_results() {
    let mut client = Client::attached().unwrap();
    let old = client.read(false).unwrap();
    let fresh = client.read(true).unwrap();
    assert_eq!(fresh["params"]["refreshToken"], true);
    let data = json!({"account":{"type":"future","planType":"team_v2","email":null},"requiresOpenaiAuth":true,"userId":"user"});
    let Reply::Account(account) = reply(&mut client, &fresh, data.clone()) else {
        panic!()
    };
    assert!(account.requires_openai_auth());
    assert_eq!(account.kind(), Some("future"));
    assert_eq!(account.plan(), Some("team_v2"));
    assert_eq!(account.raw(), &data);
    assert!(matches!(reply(&mut client, &old, data), Reply::Stale));
    let pending = [
        client.limits().unwrap(),
        client.usage().unwrap(),
        client.read(false).unwrap(),
    ];
    let change = json!({"authMode":"future","planType":"new_plan","reason":"new_event"});
    assert!(
        matches!(client.receive(json!({"method":"account/updated","params":change})).unwrap(),Event::Updated(raw) if raw==change)
    );
    for request in pending {
        assert!(matches!(
            reply(&mut client, &request, json!({"old":"private"})),
            Reply::Stale
        ));
    }
}

#[test]
fn bucket_updates_supersede_only_limit_reads_and_preserve_extensions() {
    let mut client = Client::attached().unwrap();
    let usage = client.usage().unwrap();
    let first = client.limits().unwrap();
    let bucket = json!({"limitId":"model","primary":{"usedPercent":12.5,"resetsAt":null,"windowDurationMins":15},
        "secondary":null,"credits":{"balance":"12"}});
    let event = client
        .receive(json!({"method":"account/rateLimits/updated","params":{"rateLimits":bucket}}))
        .unwrap();
    let Event::Limits(changed) = event else {
        panic!()
    };
    assert!(changed.buckets().is_none());
    assert_eq!(changed.ordinary_usage_allowed(), None);
    assert_eq!(changed.current().limit_id.as_deref(), Some("model"));
    assert_eq!(
        changed.current().primary.unwrap().window_duration_mins,
        Some(15)
    );
    assert!(matches!(
        reply(&mut client, &first, json!({})),
        Reply::Stale
    ));
    let second = client.limits().unwrap();
    let data = json!({"rateLimits":{"primary":null},"rateLimitsByLimitId":{"model":bucket},
        "ordinaryUsageAllowed":false,"rateLimitResetCredits":{"future":true}});
    let Reply::Limits(all) = reply(&mut client, &second, data.clone()) else {
        panic!()
    };
    assert_eq!(all.ordinary_usage_allowed(), Some(false));
    assert_eq!(all.raw(), &data);
    assert_eq!(
        all.buckets().unwrap()["model"].primary,
        changed.current().primary
    );
    let daily = json!({"daily":[{"tokens":234}]});
    assert!(matches!(reply(&mut client,&usage,daily.clone()),Reply::Usage(raw) if raw==daily));
}

#[test]
fn browser_completion_is_bound_to_the_provider_id_even_during_cancel() {
    let mut client = Client::attached().unwrap();
    let start = client
        .login(Login::Browser {
            hosted: Some(Brand::ChatGpt),
        })
        .unwrap();
    assert_eq!(
        start["params"],
        json!({"type":"chatgpt","useHostedLoginSuccessPage":true,"appBrand":"chatgpt"})
    );
    assert!(client.cancel().is_err());
    assert!(client.login(Login::Device).is_err());
    let challenge = json!({"type":"chatgpt","loginId":"this","authUrl":"https://example.com"});
    assert!(matches!(reply(&mut client,&start,challenge),
        Reply::Challenge(Challenge::Browser {login_id,auth_url}) if login_id=="this" && auth_url=="https://example.com"));
    assert!(client.logout().is_err());
    assert!(matches!(
        client.receive(completed(None, true)).unwrap(),
        Event::Completed { login_id: None, .. }
    ));
    assert!(matches!(
        client.receive(completed(Some("other"), true)).unwrap(),
        Event::Unmatched
    ));
    let cancel = client.cancel().unwrap();
    assert_eq!(cancel["params"], json!({"loginId":"this"}));
    assert!(client.cancel().is_err());
    assert!(
        matches!(client.receive(completed(Some("this"),false)).unwrap(),Event::Completed{login_id:Some(id),success:false} if id=="this")
    );
    assert!(client.login(Login::Device).is_err());
    assert!(matches!(
        reply(&mut client, &cancel, json!({"status":"notFound"})),
        Reply::NotFound
    ));
    assert!(matches!(
        client.receive(completed(Some("this"), true)).unwrap(),
        Event::Unmatched
    ));
    let logout = client.logout().unwrap();
    assert_eq!(logout["method"], "account/logout");
    assert!(client.logout().is_err());
    let prior = client.read(false).unwrap();
    assert!(matches!(
        reply(&mut client, &logout, json!({})),
        Reply::LoggedOut
    ));
    assert!(matches!(
        reply(&mut client, &prior, json!({})),
        Reply::Stale
    ));
}

#[test]
fn device_completions_can_precede_the_challenge_but_never_match_another_id() {
    let mut client = Client::attached().unwrap();
    let start = client.login(Login::Device).unwrap();
    for id in ["other", "first"] {
        assert!(matches!(
            client.receive(completed(Some(id), true)).unwrap(),
            Event::Deferred
        ));
    }
    assert!(matches!(
        reply(&mut client, &start, device("first")),
        Reply::Completed { success: true }
    ));
    assert!(client.cancel().is_err());
    let next = client.login(Login::Device).unwrap();
    assert!(matches!(
        client.receive(completed(Some("first"), false)).unwrap(),
        Event::Deferred
    ));
    assert!(matches!(reply(&mut client,&next,device("second")),
        Reply::Challenge(Challenge::Device{user_code,login_id,..}) if user_code=="ABCD-1234" && login_id=="second"));
    let cancel = client.cancel().unwrap();
    assert!(matches!(
        reply(&mut client, &cancel, json!({"status":"canceled"})),
        Reply::Canceled
    ));
    assert!(matches!(
        client.receive(completed(Some("second"), false)).unwrap(),
        Event::Unmatched
    ));
}

#[test]
fn credential_failures_expose_only_the_code_and_release_the_login_slot() {
    let mut client = Client::attached().unwrap();
    assert!(client.login(Login::ApiKey(" ")).is_err());
    let key = client.login(Login::ApiKey("fixture")).unwrap();
    assert_eq!(key["params"], json!({"type":"apiKey","apiKey":"fixture"}));
    let failure =
        json!({"id":key["id"],"error":{"code":-1,"message":"sensitive","data":"sensitive"}});
    assert!(matches!(
        client.receive(failure).unwrap(),
        Event::Reply {
            operation: Operation::Start(Method::ApiKey),
            result: Reply::Failed { code: Some(-1) },
            ..
        }
    ));
    let retry = client.login(Login::ApiKey("second")).unwrap();
    assert!(matches!(
        reply(&mut client, &retry, json!({"type":"apiKey"})),
        Reply::Submitted
    ));
    assert!(matches!(
        client.receive(completed(None, true)).unwrap(),
        Event::Completed {
            login_id: None,
            success: true
        }
    ));
}

#[test]
fn bounds_and_invalid_shapes_fail_closed() {
    for data in [
        json!({"rateLimits":[]}),
        json!({"rateLimits":{},"rateLimitsByLimitId":{"model":[]}}),
        json!({"rateLimits":{"primary":{"usedPercent":"high"}}}),
    ] {
        let mut client = Client::attached().unwrap();
        let limits = client.limits().unwrap();
        assert!(client.receive(response(&limits, data)).is_err());
    }
    let mut client = Client::attached().unwrap();
    for _ in 0..32 {
        client.read(false).unwrap();
    }
    assert!(client.usage().is_err());
    let mut client = Client::attached().unwrap();
    assert!(
        client
            .login(Login::ApiKey(&"x".repeat(relay::FRAME_BYTES)))
            .is_err()
    );
    let start = client.login(Login::Device).unwrap();
    assert!(
        client
            .receive(response(&start, json!({"type":"apiKey"})))
            .is_err()
    );
    for malformed in [
        json!({"type":"chatgptDeviceCode","loginId":"x"}),
        device(" "),
        device(&"x".repeat(257)),
    ] {
        let mut client = Client::attached().unwrap();
        let start = client.login(Login::Device).unwrap();
        assert!(client.receive(response(&start, malformed)).is_err());
    }
    let mut client = Client::attached().unwrap();
    client.login(Login::Device).unwrap();
    for index in 0..8 {
        client
            .receive(completed(Some(&index.to_string()), true))
            .unwrap();
    }
    assert!(client.receive(completed(Some("overflow"), true)).is_err());
    let mut client = Client::attached().unwrap();
    let request = client.read(false).unwrap();
    assert!(
        client
            .receive(response(&request, json!({"account":null})))
            .is_err()
    );
}
