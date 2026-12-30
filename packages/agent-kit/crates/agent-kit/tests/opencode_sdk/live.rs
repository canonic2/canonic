use super::*;

#[path = "activation.rs"]
mod activation;
#[path = "automatic.rs"]
mod automatic;
#[path = "blobs.rs"]
mod blobs;
#[path = "checkpoint.rs"]
mod checkpoint;
#[path = "controls.rs"]
mod controls;
#[path = "credentials.rs"]
mod credentials;
#[path = "decisions.rs"]
mod decisions;
#[path = "delegation.rs"]
mod delegation;
#[cfg(feature = "relay")]
#[path = "diagnostic.rs"]
mod diagnostic;
#[path = "directory.rs"]
mod directory;
#[cfg(feature = "relay")]
#[path = "event_watch.rs"]
mod event_watch;
#[path = "eviction.rs"]
mod eviction;
#[path = "extensions.rs"]
mod extensions;
#[path = "file_agent.rs"]
mod file_agent;
#[cfg(feature = "relay")]
#[path = "gallery.rs"]
mod gallery;
#[path = "gateways.rs"]
mod gateways;
#[path = "history.rs"]
mod history;
#[path = "instructions.rs"]
mod instructions;
#[path = "integrations.rs"]
mod integrations;
#[path = "inventory.rs"]
mod inventory;
#[path = "lifecycle.rs"]
mod lifecycle;
#[path = "litellm.rs"]
mod litellm;
#[path = "local_models.rs"]
mod local_models;
#[path = "mcp.rs"]
mod mcp;
#[cfg(feature = "relay")]
#[path = "media.rs"]
mod media;
#[path = "mode.rs"]
mod mode;
#[cfg(feature = "relay")]
#[path = "packages.rs"]
mod packages;
#[path = "pages.rs"]
mod pages;
#[cfg(feature = "opencode-execute")]
#[path = "program.rs"]
mod program;
#[cfg(feature = "relay")]
#[path = "reviews.rs"]
mod reviews;
#[path = "side.rs"]
mod side;
#[path = "warming.rs"]
mod warming_probe;
#[cfg(feature = "relay")]
#[path = "workers.rs"]
mod workers;
#[cfg(feature = "relay")]
pub(super) use media::Media;
#[path = "pricing.rs"]
mod pricing;
#[path = "recovery.rs"]
mod recovery;
#[path = "roles.rs"]
mod roles;
#[path = "skill_cache.rs"]
mod skill_cache;
#[path = "spaces.rs"]
mod spaces;
#[cfg(feature = "relay")]
#[path = "timers.rs"]
mod timers;
#[path = "transfer.rs"]
mod transfer;
#[cfg(feature = "relay")]
#[path = "video.rs"]
mod video;
#[cfg(feature = "relay")]
#[path = "voice.rs"]
mod voice;
#[path = "wellknown.rs"]
mod wellknown;

fn watch_failure(project: &Path) -> ! {
    let markers: Vec<_> = [
        "edit",
        "observer",
        "rescan",
        "source",
        "callback",
        "directory",
        "backend",
        "subscription",
        "reload",
        "load",
    ]
    .into_iter()
    .filter(|tag| project.join(format!("observed-{tag}")).is_file())
    .collect();
    panic!("watch refresh timed out, observed {markers:?}");
}

// The single-thread runtime keeps a set per test. Never capture inputs,
// output, stream items, paths, account IDs or the optional error detail.
type Observations = std::collections::BTreeSet<(String, &'static str)>;
thread_local! {
    static OBSERVED:std::cell::RefCell<Observations> =
        const { std::cell::RefCell::new(Observations::new()) };
}

pub(super) fn observe(ticket: &Ticket, outcome: &Poll) {
    let Some(name) = ticket.operation() else {
        return;
    };
    let event = match outcome {
        Poll::Complete(_) => "complete",
        Poll::Failed => "failed",
        Poll::Item(_) => "item",
        Poll::Pending => return,
    };
    OBSERVED.with_borrow_mut(|results| {
        results.insert((name.to_owned(), event));
    });
}

#[cfg(feature = "relay")]
#[derive(Clone, Copy)]
pub(super) enum Work {
    Detached,
    Background,
    Interrupt,
}

pub(super) enum Scenario {
    Restart,
    Turn,
    Proxy,
    Tool,
    Catalog,
    Controls,
    Assets,
    Projects,
    #[cfg(feature = "relay")]
    Checkout,
    #[cfg(feature = "relay")]
    Terminal,
    #[cfg(feature = "relay")]
    Persistent,
    #[cfg(feature = "relay")]
    Handoff,
    #[cfg(feature = "relay")]
    Discovery,
    #[cfg(feature = "relay")]
    Package,
    #[cfg(feature = "relay")]
    Diagnostic,
    Pricing,
    Eviction,
    #[cfg(feature = "relay")]
    Gallery,
    #[cfg(feature = "relay")]
    Media(Media),
    #[cfg(feature = "relay")]
    Video,
    #[cfg(feature = "relay")]
    Voice,
    Blobs,
    Lifecycle,
    Compact,
    Checkpoint(&'static str),
    PersistentMode,
    Warming,
    LocalModels,
    LiteLlm,
    Gateways,
    Instructions,
    Skills,
    Delegation,
    Side,
    Held,
    Roles,
    #[cfg(feature = "relay")]
    Workers(bool),
    #[cfg(feature = "opencode-execute")]
    Program,
    Ceilings,
    Pages,
    FileAgent(bool),
    Formatted(bool),
    Automatic,
    Overflow,
    History,
    Credentials,
    Integrations,
    WellKnown,
    Permissions,
    Forms,
    Mcp,
    Files,
    Shell,
    Artifacts,
    Events,
    Spaces,
    SpaceEvents,
    Recovery,
    #[cfg(feature = "relay")]
    Timers,
    #[cfg(feature = "relay")]
    EventWatch,
    #[cfg(feature = "relay")]
    Jobs(Work),
    Instances,
    Workspace,
    Transfer,
    Plugin,
    PluginUpdate,
}

async fn proxy_turn(client: &mut Host, input: &serde_json::Value) {
    let prompt = client
        .start(
            Target::Operation("session.prompt"),
            Input::Json(input),
            &Headers::new(),
        )
        .await
        .expect("submit prompt");
    // Location startup, discovery and the model can issue independent
    // fetches. Keep pumping both before and after acknowledgement.
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut answered = false;
        pump(client, &prompt, &mut answered).await;
        let key = json!({"sessionID":input["sessionID"]});
        let wait = client
            .start(
                Target::Operation("experimental.session.wait"),
                Input::Json(&key),
                &Headers::new(),
            )
            .await
            .unwrap();
        pump(client, &wait, &mut answered).await;
        assert!(answered, "model request");
    })
    .await
    .expect("local model exchange");
}

async fn model_request(
    client: &mut Host,
) -> Option<canonic_agent_kit::opencode::sdk::http::Request> {
    use canonic_agent_kit::opencode::sdk::http::{Answer, Body, Delivery};
    let request = client.take_host_request(100).await.unwrap()?;
    if request.url == "https://model.invalid/v1/chat/completions" {
        return Some(request);
    }
    let headers = Headers::new();
    let deny = Answer::Respond {
        status: 403,
        headers: &headers,
        body: Body::Empty,
    };
    assert!(client.answer(&request, deny).await.unwrap() == Delivery::Accepted);
    None
}

async fn pump(client: &mut Host, ticket: &Ticket, answered: &mut bool) {
    loop {
        let result = client.poll(ticket, 0).await.unwrap();
        observe(ticket, &result);
        match result {
            Poll::Complete(_) => break,
            Poll::Pending => {}
            _ => panic!("model operation failed"),
        }
        if let Some(request) = model_request(client).await {
            answer_model(client, &request).await;
            *answered = true;
        }
    }
}

async fn answer_model(
    client: &mut Host,
    request: &canonic_agent_kit::opencode::sdk::http::Request,
) {
    use canonic_agent_kit::opencode::sdk::http::{Answer, Body, Delivery};
    assert!(request.method == "POST");
    assert!(
        request
            .headers
            .get("authorization")
            .is_some_and(|v| v == "Bearer offline")
    );
    let body: serde_json::Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
    assert!(body["model"] == "sample" && body["stream"] == true);
    let messages = body["messages"].as_array().unwrap();
    assert!(
        messages
            .iter()
            .any(|m| m["role"] == "user" && m["content"].to_string().contains("fixture question"))
    );
    let fields = Headers::from([("content-type".into(), "text/event-stream".into())]);
    let headers = Answer::Respond {
        status: 200,
        headers: &fields,
        body: Body::Stream,
    };
    let delta = b"data: {\"id\":\"one\",\"model\":\"sample\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"rust reply\"},\"finish_reason\":null}]}\n\n";
    let terminal = concat!(
        "data: {\"id\":\"one\",\"model\":\"sample\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    assert!(
        client
            .answer(request, headers)
            .await
            .expect("stream headers")
            == Delivery::Accepted
    );
    let first = Answer::Chunk(delta);
    assert!(client.answer(request, first).await.expect("stream delta") == Delivery::Accepted);
    loop {
        let last = Answer::Finish(terminal.as_bytes());
        match client.answer(request, last).await.expect("terminal event") {
            Delivery::Accepted => break,
            Delivery::Backpressure => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
}

async fn active_plugin(client: &mut Host, location: &serde_json::Value, id: &str) {
    wait_plugin(client, location, id, "active").await;
}

async fn wait_plugin(client: &mut Host, location: &serde_json::Value, id: &str, expected: &str) {
    // Registration updates the global inventory. Activation and failures
    // are local to an instance and may arrive later.
    let input = json!({"location":location});
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let Output::Json(page) = offline_call(client, "plugin.list", &input).await else {
                panic!("plugin inventory")
            };
            assert!(page["location"] == *location, "plugin location mismatch");
            let entries = page["data"].as_array().expect("plugin records");
            if let Some(entry) = entries.iter().find(|p| p["id"] == id) {
                assert!(entry["source"]["type"] == "sdk", "unexpected plugin source");
                let status = &entry["state"]["status"];
                if status == expected {
                    break;
                }
                // A setup marker can arrive before the location publishes
                // its new inventory. Only accept the prior state in transit.
                assert!(
                    expected == "failed" && status == "active",
                    "unexpected plugin state"
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("plugin {id} did not reach {expected} at selected location"));
}

async fn plugin_calls(
    client: &mut Host,
    plugin: &Path,
    definition: &Path,
    location: &serde_json::Value,
    root: &Path,
) {
    client.plugin(plugin).await.expect("register plugin");
    active_plugin(client, location, "notes").await;
    let mapper = root.join("failure.mjs");
    std::fs::write(&mapper, include_bytes!("../fixtures/opencode-failure.mjs")).unwrap();
    let lookup = Target::Rpc {
        definition,
        method: "lookup",
        location: Some(location),
    };
    for name in ["before", "absent", "after"] {
        let input = json!({"name":name});
        let ticket = client
            .start(lookup, Input::Json(&input), &Headers::new())
            .await
            .expect("start lookup");
        let (result, detail) = client
            .poll_with_failure(&ticket, 5000, &mapper)
            .await
            .expect("poll lookup");
        observe(&ticket, &result);
        if name == "absent" {
            assert!(result == Poll::Failed);
            assert_eq!(detail, Some(json!({"retry":7})));
        } else {
            assert!(result != Poll::Failed, "lookup rejected");
            let expected = json!({"name":name.to_uppercase()});
            assert!(result == Poll::Complete(Output::Json(expected)));
            assert!(detail.is_none());
        }
    }
}

pub(super) fn isolated(scenario: Scenario) {
    OBSERVED.with_borrow_mut(Observations::clear);
    use canonic_agent_kit::sandbox::{Outbound, Seatbelt, Writable};
    let absolute = |variable: &str| {
        let path = PathBuf::from(std::env::var_os(variable).unwrap());
        assert!(path.is_absolute() && path.is_file());
        path.canonicalize().unwrap()
    };
    let module = absolute("AGENT_KIT_LIVE_SDK");
    #[cfg(feature = "relay")]
    let module = if matches!(scenario, Scenario::Package) {
        absolute("AGENT_KIT_LIVE_PACKAGE_SDK")
    } else {
        module
    };
    let program = absolute("AGENT_KIT_LIVE_RUNTIME");
    #[cfg(feature = "relay")]
    let program = if matches!(scenario, Scenario::Package) {
        absolute("AGENT_KIT_LIVE_PACKAGE_NODE")
    } else {
        program
    };
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    #[cfg(feature = "relay")]
    let daemon = matches!(scenario, Scenario::Persistent | Scenario::Handoff);
    #[cfg(not(feature = "relay"))]
    let daemon = false;
    // Keep the UNIX socket path, including the daemon UUID, short.
    let temp = if daemon {
        tempfile::tempdir_in("/private/tmp").unwrap()
    } else {
        tempfile::tempdir().unwrap()
    };
    let root = temp.path().canonicalize().unwrap();
    assert!(!root.starts_with(&home) && !module.starts_with(&home) && !program.starts_with(&home));
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    let sockets = [root.join("s")];
    if daemon {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(sockets[0].join("opencode/pty"))
            .unwrap();
    }
    let policy = Seatbelt {
        writable: vec![Writable::Tree(&root)],
        outbound: Some(Outbound {
            socket_trees: if daemon { &sockets } else { &[] },
            ..Outbound::default()
        }),
        deny_services: &[
            "com.apple.SecurityServer",
            "com.apple.securityd",
            "com.apple.securityd.xpc",
        ],
        terminal: true,
        ..Seatbelt::default()
    };
    if matches!(scenario, Scenario::Catalog | Scenario::Assets) {
        inventory::seed(&project);
    }
    let transport = root.join("transport.mjs");
    if matches!(scenario, Scenario::Instructions) {
        std::fs::write(project.join("AGENTS.md"), "project-instruction-sample").unwrap();
    }
    if let Scenario::FileAgent(patch) | Scenario::Formatted(patch) = scenario {
        file_agent::seed(&project, &root, patch);
    }
    let mut options = json!({"database":{"path":root.join("sessions.db")}});
    if matches!(scenario, Scenario::Workspace) {
        let config = json!({"experimental":{"machines":true,"machine_relays":false}});
        options["config"] = json!({"content":config.to_string()});
        options["models"] = json!({"fetch":false});
    }
    if matches!(
        scenario,
        Scenario::Recovery | Scenario::Compact | Scenario::Checkpoint(_) | Scenario::Lifecycle
    ) {
        options["events"] = json!({"persist":true});
    }
    let effect_module = matches!(scenario, Scenario::Turn | Scenario::Proxy | Scenario::Tool)
        .then(|| absolute("AGENT_KIT_LIVE_EFFECT_SDK"));
    if let Some(entry) = &effect_module {
        assert!(!entry.starts_with(&home));
    }
    let provider = !matches!(
        scenario,
        Scenario::Plugin
            | Scenario::PluginUpdate
            | Scenario::Restart
            | Scenario::Workspace
            | Scenario::Blobs
            | Scenario::Integrations
    );
    #[cfg(feature = "relay")]
    let provider = provider && !matches!(scenario, Scenario::Diagnostic);
    if provider {
        let mut config: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/opencode-offline.json")).unwrap();
        if let Scenario::Checkpoint(provider) = scenario {
            checkpoint::configure(&mut config, provider);
        }
        if let Scenario::FileAgent(patch) | Scenario::Formatted(patch) = scenario {
            file_agent::configure(&mut config, patch);
            if matches!(scenario, Scenario::Formatted(_)) {
                file_agent::formatter(&mut config, &project, &program);
            }
        }
        if matches!(scenario, Scenario::PersistentMode) {
            mode::configure(&mut config);
        }
        if matches!(scenario, Scenario::Warming) {
            warming_probe::configure(&mut config);
        }
        if matches!(scenario, Scenario::LocalModels) {
            local_models::configure(&mut config, &root);
        }
        if matches!(scenario, Scenario::LiteLlm) {
            litellm::configure(&mut config);
        }
        if matches!(scenario, Scenario::Gateways) {
            gateways::configure(&mut config, &root);
        }
        if matches!(scenario, Scenario::Skills) {
            skill_cache::configure(&mut config, &project);
        }
        if matches!(scenario, Scenario::Roles) {
            roles::configure(&mut config);
        }
        if matches!(scenario, Scenario::Permissions) {
            config["policies"] = json!([
                {"action":"experimental.tool.auto","resource":"fixture:manual","effect":"deny"},
                {"action":"experimental.permission.save","resource":"fixture:temporary","effect":"deny"}
            ]);
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Workers(_)) {
            workers::configure(&mut config);
        }
        #[cfg(feature = "opencode-execute")]
        if matches!(scenario, Scenario::Program) {
            workers::configure(&mut config);
            let grants = config["permissions"].as_array_mut().unwrap();
            grants.push(
                json!({"action":"opencode_api","resource":"GET /api/agent","effect":"allow"}),
            );
            for action in ["read", "edit"] {
                for name in ["lazy-input.txt", "lazy-output.txt"] {
                    grants.push(json!({"action":action,"resource":name,"effect":"allow"}));
                }
            }
        }
        if matches!(scenario, Scenario::Side) {
            config["providers"]["offline"]["models"]["sample"]["capabilities"] =
                json!({"tools":true});
            config["experimental"] = json!({"side_threads":true,"full_codemode":false});
            config["permissions"] = json!([{"action":"handoff","resource":"*","effect":"ask"}]);
        }
        if matches!(scenario, Scenario::Delegation | Scenario::Held) {
            config["providers"]["offline"]["models"]["sample"]["capabilities"] =
                json!({"tools":true});
            config["providers"]["offline"]["models"]["review"] = json!({
                "name":"Review","limit":{"context":64000,"output":2048},"capabilities":{"tools":true}
            });
            config["experimental"] = json!({"full_codemode":false});
            config["permissions"] = json!(
                ["general", "explore"]
                    .map(|role| json!({"action":"subagent","resource":role,"effect":"allow"}))
            );
        }
        if matches!(scenario, Scenario::Automatic | Scenario::Overflow) {
            config["compaction"] = json!({"auto":true,"background":false,"keep":{"tokens":1000}});
        }
        if matches!(scenario, Scenario::Mcp) {
            config["experimental"] = json!({"mcp_apps":true});
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::EventWatch) {
            event_watch::configure(&mut config);
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Package) {
            config["plugins"] = json!([{"package":packages::SPEC}]);
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Gallery) {
            config["experimental"] = json!({"session_asset":true,"media_blob":true});
            config["providers"]["offline"]["models"]["sample"]["capabilities"] =
                json!({"input":["text","image"]});
        }
        if matches!(scenario, Scenario::Pricing) {
            pricing::configure(&mut config);
        }
        #[cfg(feature = "relay")]
        if let Scenario::Media(kind) = scenario {
            kind.configure(&mut config);
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Voice) {
            voice::configure(&mut config);
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Video) {
            video::configure(&mut config);
        }
        if matches!(scenario, Scenario::Artifacts) {
            config["experimental"] = json!({"artifacts":true});
        }
        if matches!(scenario, Scenario::Projects) {
            // The config update endpoint accepts only mcp_apps among
            // experimental flags. Seed the other key in the lower layer.
            let global = root.join("XDG_CONFIG_HOME/opencode");
            std::fs::create_dir_all(&global).unwrap();
            std::fs::write(
                global.join("opencode.jsonc"),
                json!({"experimental":{"sidebar_multi_select":true}}).to_string(),
            )
            .unwrap();
            config["lsp"] = directory::language_servers();
            config["experimental"] = json!({"side_threads":true,"mcp_apps":false});
        }
        if matches!(scenario, Scenario::Tool) {
            config["providers"]["offline"]["models"]["sample"]["capabilities"] =
                json!({"tools":true});
            config["permissions"] = json!([{"action":"lookup","resource":"*","effect":"allow"}]);
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Jobs(_)) {
            config["providers"]["offline"]["models"]["sample"]["capabilities"] =
                json!({"tools":true});
            config["permissions"] =
                json!([{"action":"shell","resource":"/bin/sleep 18","effect":"allow"}]);
        }
        options["config"] = json!({"content":config.to_string()});
        options["models"] = json!({"fetch":false});
    }
    let mode = if matches!(scenario, Scenario::Proxy | Scenario::Controls) {
        Mode::EmbeddedProxy {
            plugins: &[],
            options: &options,
        }
    } else {
        let fetch = if provider {
            let delegation = matches!(
                scenario,
                Scenario::Delegation | Scenario::Held | Scenario::Side
            );
            #[cfg(feature = "relay")]
            let delegation =
                delegation || matches!(scenario, Scenario::Workers(_) | Scenario::EventWatch);
            #[cfg(feature = "opencode-execute")]
            let delegation = delegation || matches!(scenario, Scenario::Program);
            let source: &[u8] =
                if matches!(scenario, Scenario::Checkpoint(_) | Scenario::PersistentMode) {
                    include_bytes!("../fixtures/opencode-checkpoint.mjs")
                } else if matches!(scenario, Scenario::Warming) {
                    include_bytes!("../fixtures/opencode-warming.mjs")
                } else if matches!(scenario, Scenario::LocalModels) {
                    include_bytes!("../fixtures/opencode-local-models.mjs")
                } else if matches!(scenario, Scenario::LiteLlm) {
                    include_bytes!("../fixtures/opencode-litellm.mjs")
                } else if matches!(scenario, Scenario::Gateways) {
                    include_bytes!("../fixtures/opencode-gateways.mjs")
                } else if matches!(scenario, Scenario::Skills) {
                    include_bytes!("../fixtures/opencode-skills.mjs")
                } else if delegation {
                    include_bytes!("../fixtures/opencode-delegation.mjs")
                } else if matches!(scenario, Scenario::FileAgent(_) | Scenario::Formatted(_)) {
                    include_bytes!("../fixtures/opencode-file-tools.mjs")
                } else {
                    include_bytes!("../fixtures/opencode-offline.mjs")
                };
            std::fs::write(&transport, source).unwrap();
            Some(transport.as_path())
        } else {
            None
        };
        Mode::EmbeddedWithOptions {
            plugins: &[],
            options: &options,
            transport: fetch,
        }
    };
    let launch = |executable: &Path| {
        let mut command = policy.command_hiding(executable, &[&home], &[]).unwrap();
        command
            .current_dir(&project)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1");
        for key in [
            "HOME",
            "TMPDIR",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "XDG_DATA_HOME",
            "XDG_RUNTIME_DIR",
        ] {
            let folder = if daemon && key == "XDG_STATE_HOME" {
                sockets[0].clone()
            } else {
                root.join(key)
            };
            std::fs::create_dir_all(&folder).unwrap();
            command.env(key, folder);
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Discovery | Scenario::Package) {
            command
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_ALLOW_PROTOCOL", "file")
                .env("GIT_CONFIG_GLOBAL", root.join("reference.config"));
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Package) {
            command
                .env("AGENT_KIT_INSTALL_TAGS", packages::TAGS.join("|"))
                .env("npm_config_cache", root.join("npm-cache"))
                .env("npm_config_git", "/usr/bin/git")
                .env("npm_config_audit", "false")
                .env("npm_config_ignore_scripts", "true");
        }
        if provider && !matches!(scenario, Scenario::Credentials) {
            command.env("FIXTURE_PROVIDER_TOKEN", "offline");
        }
        if matches!(scenario, Scenario::Instructions) {
            command.env("WATCH_GUIDE", "1");
        }
        if daemon {
            let binary = absolute("AGENT_KIT_LIVE_PTY");
            assert!(!binary.starts_with(&home));
            command.env("OPENCODE_PTY_BIN", binary);
            // The daemon has its own socket root, independent of TMPDIR.
            command.env("OPENCODE_PTY_SOCKET_DIR", &sockets[0]);
        }
        if matches!(
            scenario,
            Scenario::Files | Scenario::FileAgent(_) | Scenario::Formatted(_)
        ) {
            let rg = absolute("AGENT_KIT_LIVE_RIPGREP");
            assert!(!rg.starts_with(&home));
            command.env("OPENCODE_RIPGREP_PATH", rg);
        }
        command
    };
    #[cfg(feature = "relay")]
    if matches!(scenario, Scenario::Discovery | Scenario::Package) {
        directory::discovery::seed(&root, || launch(Path::new("/usr/bin/git")));
    }
    let command = || launch(&program);
    // Exercise actual host file notifications with the installed Node
    // SDK. Keep the original Bun process for the cold and unwatched paths.
    let watched = || {
        let node = absolute("AGENT_KIT_LIVE_PACKAGE_NODE");
        let entry = absolute("AGENT_KIT_LIVE_WATCH_SDK");
        assert!(!node.starts_with(&home) && !entry.starts_with(&home));
        let mut selected = options.clone();
        selected["fs"] = json!({"filewatcher":true});
        let process = launch(&node);
        let transport = &transport;
        async move {
            let next = Mode::EmbeddedWithOptions {
                plugins: &[],
                options: &selected,
                transport: Some(transport),
            };
            Host::open(process, &entry, next, 2, limits())
                .await
                .unwrap()
        }
    };
    runtime().block_on(async {
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Diagnostic) {
            let node = absolute("AGENT_KIT_LIVE_PACKAGE_NODE");
            assert!(!node.starts_with(&home));
            diagnostic::compare(launch(&node), &module, &project).await;
            return;
        }
        if matches!(scenario, Scenario::PluginUpdate) {
            let entry = absolute("AGENT_KIT_LIVE_EFFECT_SDK");
            let definition = absolute("AGENT_KIT_LIVE_RPC");
            assert!(!entry.starts_with(&home) && !definition.starts_with(&home));
            activation::compare(command(), &entry, mode, &project, &definition).await;
            return;
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Package) {
            packages::update(command, &module, mode, &project, &root, || {
                launch(Path::new("/usr/bin/git"))
            })
            .await;
            return;
        }
        if matches!(scenario, Scenario::WellKnown) {
            wellknown::restart(command, &module, mode, &project, &transport).await;
            return;
        }
        if let Scenario::Checkpoint(provider) = scenario {
            checkpoint::restart(command, &module, mode, &project, provider).await;
            return;
        }
        if matches!(scenario, Scenario::PersistentMode) {
            mode::restart(command, &module, mode, &project).await;
            return;
        }
        if matches!(scenario, Scenario::Pages) {
            let entry = absolute("AGENT_KIT_LIVE_PAGES");
            assert!(!entry.starts_with(&home));
            pages::compare(command(), &entry).await;
            return;
        }
        if matches!(scenario, Scenario::Pricing) {
            let entry = absolute("AGENT_KIT_LIVE_CEILINGS");
            assert!(!entry.starts_with(&home));
            pricing::plugin(command(), &entry).await;
        }
        if matches!(scenario, Scenario::Ceilings) {
            let entry = absolute("AGENT_KIT_LIVE_CEILINGS");
            assert!(!entry.starts_with(&home));
            automatic::ceilings(command(), &entry).await;
            return;
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Handoff) {
            directory::handoff(command, &module, mode, &project).await;
            return;
        }
        if matches!(scenario, Scenario::Credentials) {
            credentials::compare(command, &module, mode).await;
            return;
        }
        if matches!(scenario, Scenario::Recovery) {
            recovery::recovery(command, &module, mode, &project).await;
            return;
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Video) {
            video::restart(command, &module, mode, &root).await;
            return;
        }
        if matches!(scenario, Scenario::Spaces) {
            spaces::restart(command, &module, mode).await;
            return;
        }
        if matches!(scenario, Scenario::Skills) {
            skill_cache::restart(command, &module, mode, &project, &root).await;
            return;
        }
        if matches!(scenario, Scenario::Held) {
            delegation::restart(command, &module, mode, &project, &root).await;
            return;
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Timers) {
            timers::compare(command, &module, mode, &project).await;
            return;
        }
        if matches!(scenario, Scenario::Workspace) {
            let entry = absolute("AGENT_KIT_LIVE_EFFECT_SDK");
            let drivers = absolute("AGENT_KIT_LIVE_WORKSPACE");
            assert!(!entry.starts_with(&home) && !drivers.starts_with(&home));
            extensions::workspace(command, &entry, &drivers, mode, &project).await;
            return;
        }
        if matches!(scenario, Scenario::Instances) {
            extensions::instances(command, &module, mode, &project).await;
            return;
        }
        let capacity = if matches!(scenario, Scenario::Events) {
            3
        } else {
            2
        };
        let mut client = Host::open(command(), &module, mode, capacity, limits())
            .await
            .unwrap();
        let location = json!({"directory":project});
        if matches!(scenario, Scenario::Roles) {
            roles::compare(&mut client, &location, &root).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Side) {
            side::compare(&mut client, &location).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Delegation) {
            delegation::compare(&mut client, &location).await;
            client.close().await.unwrap();
            return;
        }
        #[cfg(feature = "relay")]
        if let Scenario::Workers(reuse) = scenario {
            workers::compare(&mut client, &location, reuse).await;
            client.close().await.unwrap();
            return;
        }
        #[cfg(feature = "opencode-execute")]
        if matches!(scenario, Scenario::Program) {
            program::compare(&mut client, &location).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Instructions) {
            let mut session = instructions::Session::create(&mut client, &location).await;
            session.run(&mut client, 1..=2).await;
            client.close().await.unwrap();
            let mut reopened = watched().await;
            session.run(&mut reopened, 3..=4).await;
            session.compact(&mut reopened).await;
            session.run(&mut reopened, 5..=6).await;
            session.watch(&mut reopened, &project).await;
            reopened.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Gateways) {
            gateways::compare(&mut client, &location, &root).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::LiteLlm) {
            litellm::compare(&mut client, &location, &root).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::LocalModels) {
            local_models::compare(&mut client, &location, &options, &root).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Warming) {
            warming_probe::compare(&mut client, &location, &project, &root, &options).await;
            client.close().await.unwrap();
            return;
        }
        if let Scenario::FileAgent(patch) | Scenario::Formatted(patch) = scenario {
            file_agent::compare(
                &mut client,
                &location,
                &project,
                patch,
                matches!(scenario, Scenario::Formatted(_)),
            )
            .await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Controls) {
            controls::compare(&mut client, &root, &location).await;
            client.close().await.unwrap();
            return;
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Gallery) {
            gallery::compare(&mut client, &location).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Eviction) {
            eviction::compare(&mut client, &root, &project).await;
            client.close().await.unwrap();
            return;
        }
        #[cfg(feature = "relay")]
        if let Scenario::Media(kind) = scenario {
            kind.compare(&mut client, &root).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Pricing) {
            pricing::compare(&mut client, &root).await;
            client.close().await.unwrap();
            return;
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Voice) {
            voice::compare(&mut client).await;
            client.close().await.unwrap();
            return;
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::EventWatch) {
            event_watch::compare(&mut client, &project, &program).await;
            client.close().await.unwrap();
            return;
        }
        #[cfg(feature = "relay")]
        if let Scenario::Jobs(work) = scenario {
            timers::jobs(&mut client, &location, work).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::SpaceEvents) {
            spaces::events(&mut client).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Events) {
            recovery::events(&mut client, &location).await;
            client.close().await.unwrap();
            return;
        }
        #[cfg(feature = "relay")]
        if matches!(
            scenario,
            Scenario::Checkout | Scenario::Terminal | Scenario::Persistent
        ) {
            directory::compare(&mut client, &project, &scenario).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(
            scenario,
            Scenario::Files
                | Scenario::Shell
                | Scenario::Artifacts
                | Scenario::Assets
                | Scenario::Projects
        ) {
            directory::compare(&mut client, &project, &scenario).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(
            scenario,
            Scenario::Catalog
                | Scenario::Forms
                | Scenario::Permissions
                | Scenario::Mcp
                | Scenario::Blobs
                | Scenario::Lifecycle
                | Scenario::Compact
                | Scenario::Automatic
                | Scenario::Overflow
                | Scenario::History
        ) {
            match scenario {
                Scenario::Automatic => automatic::compare(&mut client, &location, "measured").await,
                Scenario::Overflow => automatic::compare(&mut client, &location, "overflow").await,
                Scenario::Compact => lifecycle::compact(&mut client, &location).await,
                Scenario::Lifecycle => lifecycle::controls(&mut client, &location).await,
                Scenario::Blobs => blobs::compare(&mut client, &location).await,
                Scenario::History => history::compare(&mut client, &location).await,
                Scenario::Forms => decisions::forms(&mut client, &location).await,
                Scenario::Permissions => decisions::permissions(&mut client, &location).await,
                Scenario::Mcp => mcp::compare(&mut client, &project, &program).await,
                _ => inventory::compare(&mut client, &location).await,
            }
            client.close().await.unwrap();
            return;
        }
        #[cfg(feature = "relay")]
        if matches!(scenario, Scenario::Discovery) {
            std::fs::create_dir(project.join("docs")).unwrap();
            let plugin = absolute("AGENT_KIT_LIVE_DISCOVERY");
            assert!(!plugin.starts_with(&home));
            client.plugin(&plugin).await.unwrap();
            active_plugin(&mut client, &location, "discovery").await;
            directory::compare(&mut client, &project, &scenario).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Integrations) {
            let plugin = absolute("AGENT_KIT_LIVE_INTEGRATION");
            let definition = absolute("AGENT_KIT_LIVE_RPC");
            assert!(!plugin.starts_with(&home) && !definition.starts_with(&home));
            integrations::compare(&mut client, &location, &plugin, &definition).await;
            client.close().await.unwrap();
            return;
        }
        if matches!(scenario, Scenario::Plugin) {
            let plugin = absolute("AGENT_KIT_LIVE_PLUGIN");
            let definition = absolute("AGENT_KIT_LIVE_RPC");
            assert!(!plugin.starts_with(&home) && !definition.starts_with(&home));
            plugin_calls(&mut client, &plugin, &definition, &location, &root).await;
            client.close().await.unwrap();
            let entry = absolute("AGENT_KIT_LIVE_EFFECT_SDK");
            assert!(!entry.starts_with(&home));
            extensions::mixed_plugins(command, &entry, mode, &project, &plugin, &definition).await;
            return;
        }
        if matches!(scenario, Scenario::Tool) {
            tools::attach(&mut client, &project).await;
            active_plugin(&mut client, &location, "application").await;
        }
        let input = json!({"location":location,"title":"offline"});
        let Output::Json(info) = offline_call(&mut client, "session.create", &input).await else {
            panic!("create")
        };
        assert_eq!(info["location"], location);
        let session = info["id"].as_str().unwrap();
        assert!(session.starts_with("ses"));
        let key = json!({"sessionID":session});
        if provider {
            let input = json!({"sessionID":session,"text":"fixture question"});
            if matches!(scenario, Scenario::Proxy) {
                proxy_turn(&mut client, &input).await;
            } else if matches!(scenario, Scenario::Tool) {
                tools::respond(&mut client, &input, session, &project).await;
            } else {
                offline_call(&mut client, "session.prompt", &input).await;
            }
            if !matches!(scenario, Scenario::Proxy) {
                offline_call(&mut client, "experimental.session.wait", &key).await;
            }
            #[cfg(feature = "relay")]
            if matches!(scenario, Scenario::Tool) {
                use canonic_agent_kit::opencode::api::session::browse;
                let Output::Json(state) =
                    offline_request(&mut client, "session.active", Input::Omitted).await
                else {
                    panic!("activity")
                };
                assert!(browse::active(state).unwrap().is_empty());
            }
        }
        if matches!(scenario, Scenario::Transfer) {
            let mut second = options.clone();
            second["database"]["path"] = json!(root.join("import.db"));
            let next = Mode::EmbeddedWithOptions {
                plugins: &[],
                options: &second,
                transport: Some(&transport),
            };
            let mut destination = Host::open(command(), &module, next, 2, limits())
                .await
                .unwrap();
            transfer::compare(&mut client, session, &mut destination, &project).await;
            destination.close().await.unwrap();
            client.close().await.unwrap();
            return;
        }
        client.close().await.unwrap();
        let mut reopened = match &effect_module {
            Some(entry) => Host::open_effect(command(), entry, mode, 2, limits()).await,
            None => Host::open(command(), &module, mode, 2, limits()).await,
        }
        .expect("reopen host");
        let Output::Json(record) = offline_call(&mut reopened, "session.get", &key).await else {
            panic!("reopen")
        };
        assert_eq!(record["id"], session);
        assert_eq!(record["location"], location);
        if effect_module.is_some() {
            let page = offline_call(&mut reopened, "session.message.list", &key).await;
            let Output::Json(page) = page else {
                panic!("replay")
            };
            let rows = page["data"].as_array().expect("messages");
            assert!(
                rows.iter()
                    .any(|row| { row["type"] == "user" && row["text"] == "fixture question" })
            );
            let expected = match scenario {
                Scenario::Proxy => "rust reply",
                Scenario::Tool => "tool returned",
                _ => "offline answer",
            };
            let mut answered = false;
            for row in rows.iter().filter(|row| row["type"] == "assistant") {
                assert!(row.get("error").is_none(), "offline assistant error");
                let parts = row["content"].as_array().expect("assistant parts");
                answered |= parts.iter().any(|part| part["text"] == expected);
            }
            assert!(answered, "missing persisted response");
            assert_eq!(record["outcome"], "succeeded");
        }
        reopened.close().await.unwrap();
    });
    OBSERVED.with_borrow(|results| {
        if !results.is_empty() {
            println!(
                "SDK observations {}",
                serde_json::to_string(results).unwrap()
            );
        }
    });
}
