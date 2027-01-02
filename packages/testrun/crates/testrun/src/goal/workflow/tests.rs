//! Exercise the public suite entry point with the same document a standalone
//! workflow host uses. No external accounts, browsers or devices.
use crate::suite::{Request, run};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portable_scripts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("goals")).unwrap();
    let python = if cfg!(windows) { "python" } else { "python3" };
    std::fs::write(
        root.join("testrun.yml"),
        format!(
            r#"version: 2
projects:
  acme:
    kind: cli
    root: .
    cli:
      binaries:
        node: {{ path: node, path_lookup: true }}
        python3: {{ path: {python}, path_lookup: true }}
"#
        ),
    )
    .unwrap();
    let example =
        include_str!("../../../../../../workflow-kit/crates/workflow-kit/examples/portable.yml");
    std::fs::write(root.join("goals/labels.yml"), example).unwrap();
    let report = run(Request {
        root,
        keep_failed: false,
        ..Request::default()
    })
    .await
    .unwrap();
    assert_eq!(report["counts"]["passed"], 1, "{report:#}");
    assert_eq!(report["goals"][0]["goal"], "goals/labels.yml");
}

use super::Inputs;

#[test]
fn imports_share_project_root_and_preflight_even_when_unused() {
    let project = tempfile::tempdir().expect("project");
    let root = project.path();
    let file = root.join("child.yml");
    let source = "version: 1\nimports: {child: child.yml}\nsteps: [{id: done, set: true}]";
    std::fs::write(&file, "steps: [{id: check, set: true}]").expect("definition");
    let load = || super::load(root, source.to_owned(), &Inputs::fixed(&[], &[]));
    assert!(load().is_ok());
    std::fs::write(file, "steps: [{id: check, desktop: press}]").expect("definition");
    assert!(load().is_err());
}

#[cfg(unix)]
#[test]
fn project_symlinks_must_stay_under_the_approved_root() {
    let project = tempfile::tempdir().expect("project");
    let root = project.path().join("app");
    std::fs::create_dir(&root).expect("root");
    std::fs::write(root.join("in"), "ok").expect("inside");
    std::fs::write(project.path().join("out"), "no").expect("outside");
    std::os::unix::fs::symlink("in", root.join("local")).expect("alias");
    std::os::unix::fs::symlink("../out", root.join("external")).expect("alias");
    assert_eq!(super::project_file(&root, "local").as_deref(), Some("ok"));
    assert!(super::project_file(&root, "external").is_none());
}
use crate::goal::run::{GoalResult, Options, Status};
use crate::program::config::CliProject;
use serde_json::{Value, json};
use std::sync::Arc;

#[cfg(unix)]
#[tokio::test]
async fn shared_connection_requires_an_exact_grant_and_defers_reads_until_execution() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let root = home.join("project");
    fs::create_dir(&root).unwrap();
    let tool = home.join("op");
    fs::write(
        &tool,
        r#"#!/bin/sh
set -eu
[ "$*" = "read --no-newline --account work op://team/service/api" ]
touch "$HOME/read"
printf synthetic-bearer
"#,
    )
    .unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    let file = root.join("testrun.credentials.yml");
    let link = "connections:\n  billing: {kind: 1password, reference: 'op://team/service/api'}\n";
    fs::write(&file, link).unwrap();
    let source = "version: 1\nconnections: [billing]\nsteps:\n  - id: invoice\n    http: GET\n    connection: billing\n";
    let grant = json!({"endpoint":"https://example.com/invoice","authentication":"bearer","access":{"http":["GET"]},"grant":{
        "alias":"billing","project":root,"home":home,"provider":{"kind":"1password-cli","executable":tool,"account":"work","reference":"op://team/service/api"}
    }});
    let load = |value: &Value| {
        super::load(
            &root,
            source.into(),
            &Inputs::fixed(&[], &[("TESTRUN_CONNECTION_BILLING", &value.to_string())]),
        )
    };
    for key in ["project", "home", "alias"] {
        let mut changed = grant.clone();
        changed["grant"][key] = match key {
            "home" => json!(root),
            "project" => json!(home),
            _ => json!("different"),
        };
        assert!(load(&changed).is_err());
    }
    let mut mixed = grant.clone();
    mixed["token"] = json!("inline");
    assert!(load(&mixed).is_err());
    fs::write(&file, link.replace("service/api", "service/other")).unwrap();
    assert!(load(&grant).is_err());
    fs::write(&file, link).unwrap();
    let mut loaded = load(&grant).unwrap();
    assert!(!home.join("read").exists());
    loaded
        .grants
        .resolve(&mut loaded.mask, Instant::now() + Duration::from_secs(5))
        .await
        .unwrap();
    assert!(home.join("read").exists());
    assert_eq!(
        loaded.mask.apply("Bearer synthetic-bearer"),
        "Bearer [SECRET]"
    );
    assert!(!format!("{:?}", loaded.mask).contains("synthetic-bearer"));
}

async fn goal(source: &str, env: &[(&str, &str)]) -> GoalResult {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("sample.yaml");
    std::fs::write(&path, source).unwrap();
    let options = Options {
        signing_root: root.clone(),
        signing_config: None,
        update_snapshots: false,
        keep_failed: false,
        binaries: crate::program::binary::Binaries::default(),
        timeout: crate::goal::run::GOAL_TIMEOUT,
        build: true,
        services: crate::fixture::service::Pool::default(),
        inputs: Arc::new(Inputs::fixed(&[], env)),
    };
    crate::goal::run::run(&CliProject::unconfigured(root), &path, &options).await
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn regression_failed_branch_preserves_the_cancelled_programs_output() {
    let result = goal(
        r#"version: 1
steps:
  - id: batch
    parallel:
      - - id: slow
          run:
            - /bin/sh
            - -c
            - |
              printf 'sibling-%s\n' ready
              touch started
              sleep 30
      - - id: fails
          run:
            - /bin/sh
            - -c
            - |
              while [ ! -f started ]; do sleep 0.05; done
              echo primary-failure
              exit 3
"#,
        &[],
    )
    .await;
    assert_eq!(result.status, Status::Failed, "{result:#?}");
    assert!(
        result.failure.as_ref().unwrap().message.contains("fails"),
        "{result:#?}"
    );
    assert!(
        result
            .evidence
            .as_ref()
            .unwrap()
            .transcript
            .contains("sibling-ready"),
        "{result:#?}"
    );
    assert_eq!(
        result
            .failure
            .as_ref()
            .unwrap()
            .output
            .as_deref()
            .map(str::trim),
        Some("primary-failure")
    );
    assert!(result.duration_ms < 15_000, "{result:#?}");
}

#[test]
fn regression_static_driver_arguments_are_checked_before_the_first_effect() {
    let dir = tempfile::tempdir().unwrap();
    for fields in [
        "browser: open, with: {}",
        "device: open, with: {target: simulator:demo}",
        "terminal: open, with: {argv: []}",
        "browser: click, with: {element: {role: button, nth: 0}}",
        "device: tap, with: {element: {role: button, frame: frame}}",
        "browser: open, with: {engine: '${{ inputs.engine }}'}",
        "browser: fill, with: {element: {role: unknown}, value: '${{ inputs.name }}'}",
    ] {
        let source = format!(
            "version: 1\ninputs: {{engine: {{type: string, default: chrome}}, name: {{type: string, default: Ada}}}}\nsteps:\n  - {{id: must_not_run, run: [send]}}\n  - id: conditional\n    if: false\n    then:\n      - {{id: invalid, {fields}}}\n"
        );
        let failure = super::load(dir.path(), source, &Inputs::fixed(&[], &[])).expect_err(fields);
        assert_eq!(failure.line, 8, "{fields}: {failure:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn named_api_operations_use_only_the_selected_test_grant() {
    use axum::{Json, Router, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/query",
        post(|Json(body): Json<Value>| async move { Json(body) }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let binding=json!({"endpoint":format!("http://{address}/query"),"authentication":"anonymous","access":{"api":{"list":{"kind":"graphql","document":"query List { viewer { login } }"}}}}).to_string();
    let source = r"version: 1
connections: [repo]
steps:
  - id: query
    graphql: repo.list
    with: {page: 4}
  - id: check
    assert: steps.query.result.body.variables.page == 4 && starts_with(steps.query.result.body.query, 'query List')
";
    let env = [("TESTRUN_CONNECTION_REPO", binding.as_str())];
    let result = goal(source, &env).await;
    assert_eq!(result.status, Status::Passed, "{result:#?}");
    let denied = goal(&source.replace("graphql:", "json_rpc:"), &env).await;
    assert_eq!(denied.status, Status::Failed);
    server.abort();
}

#[test]
fn regression_dynamic_selectors_stay_unresolved_during_admission() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"version: 1
inputs:
  names: {type: array, default: [Ada]}
steps:
  - id: selector
    set: {role: button, name: Ada}
  - id: fields
    set: {element: '${{ steps.selector.result }}'}
  - id: target
    browser: click
    with: ${{ steps.fields.result }}
  - id: match
    browser: expect
    with:
      element:
        role: button
        name: 'User ${{ inputs.names[0] }}'
        within:
          - ${{ steps.selector.result }}
"#;
    let loaded = super::load(dir.path(), source.to_owned(), &Inputs::fixed(&[], &[])).unwrap();
    let mut run = loaded.start().unwrap();
    let canonic_workflow_kit::Event::Dispatch(request) = run.poll(0).unwrap() else {
        panic!()
    };
    let canonic_workflow_kit::Action::Drive { arguments, .. } = request.action else {
        panic!()
    };
    assert_eq!(arguments["element"]["name"], "Ada");
    run.complete(
        request.ticket,
        1,
        canonic_workflow_kit::Completion::Success(Value::Null),
    )
    .unwrap();
    let canonic_workflow_kit::Event::Dispatch(request) = run.poll(1).unwrap() else {
        panic!()
    };
    let canonic_workflow_kit::Action::Drive { arguments, .. } = request.action else {
        panic!()
    };
    assert_eq!(arguments["element"]["name"], "User Ada");
    assert_eq!(arguments["element"]["within"][0]["role"], "button");
}

#[tokio::test]
async fn named_connections_are_checked_even_in_untaken_branches() {
    let source = r#"version: 1
connections: [billing]
steps:
  - id: earlier
    run: [should-never-run]
  - id: later
    if: false
    then:
      - id: write
        http: POST
        connection: billing
"#;
    let binding = r#"{"endpoint":"https://example.com/invoices","access":{"http":["GET"]},"authentication":"bearer","token":"acme-account-key"}"#;
    let denied = goal(source, &[("TESTRUN_CONNECTION_BILLING", binding)]).await;
    let failure = denied.failure.as_ref().unwrap();
    assert_eq!(failure.line, 9);
    assert!(failure.message.contains("does not allow"), "{failure:#?}");
    assert!(denied.evidence.is_none());
    let missing = goal(source, &[]).await;
    assert!(
        missing
            .failure
            .unwrap()
            .message
            .contains("TESTRUN_CONNECTION_BILLING")
    );
    let bad = goal(
        source,
        &[("TESTRUN_CONNECTION_BILLING", "acme-account-key")],
    )
    .await;
    assert!(!json!(bad).to_string().contains("acme-account-key"));
}

#[tokio::test]
async fn review_continues_and_approval_stops_a_mixed_suite() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("goals")).unwrap();
    std::fs::write(
        root.join("goals/doc.yml"),
        "version: 1\nsteps: [{id: manual, review: 'Is the manual clear?'}]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("goals/sample.yaml"),
        r#"version: 1
name: Packing
tags: [review]
inputs:
  count: {type: integer}
steps:
  - id: check
    assert: inputs.count == 3
  - id: ask
    review: 'Check ${{ inputs.count }} items'
  - id: permit
    approve: Dispatch the order?
  - id: forbidden
    assert: false
"#,
    )
    .unwrap();
    let request = |tags| Request {
        root: root.clone(),
        keep_failed: false,
        args: [("count".into(), "3".into())].into(),
        tags,
        ..Request::default()
    };
    let report = run(request(vec!["review".into()])).await.unwrap();
    assert_eq!(report["counts"]["review"], 1, "{report:#}");
    assert_eq!(report["goals"][0]["reviews"][0]["text"], "Check 3 items");
    assert_eq!(
        report["goals"][0]["reviews"][1]["text"],
        "Dispatch the order?"
    );
    assert_eq!(report["goals"][0]["reviews"][1]["line"], 11);
    let all = run(request(Vec::new())).await.unwrap();
    assert_eq!(all["counts"]["review"], 2, "{all:#}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn step_environment_is_scoped_and_redacted_from_evidence() {
    let result = goal(
        r#"version: 1
secrets: [test_key]
steps:
  - id: first
    run: [/bin/sh, -c, 'printf %s "$ACCOUNT"']
    secret_env: {ACCOUNT: test_key}
  - id: show
    review: ${{ steps.first.result.stdout }}
  - id: second
    run: [/bin/sh, -c, 'test -z "$ACCOUNT"']
  - id: fail
    assert: false
"#,
        &[("TESTRUN_SECRET_TEST_KEY", "acme-secret-value")],
    )
    .await;
    assert_eq!(result.status, Status::Failed);
    assert_eq!(result.failure.as_ref().unwrap().line, 11);
    assert_eq!(result.reviews[0].text, "[SECRET]");
    assert!(!json!(result).to_string().contains("acme-secret-value"));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_programs_and_files_share_the_isolated_root() {
    let result = goal(
        r#"version: 1
steps:
  - id: prepare
    file: orders/item.txt
    contents: tea
  - id: batch
    parallel:
      - - id: first
          run: [/bin/cat, orders/item.txt]
      - - id: second
          shell: |
            printf '%s' "$ITEM"
          interpreter: /bin/sh
          env: {ITEM: '${WORK}'}
  - id: check
    assert: steps.batch.result[0].stdout == 'tea' && steps.batch.result[1] == '${WORK}'
  - id: allowed
    run: [/bin/sh, -c, 'exit 3']
    expect_exit: 3
  - id: optional
    run: [/bin/sh, -c, 'exit 4']
    on_error: continue
  - id: handled
    assert: '!steps.optional.ok && steps.allowed.result.code == 3'
"#,
        &[],
    )
    .await;
    assert_eq!(result.status, Status::Passed, "{result:#?}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_earlier_step_cannot_redirect_host_file_writes() {
    let result = goal(
        r#"version: 1
steps:
  - id: link
    run: [/bin/sh, -c, 'mkdir real && ln -s real link']
  - id: create
    file: link/item.txt
    contents: tea
"#,
        &[],
    )
    .await;
    assert_eq!(result.status, Status::Failed);
    assert!(
        result
            .failure
            .as_ref()
            .unwrap()
            .message
            .contains("new file"),
        "{result:#?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn http_and_mcp_are_bound_to_distinct_named_test_accounts() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::{get, post},
    };
    async fn inventory(headers: HeaderMap) -> axum::response::Response {
        if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("acme-test-key") {
            return StatusCode::FORBIDDEN.into_response();
        }
        Json(json!({"amount":4})).into_response()
    }
    async fn transport(headers: HeaderMap, body: String) -> axum::response::Response {
        if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer acme-mcp-key")
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        let request: Value = serde_json::from_str(&body).unwrap();
        let Some(id) = request.get("id") else {
            return StatusCode::ACCEPTED.into_response();
        };
        let result = match request["method"].as_str().unwrap() {
            "initialize" => json!({"protocolVersion":crate::program::mcp::LEGACY_PROTOCOL,
                "serverInfo":{"name":"acme","version":"1"},"capabilities":{"tools":{}}}),
            "tools/list" => json!({"tools":[{"name":"quote","inputSchema":{"type":"object"}}]}),
            "tools/call"
                if request["params"]["name"] == "quote"
                    && request["params"]["arguments"]["echo"] == true =>
            {
                json!({"structuredContent":{"items":[{"token":"acme-mcp-key"}]},"content":[]})
            }
            "tools/call"
                if request["params"]["name"] == "quote"
                    && request["params"]["arguments"]["amount"] == 4 =>
            {
                json!({"structuredContent":{"price":12},"content":[]})
            }
            _ => return StatusCode::BAD_REQUEST.into_response(),
        };
        Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/stock", get(inventory))
        .route("/mcp", post(transport));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let stock = json!({"endpoint":format!("http://{address}/stock"),"authentication":"api_key",
        "token":"acme-test-key","access":{"http":["GET"]}})
    .to_string();
    let mcp = json!({"endpoint":format!("http://{address}/mcp"),"authentication":"bearer",
        "token":"acme-mcp-key","access":{"mcp":["quote"]}})
    .to_string();
    let result = goal(
        r#"version: 1
connections: [stock, rates]
steps:
  - id: inventory
    http: GET
    connection: stock
  - id: price
    mcp: rates.quote
    with:
      amount: ${{ steps.inventory.result.body.amount }}
  - id: check
    assert: steps.inventory.result.status == 200 && steps.price.result.price == 12
"#,
        &[
            ("TESTRUN_CONNECTION_STOCK", &stock),
            ("TESTRUN_CONNECTION_RATES", &mcp),
        ],
    )
    .await;
    let echoed = goal(
        r#"version: 1
connections: [rates]
steps:
  - id: quote
    mcp: rates.quote
    with: {echo: true}
    on_error: continue
  - id: never
    review: The response was released
"#,
        &[("TESTRUN_CONNECTION_RATES", &mcp)],
    )
    .await;
    server.abort();
    assert_eq!(echoed.status, Status::Failed, "{echoed:#?}");
    assert!(echoed.reviews.is_empty());
    assert!(!json!(echoed).to_string().contains("acme-mcp-key"));
    assert_eq!(result.status, Status::Passed, "{result:#?}");
    let evidence = json!(result).to_string();
    assert!(!evidence.contains("acme-mcp-key") && !evidence.contains("acme-test-key"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_retries_only_pre_call_transport_failures() {
    use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (stage, expected, starts, calls) in [
        ("offline", Status::Passed, 2, 1),
        ("auth", Status::Failed, 1, 0),
        ("lost", Status::Failed, 1, 1),
    ] {
        let handshakes = Arc::new(AtomicUsize::new(0));
        let tools = Arc::new(AtomicUsize::new(0));
        let counters = (handshakes.clone(), tools.clone());
        let app = Router::new().route(
            "/mcp",
            post(move |Json(request): Json<Value>| {
                let (handshakes, tools) = counters.clone();
                async move {
                    let Some(id) = request.get("id") else {
                        return StatusCode::ACCEPTED.into_response();
                    };
                    let result = match request["method"].as_str().unwrap() {
                        "initialize" => {
                            let n = handshakes.fetch_add(1, Ordering::SeqCst);
                            if stage == "offline" && n == 0 {
                                return StatusCode::SERVICE_UNAVAILABLE.into_response();
                            }
                            if stage == "auth" {
                                return StatusCode::FORBIDDEN.into_response();
                            }
                            json!({"protocolVersion":crate::program::mcp::LEGACY_PROTOCOL,
                        "serverInfo":{"name":"acme","version":"1"},"capabilities":{"tools":{}}})
                        }
                        "tools/call" => {
                            tools.fetch_add(1, Ordering::SeqCst);
                            if stage == "lost" {
                                return StatusCode::SERVICE_UNAVAILABLE.into_response();
                            }
                            json!({"structuredContent":{"sent":true},"content":[]})
                        }
                        "tools/list" => {
                            json!({"tools":[{"name":"send","inputSchema":{"type":"object"}}]})
                        }
                        _ => return StatusCode::BAD_REQUEST.into_response(),
                    };
                    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let connection=json!({"endpoint":format!("http://{address}/mcp"),"authentication":"anonymous","access":{"mcp":["send"]}}).to_string();
        let result = goal(
            r#"version: 1
connections: [mail]
steps:
  - id: send
    mcp: mail.send
    retry: {attempts: 2}
    on_error: continue
"#,
            &[("TESTRUN_CONNECTION_MAIL", &connection)],
        )
        .await;
        server.abort();
        assert_eq!(result.status, expected, "{stage}: {result:#?}");
        assert_eq!(handshakes.load(Ordering::SeqCst), starts, "{stage}");
        assert_eq!(tools.load(Ordering::SeqCst), calls, "{stage}");
    }
}

/// A test agent that runs `script` in place of Claude Code.
#[cfg(unix)]
fn test_agent(script: &str) -> (tempfile::TempDir, String) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("agent");
    std::fs::write(&executable, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let binding = json!({"harness":"claude","executable":executable,"connection":"bedrock"});
    (dir, binding.to_string())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_answer_is_corrected_once_in_the_same_conversation() {
    let source = r#"version: 1
permissions: [agent]
steps:
  - id: sort
    agent: {instructions: You pack orders.}
    prompt: Choose a truck.
    with: {item: milk}
    output: {type: object, required: [truck], properties: {truck: {enum: [cold, dry]}}}
  - id: check
    assert: steps.sort.result.truck == 'cold'
"#;
    let corrected = r#"
case "$*" in *--safe-mode*--restricted*) ;; *) exit 1 ;; esac
read -r question
case "$question" in *"Choose a truck."*milk*) ;; *) exit 2 ;; esac
echo '{"type":"result","subtype":"success","is_error":false,"result":"{\"truck\":\"hidden-answer\"}"}'
read -r correction
case "$correction" in *"result.truck"*) ;; *) exit 3 ;; esac
"#;
    let reply = |truck: &str| {
        json!({"type":"result","subtype":"success","is_error":false,
            "result":json!({"truck":truck}).to_string()})
    };
    let (_dir, binding) = test_agent(&format!(
        "{corrected}echo '{}'\ncat >/dev/null",
        reply("cold")
    ));
    let result = goal(source, &[("TESTRUN_AGENT", &binding)]).await;
    assert_eq!(result.status, Status::Passed, "{result:#?}");

    let (_dir, binding) = test_agent(&format!(
        "{corrected}echo '{}'\ncat >/dev/null",
        reply("still-wrong")
    ));
    let result = goal(source, &[("TESTRUN_AGENT", &binding)]).await;
    let failure = result.failure.as_ref().unwrap();
    assert_eq!(failure.line, 4, "{result:#?}");
    assert!(
        failure.message.contains("after one correction"),
        "{failure:?}"
    );
    let report = json!(result).to_string();
    assert!(!report.contains("hidden-answer") && !report.contains("still-wrong"));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_agents_overlap_and_stop_with_a_failed_branch() {
    let shared = tempfile::tempdir().unwrap();
    let path = shared.path().display();
    let (_dir, binding) = test_agent(&format!(
        r#"read -r question
touch "{path}/$$"
while [ "$(ls "{path}" | wc -l)" -lt 2 ]; do sleep 0.05; done
echo '{{"type":"result","subtype":"success","is_error":false,"result":"ready"}}'
cat >/dev/null"#
    ));
    let source = "version: 1\nsteps:\n  - id: both\n    parallel:\n      - [{id: a, agent: {}, prompt: Hi, returns: string}]\n      - [{id: b, agent: {}, prompt: Hi, returns: string}]\n  - {id: check, assert: \"steps.both.result[1] == 'ready'\"}\n";
    let result = goal(source, &[("TESTRUN_AGENT", &binding)]).await;
    assert_eq!(result.status, Status::Passed, "{result:#?}");

    let (_dir, binding) = test_agent("sleep 30");
    let source = "version: 1\nsteps:\n  - id: both\n    parallel:\n      - [{id: slow, agent: {}, prompt: Hi}]\n      - [{id: fails, run: [/bin/sh, -c, exit 3]}]\n";
    let result = goal(source, &[("TESTRUN_AGENT", &binding)]).await;
    assert!(
        result.failure.as_ref().unwrap().message.contains("fails"),
        "{result:#?}"
    );
    assert!(result.duration_ms < 15_000, "{result:#?}");

    let source = "version: 1\nsteps:\n  - id: both\n    parallel:\n      - [{id: slow, agent: {}, prompt: Hi}]\n      - [{id: note, file: note.txt, contents: hi, timeout_ms: 200}]\n";
    let result = goal(source, &[("TESTRUN_AGENT", &binding)]).await;
    assert_eq!(result.failure.as_ref().unwrap().line, 6, "{result:#?}");
    assert!(result.duration_ms < 15_000, "{result:#?}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_temporary_agent_failure_is_retried() {
    for (status, launches) in [(403, 1), (529, 2)] {
        let shared = tempfile::tempdir().unwrap();
        let log = shared.path().join("launches");
        let record = json!({"type":"result","subtype":"success","is_error":true,
            "api_error_status":status,"result":"provider-private"});
        let (_dir, binding) = test_agent(&format!(
            "echo started >> '{}'\nread -r question\necho '{record}'\ncat >/dev/null",
            log.display()
        ));
        let source = "version: 1\nsteps:\n  - {id: ask, agent: {}, prompt: Hi, retry: {attempts: 2, delay_ms: 1}}\n";
        let result = goal(source, &[("TESTRUN_AGENT", &binding)]).await;
        assert_eq!(result.status, Status::Failed, "{result:#?}");
        assert!(!json!(result).to_string().contains("provider-private"));
        let started = std::fs::read_to_string(log).unwrap().lines().count();
        assert_eq!(started, launches, "{status}");
    }
}

#[cfg(unix)]
#[test]
fn agents_need_an_explicit_binding_and_enforceable_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("sorter.md"), "---\nmodel: sonnet\n---\nSort.").unwrap();
    std::fs::write(root.join("tools.md"), "---\ntools: [read]\n---\nSort.").unwrap();
    std::fs::write(root.join("prompt.md"), "Choose a truck.\n").unwrap();
    let (_dir, binding) = test_agent("exit 1");
    let load = |step: &str, env: &[(&str, &str)]| {
        let source = format!(
            "version: 1\nsteps:\n  - if: false\n    id: maybe\n    then:\n      - {{id: ask, {step}}}\n"
        );
        super::load(root, source, &Inputs::fixed(&[], env)).map(drop)
    };
    let bound = [("TESTRUN_AGENT", binding.as_str())];
    load(
        "agent: {file: sorter.md}, prompt: {file: prompt.md}",
        &bound,
    )
    .unwrap();
    let mut approved: Value = serde_json::from_str(&binding).unwrap();
    approved["skills"] = json!({"review":"Keep findings specific."});
    let approved = approved.to_string();
    load(
        "agent: {skills: [review]}, prompt: Hi",
        &[("TESTRUN_AGENT", &approved)],
    )
    .unwrap();
    for (step, problem) in [
        ("agent: {skills: [all]}, prompt: Hi", "Skill unavailable"),
        ("agent: {file: tools.md}, prompt: Hi", "without tools"),
        ("agent: {harness: codex}, prompt: Hi", "cannot isolate"),
        ("agent: {model: Other}, prompt: Hi", "does not accept"),
        (
            "agent: {file: missing.md}, prompt: Hi",
            "inside the project",
        ),
    ] {
        let failure = load(step, &bound).unwrap_err();
        assert!(failure.message.contains(problem), "{failure:?}");
        assert_eq!(failure.line, 6);
    }
    for env in [
        &[][..],
        &[("TESTRUN_AGENT", "private-value")],
        &[(
            "TESTRUN_AGENT",
            r#"{"harness":"claude","executable":"claude","connection":"claude"}"#,
        )],
    ] {
        let failure = load("agent: {}, prompt: Hi", env).unwrap_err();
        assert!(failure.message.contains("TESTRUN_AGENT"), "{failure:?}");
        assert!(!failure.message.contains("private-value"));
    }
}

#[test]
fn bundled_editor_schema_accepts_the_examples_and_rejects_ambiguous_steps() {
    use canonic_workflow_kit::{SCHEMA, Workflow};
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    for source in [
        "version: 1\nsteps: [{id: ask, agent: {skills: [review]}, prompt: Hi}]",
        include_str!("../../../../../../workflow-kit/crates/workflow-kit/examples/portable.yml"),
        include_str!("../../../../../../workflow-kit/crates/workflow-kit/examples/reminders.yml"),
        include_str!("../../../../../../workflow-kit/crates/workflow-kit/examples/spending.yml"),
        include_str!("../../../../../fixtures/apps/cli/goals/workflow.yml"),
        include_str!("../../../../../fixtures/apps/terminal/goals/workflow.yml"),
        include_str!("../../../../../fixtures/apps/mcp/goals/workflow.yml"),
        include_str!("../../../../../fixtures/apps/web/goals/workflow.yml"),
        include_str!("../../../../../fixtures/apps/native-android/goals/workflow.yml"),
    ] {
        Workflow::parse(source).unwrap();
        let document: Value = serde_saphyr::from_str(source).unwrap();
        crate::schema::validate_at(&schema, &document, "workflow").unwrap();
    }
    for step in [
        json!({"id":"two","node":"one","python":"two"}),
        json!({"id":"typo","run":["cmd"],"secrets_env":{"KEY":"token"}}),
        json!({"id":"missing","for_each":[],"as":"row"}),
        json!({"id":"wrong","http":"GET","connection":"api","body":{}}),
        json!({"id":"silent","agent":"helper"}),
        json!({"id":"both","agent":{},"prompt":"Hi","returns":"string","output":{}}),
        json!({"id":"loose","agent":{"skills":"all"},"prompt":"Hi"}),
    ] {
        let value = json!({"version":1,"steps":[step]});
        assert!(
            crate::schema::validate_at(&schema, &value, "workflow").is_err(),
            "unexpectedly accepted {value}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bundled_program_workflows_run_in_isolation() {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/apps");
    for (app, document) in [
        ("cli", "commands.yml"),
        ("mcp", "greeting.yml"),
        ("terminal", "contact.yml"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("goals")).unwrap();
        for file in [
            "testrun.yml",
            "main.mjs",
            "goals/workflow.yml",
            &format!("goals/{document}"),
        ] {
            std::fs::copy(fixtures.join(app).join(file), root.join(file)).unwrap();
        }
        let report = run(Request {
            root,
            keep_failed: false,
            ..Request::default()
        })
        .await
        .unwrap();
        assert_eq!(report["counts"]["passed"], 2, "{app}: {report:#}");
    }
}

/// Execute the manual's self-contained examples with their published setup.
/// Parse the other examples without launching a browser or calling a service.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guide_examples() {
    use canonic_workflow_kit::{Capability, Workflow};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("goals")).unwrap();
    let guide = include_str!("../../../../../docs/workflows.md");
    for section in guide.split("\n```yaml\n").skip(1) {
        let (source, _) = section.split_once("\n```").unwrap();
        if source.starts_with("# testrun.credentials.yml\n") {
            std::fs::write(root.join("testrun.credentials.yml"), source).unwrap();
            let links = crate::credential_links::Links::read(&root).unwrap();
            assert!(links.connections["orders"].is_valid());
            assert!(links.logins["checkout"].password.is_valid());
            assert_eq!(links.logins["checkout"].origin, "https://shop.example.com");
            continue;
        }
        if source.starts_with("version: 2\n") {
            let setup = if cfg!(windows) {
                source.replace("path: python3,", "path: python,")
            } else {
                source.into()
            };
            std::fs::write(root.join("testrun.yml"), setup).unwrap();
            continue;
        }
        let plan = Workflow::parse(source).unwrap();
        if plan.required().is_empty() {
            std::fs::write(root.join("goals/packing.yml"), source).unwrap();
        } else if plan.required() == &[Capability::Python, Capability::Node].into() {
            std::fs::write(root.join("goals/labels.yml"), source).unwrap();
        }
    }
    let report = run(Request {
        root,
        keep_failed: false,
        ..Request::default()
    })
    .await
    .unwrap();
    assert_eq!(report["counts"]["passed"], 2, "{report:#}");
}

#[tokio::test]
async fn snapshot_acceptance_keeps_same_stem_goals_independent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let goals = root.join("goals");
    std::fs::create_dir(&goals).unwrap();
    for (ext, value) in [("yaml", "first"), ("yml", "second")] {
        std::fs::write(
            goals.join(format!("label.{ext}")),
            format!("version: 1\nsteps: [{{id: capture, snapshot: text, value: {value}}}]\n"),
        )
        .unwrap();
    }
    let request = || Request {
        root: root.clone(),
        keep_failed: false,
        ..Request::default()
    };
    let first = run(request()).await.unwrap();
    assert_eq!(first["counts"]["failed"], 2, "{first:#}");
    let accepted = crate::suite::accept(&request(), &[]).unwrap();
    assert_eq!(accepted["count"], 2);
    for (ext, value) in [("yaml", "first"), ("yml", "second")] {
        let path = goals.join(format!("snapshots/label.{ext}/text.snap"));
        assert_eq!(std::fs::read_to_string(path).unwrap().trim_end(), value);
    }
    let rerun = run(request()).await.unwrap();
    assert_eq!(rerun["counts"]["passed"], 2, "{rerun:#}");
}

#[test]
fn ui_workflows_dispatch_structured_actions_to_the_selected_surface() {
    use canonic_workflow_kit::runner::drivers::{Command, Surface};
    use canonic_workflow_kit::{Action, Completion, Driver, Event, Workflow};
    for (source, surface, expected) in [
        (
            include_str!("../../../../../fixtures/apps/web/goals/workflow.yml"),
            Surface::Browser,
            vec!["open", "expect", "click", "expect", "close"],
        ),
        (
            include_str!("../../../../../fixtures/apps/native-android/goals/workflow.yml"),
            Surface::Device,
            vec!["open", "expect", "expect", "close"],
        ),
    ] {
        let workflow = Workflow::parse(source).unwrap();
        let args = match surface {
            Surface::Browser => json!({"url":"http://127.0.0.1:4173","engine":"browser.firefox"}),
            Surface::Device => json!({"device":"android:Acme"}),
        };
        let mut run = workflow
            .start(args.as_object().unwrap().clone(), workflow.required())
            .unwrap();
        let mut actual = Vec::new();
        loop {
            let request = match run.poll(0).unwrap() {
                Event::Complete(_) => break,
                Event::Dispatch(request) => request,
                event => panic!("unexpected event {event:?}"),
            };
            let Action::Drive {
                driver,
                operation,
                arguments,
            } = request.action
            else {
                panic!()
            };
            assert!(matches!(
                (surface, driver),
                (Surface::Browser, Driver::Browser) | (Surface::Device, Driver::Device)
            ));
            match surface.decode(&operation, arguments).unwrap() {
                Command::Open { url, engine, .. } => {
                    assert_eq!(url, args["url"]);
                    assert_eq!(
                        crate::goal::run::workflow::engine(engine).unwrap(),
                        crate::browser::contract::Engine::Firefox
                    );
                }
                Command::Launch {
                    target,
                    app,
                    install,
                    ..
                } => {
                    assert_eq!(target, args["device"]);
                    assert_eq!(app, "com.example.acme.diagnostics");
                    assert!(install.is_none());
                }
                Command::Expect { element, .. } | Command::Click { element } => {
                    let element = element.element().unwrap();
                    match surface {
                        Surface::Browser => {
                            element.locator().selector().unwrap();
                        }
                        Surface::Device => {
                            element.mobile().unwrap();
                        }
                    }
                }
                Command::Close {} => {}
                _ => panic!("unexpected {operation}"),
            }
            actual.push(operation);
            run.complete(request.ticket, 0, Completion::Success(Value::Null))
                .unwrap();
        }
        assert_eq!(actual, expected);
    }
}
