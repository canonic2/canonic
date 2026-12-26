//! Schema admission: unknown fields, nulls, YAML features, transport shapes,
//! authentication pairs and value formats, without echoing values.

use super::*;

fn source(text: &str) -> Result<Definition> {
    server_source(text.as_bytes(), ".hub/mcp/acme.yml", Origin::Shared)
}

fn code(result: Result<impl std::fmt::Debug>) -> String {
    let error = result.unwrap_err();
    assert_eq!(error.code(), "configuration_invalid", "{error}");
    error.to_string()
}

#[test]
fn source_schema_errors_do_not_echo_rejected_values() {
    for connection in [
        "transport: 'expected private-fixture-value'",
        "transport: stdio\n  inherit_env: 'expected private-fixture-value'",
    ] {
        let diagnostic = code(source(&format!(
            "schema_version: 1\nconnection:\n  {connection}\n"
        )));
        assert!(
            !diagnostic.contains("private-fixture-value"),
            "{diagnostic}"
        );
    }
}

#[test]
fn shared_configuration_admits_only_its_fields_and_chooses_no_agents() {
    let config = shared_config(
        b"schema_version: 1\npackages:\n  - name: web\n    path: apps/web\n",
        ".hub/config.yml",
    )
    .unwrap();
    assert_eq!(config.packages[0].path, "apps/web");
    assert_eq!(config.permissions.authority, Authority::Hub);
    for bad in [
        "schema_version: 2\n",
        // Agents are each developer's choice, not configuration.
        "schema_version: 1\nagents: [claude]\n",
        "schema_version: 1\ncolour: blue\n",
        "schema_version: 1\nattribution: ~\n",
        "schema_version: 1\npackages: []\npackages: []\n",
        "schema_version: 1\npackages: &a []\nother: *a\n",
        "schema_version: 1\npackages:\n  - {name: a, path: apps}\n  - {name: b, path: apps/web}\n",
        "schema_version: 1\npackages:\n  - {name: a, path: ../outside}\n",
    ] {
        code(shared_config(bad.as_bytes(), ".hub/config.yml"));
    }
}

#[test]
fn stdio_and_http_connections_accept_only_their_own_fields() {
    let stdio = source(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n  args: [serve, '']\n  env:\n    ACME_MODE: project\n    ACME_TOKEN: {from_env: ACME_TOKEN}\n",
    )
    .unwrap();
    let Connection::Stdio(stdio) = stdio.connection else {
        panic!("stdio")
    };
    assert_eq!(
        stdio.args,
        [
            Argument::Literal("serve".into()),
            Argument::Literal(String::new())
        ]
    );
    assert_eq!(stdio.cwd, Cwd::Project);
    assert!(stdio.inherit_env);
    assert!(matches!(stdio.env["ACME_TOKEN"], EnvValue::Reference(_)));
    code(source(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\n  url: https://mcp.example.com\n",
    ));
    code(source(
        "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com\n  command: acme\n",
    ));
    code(source(
        "schema_version: 1\nconnection:\n  transport: stdio\n",
    ));
    let remote = source(
        "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n",
    )
    .unwrap();
    assert!(matches!(
        remote.connection,
        Connection::Http(Http {
            auth: Auth::None,
            ..
        })
    ));
}

#[test]
fn working_directories_are_project_relative_unless_private() {
    let relative = source(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\n  cwd: ./project\n",
    )
    .unwrap();
    let Connection::Stdio(stdio) = relative.connection else {
        panic!()
    };
    // `./project` is a folder named project, not the reserved policy.
    assert_eq!(stdio.cwd, Cwd::Relative("project".into()));
    code(source(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\n  cwd: /opt/acme\n",
    ));
    code(source(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\n  cwd: ../acme\n",
    ));
    // An absolute Windows path names its drive.
    let cwd = if cfg!(windows) {
        "C:/opt/acme"
    } else {
        "/opt/acme"
    };
    let private = local_connection(
        format!(
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\n  cwd: {cwd}\n"
        )
        .as_bytes(),
        ".hub/local/mcp/acme.yml",
    )
    .unwrap();
    let Connection::Stdio(stdio) = private else {
        panic!()
    };
    assert_eq!(stdio.cwd, Cwd::Absolute(cwd.into()));
}

#[test]
fn workspace_connections_round_trip_and_validate_their_references() {
    for connection in [
        "transport: http\n  url: {owner: hub, route: docker-dev-api, path: /api/mcp, fallback_url: 'http://api.localhost/api/mcp'}",
        "transport: stdio\n  command: acme\n  args: [serve, {from_hub_port: DB_PORT, template: '--port={port}'}]\n  env: {DB_URL: {from_hub_port: DB_PORT, fallback_port: 5432, template_from_env: DB_TEMPLATE}}",
    ] {
        let definition =
            source(&format!("schema_version: 1\nconnection:\n  {connection}\n")).unwrap();
        let parsed = serde_json::from_value(definition.connection.to_value()).unwrap();
        assert_eq!(
            super::connection(parsed, "fixture", Origin::Shared).unwrap(),
            definition.connection
        );
    }
    for connection in [
        "{transport: http, url: {owner: hub, route: web, path: '//remote.example/mcp'}}",
        "{transport: http, url: {owner: hub, route: web, path: /mcp, fallback_url: 'https://remote.example/mcp'}}",
        "{transport: stdio, command: acme, args: [{from_hub_port: bad-port}]}",
        "{transport: stdio, command: acme, args: [{from_hub_port: DB_PORT, fallback_port: 0}]}",
        "{transport: stdio, command: acme, args: [{from_hub_port: DB_PORT, template_from_env: DB_TEMPLATE}]}",
        "{transport: stdio, command: acme, env: {DB: {from_hub_port: DB_PORT, template: '{port}:{port}'}}}",
    ] {
        code(source(&format!(
            "schema_version: 1\nconnection: {connection}\n"
        )));
    }
}

#[test]
fn remote_urls_and_headers_refuse_credentials_without_echoing_them() {
    for url in [
        "http://mcp.example.com/mcp",
        "https://user:hunter2@mcp.example.com/mcp",
        "https://mcp.example.com/mcp#frag",
        "https://mcp.example.com/mcp?access_token=hunter2",
    ] {
        let message = code(source(&format!(
            "schema_version: 1\nconnection:\n  transport: http\n  url: '{url}'\n"
        )));
        assert!(!message.contains("hunter2"), "{message}");
    }
    assert!(
        source(
            "schema_version: 1\nconnection:\n  transport: http\n  url: http://127.0.0.1:8080/mcp\n"
        )
        .is_ok()
    );
    for url in [
        "http://localhost:8080/mcp",
        "http://127.0.0.2/mcp",
        "http://[::1]:8080/mcp",
        "http://grafana.localhost/mcp",
    ] {
        let text = format!("schema_version: 1\nconnection:\n  transport: http\n  url: '{url}'\n");
        assert!(source(&text).is_ok(), "{url}");
    }
    for url in [
        "http://localhost.example.com/mcp",
        "http://grafanalocalhost/mcp",
    ] {
        let text = format!("schema_version: 1\nconnection:\n  transport: http\n  url: '{url}'\n");
        assert!(source(&text).is_err(), "{url}");
    }
    // Agents listen for their own OAuth callback only on these hosts.
    let callback = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth:\n    owner: native\n    method: oauth\n    client_id: acme\n    callback_url: http://app.localhost:3118/callback\n    callback_port: 3118\n";
    assert!(source(callback).is_err());
    for header in [
        "Authorization",
        "X-API-Key",
        "Cookie",
        "Host",
        "Mcp-Session-Id",
    ] {
        code(source(&format!(
            "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com\n  headers:\n    {header}: value\n"
        )));
    }
    code(source(
        "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com\n  headers:\n    X-Acme: a\n    x-acme: b\n",
    ));
}

#[test]
fn authentication_admits_only_the_tabled_owner_and_method_pairs() {
    let http = |auth: &str| {
        source(&format!(
            "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth:\n{auth}"
        ))
    };
    assert!(matches!(
        http("    owner: native\n    method: oauth\n    client_id: acme\n    callback_url: http://localhost:3118/callback\n    callback_port: 3118\n").unwrap().connection,
        Connection::Http(Http { auth: Auth::NativeOAuth { .. }, .. })
    ));
    // Native OAuth needs the callback pair; Hub OAuth may discover everything.
    code(http(
        "    owner: native\n    method: oauth\n    client_id: acme\n",
    ));
    assert!(matches!(
        http("    owner: hub\n    method: oauth\n")
            .unwrap()
            .connection,
        Connection::Http(Http {
            auth: Auth::HubOAuth {
                credential: CredentialReference {
                    scope: CredentialScope::Project,
                    id: None
                },
                ..
            },
            ..
        })
    ));
    let secret = http("    owner: hub\n    method: secret\n    header: X-API-Key\n").unwrap();
    let Connection::Http(Http {
        auth: Auth::HubSecret { header, scheme, .. },
        ..
    }) = secret.connection
    else {
        panic!("secret")
    };
    assert_eq!((header.as_str(), scheme), ("X-API-Key", None));
    for bad in [
        "    owner: hub\n    method: secret\n    header: X-API-Key\n    scheme: Bearer\n",
        "    owner: hub\n    method: secret\n    client_id: acme\n",
        "    owner: native\n    method: secret\n",
        "    owner: none\n    method: none\n    client_id: acme\n",
        "    owner: hub\n    method: oauth\n    callback_port: 3118\n",
        "    owner: hub\n    method: oauth\n    callback_url: http://localhost:3119/callback\n    callback_port: 3118\n",
        "    owner: native\n    method: oauth\n    client_id: acme\n    callback_url: https://acme.example.com/callback\n    callback_port: 443\n",
        "    owner: hub\n    method: oauth\n    client_secret: hunter2\n",
    ] {
        let message = code(http(bad));
        assert!(!message.contains("hunter2"), "{message}");
    }
}

#[test]
fn targets_name_known_hosts_and_callbacks_need_native_oauth() {
    code(source(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\ntargets:\n  acme-agent:\n    alias: acme\n",
    ));
    code(source(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\ntargets:\n  codex:\n    oauth:\n      callback_url: http://localhost:3119/callback\n      callback_port: 3119\n",
    ));
    assert!(source("schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\ntargets:\n  codex:\n    alias: acme-search\n").is_ok());
}

#[test]
fn hooks_name_known_agents_and_events_with_bounded_settings() {
    let server = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\nhooks:\n";
    assert!(
        source(&format!(
            "{server}  - agents: [claude]\n    events: [pre_tool_use, stop]\n    matcher: Bash\n    command: acme check {{event}}\n    timeout: 600\n    status_message: Checking\n"
        ))
        .is_ok()
    );
    assert!(
        source(&format!(
            "{server}  - agents: [opencode]\n    events: [pre_tool_use, post_tool_use]\n    plugin: |\n      export default async function() {{ return {{}}; }}\n"
        ))
        .is_ok()
    );
    for bad in [
        "  - events: []\n    command: acme\n",
        "  - events: [pre_tool_use, pre_tool_use]\n    command: acme\n",
        "  - events: [before_tool]\n    command: acme\n",
        "  - agents: [acme-agent]\n    events: [stop]\n    command: acme\n",
        "  - events: [stop]\n    command: \"\"\n",
        "  - events: [stop]\n    command: \"acme\\ncheck\"\n",
        "  - events: [stop]\n    command: acme\n    timeout: 0\n",
        "  - events: [stop]\n    command: acme\n    timeout: 601\n",
        "  - events: [stop]\n    command: acme\n    shell: bash\n",
        "  - events: [pre_tool_use]\n",
        "  - events: [pre_tool_use]\n    command: acme\n    plugin: \"export default async function() {}\\n\"\n",
        "  - events: [pre_tool_use]\n    plugin: \"\"\n",
        "  - events: [pre_tool_use]\n    plugin: \"export default\\0\"\n",
        "  - events: [pre_tool_use]\n    plugin: \"export default async function() {}\\n\"\n    matcher: \".*\"\n",
        "  - events: [pre_tool_use]\n    plugin: \"export default async function() {}\\n\"\n    timeout: 10\n",
        "  - events: [pre_tool_use]\n    plugin: \"export default async function() {}\\n\"\n    status_message: Checking\n",
        "  - events: [pre_tool_use]\n    plugin: \"export default async function() {}\\n\"\n    name: acme\n",
    ] {
        code(source(&format!("{server}{bad}")));
    }
    let oversized = "x".repeat(MAX_PLUGIN_BYTES + 1);
    code(source(&format!(
        "{server}  - agents: [opencode]\n    events: [pre_tool_use]\n    plugin: \"{oversized}\"\n"
    )));
}

#[test]
fn local_configuration_validates_its_overrides_and_chooses_no_agents() {
    let file = ".hub/local/config.yml";
    assert!(
        local_config(
            b"schema_version: 1\nmcp:\n  acme:\n    agents: [claude]\n",
            file
        )
        .is_ok()
    );
    // The local layer can make the default stricter, never approve every tool.
    assert!(
        local_config(
            b"schema_version: 1\nmcp:\n  acme:\n    permissions:\n      default: ask\n",
            file
        )
        .is_ok()
    );
    for bad in [
        "schema_version: 1\nmcp:\n  acme:\n    permissions:\n      default: allow\n",
        "schema_version: 1\nagents: [claude]\n",
        "schema_version: 1\nmcp:\n  acme:\n    agents: [acme-agent]\n",
        "schema_version: 1\npermissions:\n  authority: hub\n",
        "schema_version: 1\nmcp:\n  acme:\n    permissions:\n      tools: {search: allow}\n      use_default_tools: [search]\n",
        "schema_version: 1\nmcp:\n  acme:\n    permissions:\n      use_default_tools: [search, search]\n",
        "schema_version: 1\nmcp:\n  Acme: {}\n",
        "schema_version: 1\nmcp:\n  acme:\n    connection: {}\n",
    ] {
        code(local_config(bad.as_bytes(), file));
    }
}

#[test]
fn personal_logins_are_user_scoped() {
    let personal = |credential: &str| {
        server_source(
            format!("schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth:\n    owner: hub\n    method: oauth\n{credential}").as_bytes(),
            "~/.hub/mcp/acme.yml",
            Origin::Personal,
        )
    };
    let Connection::Http(Http {
        auth: Auth::HubOAuth { credential, .. },
        ..
    }) = personal("").unwrap().connection
    else {
        panic!("hub oauth")
    };
    assert_eq!(credential.scope, CredentialScope::User);
    code(personal("    credential:\n      scope: project\n"));
}

#[test]
fn credential_ids_are_portable_project_references_and_round_trip() {
    let make = |scope: &str, id: &str| {
        format!(
            "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth:\n    owner: hub\n    method: oauth\n    credential: {{scope: {scope}, id: '{id}'}}\n"
        )
    };
    let text = make("project", "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913");
    let definition = source(&text).unwrap();
    let canonical = json!({"schema_version": 1, "connection": definition.connection.to_value()});
    assert_eq!(
        source(&serde_saphyr::to_string(&canonical).unwrap())
            .unwrap()
            .connection,
        definition.connection
    );
    for (scope, id) in [
        ("project", ""),
        ("project", "acme"),
        ("project", "3F9C2A7E-5B1D-4E8A-9C64-0D2F71B8A913"),
        ("user", "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"),
    ] {
        assert!(code(source(&make(scope, id))).contains("connection.auth.credential.id"));
    }
    code(server_source(
        text.as_bytes(),
        "~/.hub/mcp/acme.yml",
        Origin::Personal,
    ));
}

#[test]
fn canonical_values_round_trip_through_the_reader() {
    let text = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth:\n    owner: hub\n    method: secret\n    header: X-API-Key\n    credential:\n      scope: user\n";
    let definition = source(text).unwrap();
    let value = json!({"schema_version": 1, "connection": definition.connection.to_value()});
    let again = source(&serde_saphyr::to_string(&value).unwrap()).unwrap();
    assert_eq!(again.connection, definition.connection);
}
